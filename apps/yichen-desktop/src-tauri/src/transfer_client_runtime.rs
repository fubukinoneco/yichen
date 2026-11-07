//! Native fixed transfer control. Selection, receiver staging and binary bytes
//! never pass through a frontend-supplied path or a generic command proxy.
use super::*;
use yichen_contracts::{
    AuthenticatedTransferContext, PdiRelayScopeV1, TransferActor,
    TransferManagementRequest as Action, TransferManagementResponse as Response,
    canonical_transfer_identity,
};
use yichen_interconnect::client::ConversationMediaTransferExpectation;

pub(super) struct NativeTransferControl {
    pub response: Result<Response, &'static str>,
    pub projection_update: Option<KnownServerProjection>,
    pub endpoint: SocketAddr,
    pub pinned: PinnedServerCertificate,
    pub transport_interruption: Option<yichen_interconnect::binary_data::BinaryRangeTransportEvent>,
}

pub(super) fn manage(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection,
    scope: &AuthenticatedInterconnectScope,
    action: &Action,
) -> Result<NativeTransferControl, &'static str> {
    manage_registered(identity, runtime, known, scope, action, None)
}

pub(super) fn manage_registered(
    identity: &DesktopIdentityState, runtime: &DesktopInterconnectState, known: &KnownWorkspaceConnection,
    scope: &AuthenticatedInterconnectScope, action: &Action,
    continuation: Option<&super::shutdown_owner::SourceWorkContinuation>,
) -> Result<NativeTransferControl, &'static str> {
    manage_control(identity, runtime, known, scope, action, continuation, ControlResponseContract::Standard)
}

pub(super) fn manage_conversation_media(
    identity: &DesktopIdentityState, runtime: &DesktopInterconnectState, known: &KnownWorkspaceConnection,
    scope: &AuthenticatedInterconnectScope, action: &Action,
    expected: &ConversationMediaTransferExpectation, bound_context: Option<&AuthenticatedTransferContext>,
) -> Result<NativeTransferControl, &'static str> {
    manage_control(identity, runtime, known, scope, action, None,
        ControlResponseContract::ConversationMedia { expected, bound_context })
}

fn manage_control(
    identity: &DesktopIdentityState, runtime: &DesktopInterconnectState, known: &KnownWorkspaceConnection,
    scope: &AuthenticatedInterconnectScope, action: &Action,
    continuation: Option<&super::shutdown_owner::SourceWorkContinuation>, contract: ControlResponseContract<'_>,
) -> Result<NativeTransferControl, &'static str> {
    action.validate().map_err(|_| "transfer.invalid_request")?;
    if runtime.keepalive_stopped.load(Ordering::Acquire) {
        continuation.ok_or("interconnect.runtime_stopped")?.validate(runtime, scope, action)?;
    }
    let (effect, _) = effect_and_key(action);
    identity.check_interconnect_scope(scope)?;
    let gate = runtime.remote_authentication_gate(&known.workspace_id, &scope.native.owner_person_id, &scope.native.device_id)?;
    let _authentication = gate.lock().map_err(|_| "remote.session_cache_unavailable")?;
    if WorkspaceConnectionStore::load(&scope.profile)?.iter().find(|connection| connection.workspace_id == known.workspace_id) != Some(known) {
        return Err("remote.request_context_changed");
    }
    let WorkspaceInvitation::Server { server_license } = decode_invitation_code(&known.invitation_code).map_err(|_| "workspace.invitation_invalid")?
    else { return Err("workspace.invitation_target_mismatch"); };
    if known.kind != WorkspaceEntryKind::Server || known.workspace_id != server_license.claims.workspace_id
        || known.server_id.as_deref() != Some(server_license.claims.server_id.as_str()) {
        return Err("workspace.invitation_target_mismatch");
    }
    let pinned = yichen_interconnect::verify_known_server_license(&server_license).map_err(|_| "server.invitation_invalid")?;
    let cached = runtime.cached_remote_session(&known.workspace_id, &scope.native.owner_person_id, &scope.native.device_id,
        &server_license.claims.tls_certificate_sha256, ipc::unix_time_ms()?)?.filter(|session| cached_server_session_matches(known, session));
    let mut projection_update = None;
    let session = match cached {
        Some(session) => session,
        None => {
            let update = authenticate_known_workspace_scoped_with_locator(identity, runtime, known, scope, None)?;
            commit_authenticated_connection(identity, runtime, scope, Some(known),
                update.updated_connection.clone(), update.selected_locator.as_ref())?;
            let session = runtime.cached_remote_session(&known.workspace_id, &scope.native.owner_person_id, &scope.native.device_id,
                &server_license.claims.tls_certificate_sha256, ipc::unix_time_ms()?)?
                .filter(|session| cached_server_session_matches(&update.updated_connection, session)).ok_or("server.account_login_required")?;
            projection_update = Some(update);
            session
        }
    };
    // Single-flight authentication is complete. An unrelated task's control
    // exchange must not wait behind native/domain work on this connection.
    drop(_authentication);
    identity.check_interconnect_scope(scope)?;
    contract.qualify_request(action, &session, &scope.native.device_id)?;
    let mut connection = control_pool_adapter::checkout_registered(identity, runtime, scope, &pinned, &server_license, &session,
        yichen_interconnect::ControlLane::Control, continuation.map(|work| (work, action)))?;
    let endpoint = connection.peer_addr();
    let request = request_for_action(&known.workspace_id, &session.session_id, action)?;
    let wire_key = request.idempotency.as_ref().map(|binding| binding.key.clone());
    let request_id = request.request_id.clone();
    let mut transport_interruption = None;
    let result = exchange_raw_observed(&mut connection, RemoteWireRequest::Session { request: Box::new(request) },
        &mut |event| { transport_interruption.get_or_insert(event); });
    let response = finish_control_response(result, (&request_id, wire_key.as_deref()), action,
        &session, &scope.native.device_id, contract, ipc::unix_time_ms);
    if response.is_ok() {
        identity.check_interconnect_scope(scope).map_err(|code| if effect == RemoteRequestEffect::Mutation { "remote.mutation_effect_uncertain" } else { code })?;
        let current = runtime.cached_remote_session(&known.workspace_id, &scope.native.owner_person_id,
            &scope.native.device_id, &server_license.claims.tls_certificate_sha256, ipc::unix_time_ms()?)?;
        if current.as_ref().is_none_or(|current| current.session_id != session.session_id
            || current.member_id != session.member_id || current.policy_generation != session.policy_generation) {
            return Err(if effect == RemoteRequestEffect::Mutation { "remote.mutation_effect_uncertain" }
                else { "remote.request_context_changed" });
        }
        connection.finish_success();
        let _ = runtime.mark_remote_session_success(&session, ipc::unix_time_ms()?);
    }
    // No new authentication/refresh happens here. An old connection failure
    // cannot mark a task after the actual native/session owner has changed.
    if transport_interruption.is_some() {
        let current = ipc::unix_time_ms().ok().and_then(|now| runtime.cached_remote_session(&known.workspace_id,
            &scope.native.owner_person_id, &scope.native.device_id, &server_license.claims.tls_certificate_sha256,
            now).ok().flatten());
        if runtime.keepalive_stopped.load(Ordering::Acquire) || identity.check_interconnect_scope(scope).is_err()
            || current.as_ref().is_none_or(|current| current.session_id != session.session_id || current.member_id != session.member_id) {
            transport_interruption = None;
        }
    }
    Ok(NativeTransferControl { response, projection_update, endpoint, pinned, transport_interruption })
}

#[derive(Clone, Copy)]
pub(super) enum ControlResponseContract<'a> {
    Standard,
    ConversationMedia {
        expected: &'a ConversationMediaTransferExpectation,
        bound_context: Option<&'a AuthenticatedTransferContext>,
    },
}

impl ControlResponseContract<'_> {
    pub(super) fn qualify_request(self, action: &Action, session: &RemoteAuthenticatedSession,
        local_device_id: &str) -> Result<(), &'static str> {
        let Self::ConversationMedia { expected, bound_context } = self else { return Ok(()); };
        let invalid = "transfer.invalid_request";
        expected.validate().map_err(|_| invalid)?;
        let changed = "remote.request_context_changed";
        session.validate().map_err(|_| changed)?;
        if session.kind != RemoteAuthenticatedSessionKind::ServerMember
            || session.device_id != local_device_id
            || expected.context.source_id != session.workspace_id
            || !matches!(&expected.context.actor, TransferActor::ServerMember { member_id, device_id }
                if Some(member_id) == session.member_id.as_ref() && device_id == local_device_id)
            || !matches!(expected.binding.scope(), PdiRelayScopeV1::Server { server_id, workspace_id }
                if Some(server_id) == session.server_id.as_ref() && workspace_id == &session.workspace_id)
            || bound_context.is_some_and(|context| context.validate().is_err()
                || context.source_id != expected.context.source_id || context.actor != expected.context.actor
                || context.session_binding != session.session_id) {
            return Err(changed);
        }
        let identity = &expected.descriptor.identity;
        if canonical_transfer_identity(&expected.context.source_id, &expected.context.actor, &identity.idempotency_key)
            .map_err(|_| invalid)? != *identity {
            return Err(invalid);
        }
        let requested = match action {
            Action::Enqueue { request } => {
                let original = ConversationMediaTransferExpectation::from_enqueue(
                    expected.context.clone(), expected.binding.clone(), request,
                )?;
                return if original.descriptor == expected.descriptor { Ok(()) } else { Err(invalid) };
            }
            Action::Query { identity } | Action::RenewTicket { identity } | Action::Pause { identity, .. }
                | Action::Resume { identity, .. } | Action::Cancel { identity, .. } | Action::FinishUpload { identity, .. }
                | Action::VerifiedRanges { identity, .. } => identity,
            Action::PrepareReceiverCommit { proof } => &proof.claims.descriptor.identity,
            Action::ReceiverReceipt { proof } => &proof.claims.receipt.identity,
            Action::Queue { .. } => return Err(invalid),
        };
        if requested != identity { return Err(invalid); }
        Ok(())
    }

    fn validate_response(self, result: &Response, action: &Action, session: &RemoteAuthenticatedSession,
        local_device_id: &str, now: u64) -> Result<(), &'static str> {
        match self {
            Self::Standard => yichen_interconnect::client::validate_transfer_response(
                result, action, session, local_device_id, now,
            ),
            Self::ConversationMedia { expected, bound_context } => {
                let mut exact = expected.clone();
                if let Some(context) = bound_context {
                    exact.context = context.clone();
                } else {
                    exact.context.session_binding = session.session_id.clone();
                    // Only the host knows its transfer epoch. The first ticket must match
                    // the already-qualified workspace, actor, session and exact descriptor.
                    if let Response::Enqueued { binding, .. } | Response::Ticket { binding, .. } = result {
                        exact.context.connection_epoch = binding.context.connection_epoch;
                    }
                }
                yichen_interconnect::client::validate_conversation_media_transfer_response(
                    result, action, &exact, now,
                )
            }
        }
    }
}

pub(super) fn finish_control_response(
    wire: Result<RemoteWireResponse, &'static str>, (request_id, wire_key): (&str, Option<&str>),
    action: &Action, session: &RemoteAuthenticatedSession, local_device_id: &str,
    contract: ControlResponseContract<'_>, now: impl FnOnce() -> Result<u64, &'static str>,
) -> Result<Response, &'static str> {
    yichen_interconnect::client::transfer_mutation_result(wire.and_then(|response| {
        let response = match response {
            RemoteWireResponse::Session { response } => response,
            RemoteWireResponse::Failure { error } => {
                #[cfg(test)]
                trace_control_failure(action, "wire_failure", &error);
                return Err(map_failure(&error.code));
            }
            _ => return Err("remote.response_invalid"),
        };
        if response.request_id != request_id || response.idempotency.as_ref().map(|value| value.key.as_str()) != wire_key {
            return Err("remote.response_binding_invalid");
        }
        let data = match response.outcome { RemoteResponseOutcome::Succeeded { data } => data,
            RemoteResponseOutcome::Failed { error } => {
                #[cfg(test)]
                trace_control_failure(action, "session_failure", &error);
                return Err(map_failure(&error.code));
            } };
        let result: Response = serde_json::from_value(data).map_err(|_| "remote.response_invalid")?;
        contract.validate_response(&result, action, session, local_device_id, now()?)?;
        Ok(result)
    }), effect_and_key(action).0)
}

#[cfg(test)]
fn trace_control_failure(action: &Action, stage: &'static str, error: &ErrorEnvelope) {
    if error.validate().is_err() { return; }
    let kind = match action {
        Action::Enqueue { request } => match request.resource {
            yichen_contracts::TransferResourceRequest::FileDownload { .. } => "file_download_enqueue",
            yichen_contracts::TransferResourceRequest::FileUpload { .. } => "file_upload_enqueue",
            yichen_contracts::TransferResourceRequest::ComponentAssetUpload { .. } => "component_asset_upload_enqueue",
            yichen_contracts::TransferResourceRequest::ComponentUserDataDownload { .. } => "component_userdata_download_enqueue",
            yichen_contracts::TransferResourceRequest::ComponentUserDataAtomicReplaceUpload { .. } => "component_userdata_atomic_replace_enqueue",
            yichen_contracts::TransferResourceRequest::AppearanceDownload { .. } => "appearance_download_enqueue",
            yichen_contracts::TransferResourceRequest::AppearanceUpload { .. } => "appearance_upload_enqueue",
            yichen_contracts::TransferResourceRequest::PersonalAppearanceDownload {..}=>"personal_appearance_download_enqueue",
            yichen_contracts::TransferResourceRequest::PersonalAppearanceUpload {..}=>"personal_appearance_upload_refused",
            yichen_contracts::TransferResourceRequest::ConversationMediaUpload {..}=>"conversation_media_upload_enqueue",
            yichen_contracts::TransferResourceRequest::ConversationMediaDownload {..}=>"conversation_media_download_enqueue",
            yichen_contracts::TransferResourceRequest::FrameworkConversationMediaDownload {..}=>"framework_media_download_enqueue",
            yichen_contracts::TransferResourceRequest::ConversationFileUpload {..}=>"conversation_file_upload_enqueue",
            yichen_contracts::TransferResourceRequest::ConversationFileDownload {..}=>"conversation_file_download_enqueue",
        },
        Action::Query { .. } => "query",
        Action::Queue { .. } => "queue",
        Action::VerifiedRanges { .. } => "verified_ranges",
        Action::RenewTicket { .. } => "renew_ticket",
        Action::Pause { .. } => "pause",
        Action::Resume { .. } => "resume",
        Action::Cancel { .. } => "cancel",
        Action::FinishUpload { .. } => "finish_upload",
        Action::PrepareReceiverCommit { .. } => "prepare_receiver_commit",
        Action::ReceiverReceipt { .. } => "receiver_receipt",
    };
    eprintln!("actual transfer control refusal: action={kind} stage={stage} code={}", error.code);
}

#[cfg(test)]
pub(super) fn trace_wire_failure(request: &RemoteWireRequest, error: &ErrorEnvelope) {
    let RemoteWireRequest::Session { request } = request else { return; };
    if request.operation != yichen_contracts::TRANSFER_MANAGEMENT_OPERATION { return; }
    let Ok(action) = serde_json::from_value::<Action>(request.payload.clone()) else { return; };
    if action.validate().is_ok() { trace_control_failure(&action, "validated_wire_failure", error); }
}

pub(super) fn request_for_action(workspace_id: &str, session_id: &str, action: &Action)
    -> Result<RemoteRequestEnvelope<Value>, &'static str> {
    yichen_interconnect::client::transfer_request(workspace_id, session_id, action, ipc::unix_time_ms()?)
        .map_err(|code| if code == "remote.trace_unavailable" { "desktop.trace_unavailable" } else { code })
}

pub(super) fn apply_update(identity: &DesktopIdentityState, runtime: &DesktopInterconnectState,
    scope: &AuthenticatedInterconnectScope, known: &mut KnownWorkspaceConnection, update: Option<KnownServerProjection>) -> Result<(), &'static str> {
    if let Some(update) = update {
        commit_authenticated_connection(identity, runtime, scope, Some(known),
            update.updated_connection.clone(), update.selected_locator.as_ref())?;
        *known = update.updated_connection;
    }
    Ok(())
}

fn effect_and_key(action: &Action) -> (RemoteRequestEffect, Option<&str>) {
    yichen_interconnect::client::transfer_effect_and_key(action)
}

fn map_failure(code: &str) -> &'static str {
    const CODES: &[&str] = &["transfer.request_not_found", "transfer.invalid_request", "transfer.denied", "transfer.revoked", "transfer.expired", "transfer.invalid_state", "transfer.conflict", "transfer.integrity", "transfer.limited", "transfer.effect_uncertain", "transfer.source_unavailable", "transfer.storage_unavailable"];
    CODES.iter().copied().find(|candidate| *candidate == code).unwrap_or_else(|| map_remote_failure(code))
}
