//! Real selected appearance bytes use the fixed task control and H2 ranges.
//! Manifest publication and activation remain on their existing control owner.
use super::*;
use serde_json::json;
use yichen_contracts::{
    TransferActor, TransferDirection, TransferEnqueueRequest, TransferManagementRequest as Action,
    TransferManagementResponse as Response, TransferObjectRef, TransferResourceRequest,
};
use crate::pixel_ai_appearance_cache::AppearanceReceiverIntake;
use yichen_contracts::{AuthenticatedTransferContext, TransferReceiverIntent, TransferReceivedStreamClaims,
    TransferReceiverCommitAcceptance, TransferReceiverReceiptClaims, UnifiedTransferDescriptor,
    UnifiedTransferState, TransferResumeState, VerifiedTransferChunk};
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CoreError, CoreLimits,
    SourceSnapshot, TransferSession, TransferSource};
use yichen_interconnect::binary_data::{BinaryDataClient, BinaryDataLimits, BinaryRangeRequest};
use yichen_transfer::SharedTransferScheduler;
use yichen_transfer::scheduler::{ScheduledTransfer, TrafficClass};

#[path = "appearance_personal_binary_client.rs"]
mod personal;
pub(crate) use personal::{NativePersonalAppearanceClientCapture, publish_selected_personal,
    fetch_personal_manifest,download_personal_asset};
#[path = "appearance_server_personal_client.rs"]
mod server_personal;
pub(super) use server_personal::{handles as handles_server_personal,invoke as invoke_server_personal};

pub(crate) fn personal_receiver_operation(binding:&yichen_contracts::PersonalAppearanceTransferBinding,workspace:&str,device:&str)->Result<String,&'static str>{
    super::transfer_host_runtime::operation_digest(&("personal-appearance-receive.v1",binding,workspace,device)).map_err(personal_control_error)
}
pub(crate) fn personal_control_error(error:CoreError)->&'static str{super::transfer_host_runtime::control_error(error)}

pub(super) fn upload_selected_asset(
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    scheduler: &SharedTransferScheduler,
    scope: &AuthenticatedInterconnectScope,
    known: &mut KnownWorkspaceConnection,
    selected: &crate::personal_pixel_room::NativePixelAiAppearance,
    member: &str,
    asset: &yichen_contracts::ServerPixelRoomAssetMetadata,
) -> Result<(), &'static str> {
    let operation_id = super::transfer_host_runtime::operation_digest(&(
        "appearance-publish", &known.workspace_id, member, &scope.native.device_id,
        &selected.content_version, &asset.asset_id,
    )).map_err(super::transfer_host_runtime::control_error)?;
    let request = Action::Enqueue { request: TransferEnqueueRequest {
        operation_id,
        resource: TransferResourceRequest::AppearanceUpload { version: selected.content_version.clone(), asset_id: asset.asset_id.clone(),
            source: TransferObjectRef { domain: "pixel.appearance".into(), object_id: asset.asset_id.clone(), version: asset.sha256.clone(), binding_generation: 1 } },
        chunk_bytes: 65_536,
    } };
    let control = super::transfer_client_runtime::manage(identity, runtime, known, scope, &request)?;
    super::transfer_client_runtime::apply_update(identity, runtime, scope, known, control.projection_update)?;
    let (binding, ticket) = match control.response? {
        Response::Enqueued { binding, ticket, .. } | Response::Ticket { binding, ticket } => (binding, ticket),
        Response::Task { task, receipt: Some(receipt), .. } if task.state == yichen_contracts::UnifiedTransferState::Completed
            && receipt.sha256 == asset.sha256 && receipt.size_bytes == asset.byte_length => return Ok(()),
        Response::Task { task, .. } if task.state == yichen_contracts::UnifiedTransferState::Paused => return Err("transfer.paused"),
        Response::Task { task, .. } if matches!(task.state, UnifiedTransferState::Verifying | UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain) => {
            if task.state == UnifiedTransferState::Verifying {
                control_action(identity, runtime, known, scope, &Action::FinishUpload { identity: task.identity.clone(), expected_revision: task.revision })?;
            }
            return await_upload_receipt(identity, runtime, known, scope, &task.identity, asset);
        }
        _ => return Err("transfer.invalid_state"),
    };
    if binding.descriptor.direction != TransferDirection::Upload || binding.descriptor.source.domain != "pixel.appearance"
        || binding.descriptor.source.object_id != asset.asset_id || binding.descriptor.source.version != asset.sha256
        || binding.descriptor.expected_sha256.as_ref() != Some(&asset.sha256) || binding.descriptor.total_bytes != asset.byte_length {
        return Err("remote.response_binding_invalid");
    }
    let io = tokio::runtime::Builder::new_multi_thread().worker_threads(1).max_blocking_threads(2).enable_all().build()
        .map_err(|_| "transfer.storage_unavailable")?;
    let binary = io.block_on(BinaryDataClient::connect(control.endpoint, &control.pinned, BinaryDataLimits::default()))
        .map_err(map_binary_error)?;
    let cancelled = AtomicBool::new(false);
    let identity_binding = &binding.descriptor.identity;
    let principal = match &binding.context.actor { TransferActor::ServerMember { member_id, device_id }
        if member_id == member && *device_id == scope.native.device_id => member_id.clone(), _ => return Err("remote.response_binding_invalid") };
    let scheduled = ScheduledTransfer {
        transfer_id: yichen_transfer::integrity::sha256(format!("{}:{}{}", identity_binding.source_id.len(), identity_binding.source_id, identity_binding.transfer_id).as_bytes()),
        source_id: identity_binding.source_id.clone(), principal_id: principal,
        class: TrafficClass::Bulk, quantum_bytes: binding.descriptor.chunk_bytes,
    };
    let mut offset = 0;
    while offset < asset.byte_length {
        current_selection(identity, scope, selected)?;
        let length = binding.descriptor.chunk_length(offset).map_err(|_| "transfer.invalid_request")?;
        let bytes = {
            let _quantum = scheduler.acquire(scheduled.clone(), std::time::Instant::now() + Duration::from_secs(15), &cancelled)
                .map_err(super::transfer_host_runtime::control_error)?;
            let bytes = selected.read_transfer_asset(&asset.asset_id, offset, length)?;
            current_selection(identity, scope, selected)?;
            bytes
        };
        let digest = crate::pixel_ai_appearance_cache::digest(&bytes);
        let range = BinaryRangeRequest { transfer_id: identity_binding.transfer_id.clone(), object: binding.descriptor.sink.clone(),
            direction: TransferDirection::Upload, offset, length };
        let staged_digest = io.block_on(binary.upload(ticket.bearer.expose(), &range, &bytes, &digest)).map_err(map_binary_error)?;
        if staged_digest != digest { return Err("transfer.integrity"); }
        offset += u64::from(length);
    }
    current_selection(identity, scope, selected)?;
    let queried = control_action(identity, runtime, known, scope, &Action::Query { identity: identity_binding.clone() })?;
    let Response::Task { task, .. } = queried else { return Err("remote.response_binding_invalid"); };
    control_action(identity, runtime, known, scope, &Action::FinishUpload { identity: identity_binding.clone(), expected_revision: task.revision })?;
    await_upload_receipt(identity, runtime, known, scope, identity_binding, asset)
}

fn await_upload_receipt(identity: &DesktopIdentityState, runtime: &DesktopInterconnectState,
    known: &mut KnownWorkspaceConnection, scope: &AuthenticatedInterconnectScope,
    identity_binding: &yichen_contracts::UnifiedTransferIdentity,
    asset: &yichen_contracts::ServerPixelRoomAssetMetadata) -> Result<(), &'static str> {
    // The readback/commit worker is independent of this control socket. Query
    // the original operation only, never re-enqueue an uncertain physical effect.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        identity.check_interconnect_scope(scope)?;
        let response = control_action(identity, runtime, known, scope, &Action::Query { identity: identity_binding.clone() })?;
        let Response::Task { task, receipt, .. } = response else { return Err("remote.response_binding_invalid"); };
        match task.state {
            yichen_contracts::UnifiedTransferState::Completed => {
                let receipt = receipt.ok_or("transfer.effect_uncertain")?;
                if receipt.sha256 != asset.sha256 || receipt.size_bytes != asset.byte_length { return Err("transfer.integrity"); }
                return Ok(());
            }
            yichen_contracts::UnifiedTransferState::Revoked => return Err("transfer.revoked"),
            yichen_contracts::UnifiedTransferState::Failed | yichen_contracts::UnifiedTransferState::Cancelled => return Err("transfer.invalid_state"),
            yichen_contracts::UnifiedTransferState::Paused => return Err("transfer.paused"),
            _ => {}
        }
        if std::time::Instant::now() >= deadline { return Err("transfer.effect_uncertain"); }
        thread::sleep(Duration::from_millis(500));
    }
}

pub(super) fn control_action(identity: &DesktopIdentityState, runtime: &DesktopInterconnectState,
    known: &mut KnownWorkspaceConnection, scope: &AuthenticatedInterconnectScope, action: &Action) -> Result<Response, &'static str> {
    let control = super::transfer_client_runtime::manage(identity, runtime, known, scope, action)?;
    super::transfer_client_runtime::apply_update(identity, runtime, scope, known, control.projection_update)?;
    control.response
}

fn current_selection(identity: &DesktopIdentityState, scope: &AuthenticatedInterconnectScope,
    selected: &crate::personal_pixel_room::NativePixelAiAppearance) -> Result<(), &'static str> {
    identity.check_interconnect_scope(scope)?;
    if crate::personal_pixel_room::pixel_ai_appearance_for_profile(&scope.profile, &scope.native.owner_person_id)?.content_version != selected.content_version {
        return Err("pixel_room.appearance_selection_changed");
    }
    Ok(())
}
pub(super) fn map_binary_error(error: yichen_interconnect::binary_data::BinaryDataError) -> &'static str {
    use yichen_interconnect::binary_data::BinaryDataError::*;
    match error { Unauthorized => "transfer.denied", Revoked => "transfer.revoked", Conflict => "transfer.conflict", Integrity => "transfer.integrity",
        Limited => "transfer.limited", InvalidRequest => "transfer.invalid_request", _ => "transfer.source_unavailable" }
}

struct ReceiverGuard {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    known: KnownWorkspaceConnection,
    descriptor: UnifiedTransferDescriptor,
    actor: TransferActor,
}
impl AuthorizationGuard for ReceiverGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        _: AuthorizationPoint) -> Result<(), CoreError> {
        if descriptor != &self.descriptor || context.actor != self.actor || context.source_id != self.known.workspace_id {
            return Err(CoreError::Conflict);
        }
        self.app.state::<DesktopIdentityState>().check_interconnect_scope(&self.scope).map_err(|_| CoreError::Revoked)?;
        if WorkspaceConnectionStore::load(&self.scope.profile).map_err(|_| CoreError::StorageUnavailable)?
            .iter().find(|known| known.workspace_id == self.known.workspace_id) != Some(&self.known) {
            return Err(CoreError::Revoked);
        }
        Ok(())
    }
}

// Only the pinned server descriptor is described here. Network ranges always
// come from BinaryDataClient, never a fabricated local source implementation.
struct BinaryDescriptorSource(UnifiedTransferDescriptor);
impl TransferSource for BinaryDescriptorSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        Ok(SourceSnapshot { object: self.0.source.clone(), total_bytes: self.0.total_bytes })
    }
    fn read_chunk(&mut self, _: &TransferObjectRef, _: u64, _: u32) -> Result<Vec<u8>, CoreError> {
        Err(CoreError::SourceUnavailable)
    }
}

struct DownloadControl<'a> {
    identity: &'a DesktopIdentityState,
    runtime: &'a DesktopInterconnectState,
    scope: &'a AuthenticatedInterconnectScope,
    known: KnownWorkspaceConnection,
    projection: Option<KnownServerProjection>,
}
impl DownloadControl<'_> {
    fn action(&mut self, action: &Action) -> Result<super::transfer_client_runtime::NativeTransferControl, &'static str> {
        let mut control = super::transfer_client_runtime::manage(self.identity, self.runtime, &self.known, self.scope, action)?;
        if let Some(update) = control.projection_update.take() {
            commit_authenticated_connection(self.identity, self.runtime, self.scope, Some(&self.known),
                update.updated_connection.clone(), update.selected_locator.as_ref())?;
            self.known = update.updated_connection.clone();
            self.projection = Some(update);
        }
        Ok(control)
    }
}

pub(super) fn download_asset(
    identity: &DesktopIdentityState, runtime: &DesktopInterconnectState,
    known: &KnownWorkspaceConnection, scope: &AuthenticatedInterconnectScope,
    resource: &WorkspaceRemoteResourceRequest,
) -> Result<KnownServerResourceInvocation, &'static str> {
    let request: crate::server_pixel_room_appearance::AssetRead = serde_json::from_value(resource.arguments.clone())
        .map_err(|_| "remote.capability_arguments_invalid")?;
    let cache = Arc::new(crate::server_pixel_room_appearance::cache_for_profile(&scope.profile)?);
    let manifest = cache.manifest(&format!("received:{}", known.workspace_id), &request.member_id, &request.content_version)?;
    let asset = manifest.asset(&request.asset_id)?.clone();
    if request.byte_offset > asset.byte_length || request.max_bytes == 0
        || request.max_bytes as usize > crate::pixel_ai_appearance_cache::PART_BYTES {
        return Err("remote.capability_arguments_invalid");
    }
    let operation_id = receiver_operation(known, scope, &request)?;
    let intake = cache.prepare_receiver_asset(&scope.native.personal_workspace_id, &known.workspace_id, &operation_id,
        &request.member_id, &request.content_version, &request.asset_id, &scope.native.device_id,
        &scope.native.owner_person_id, ipc::unix_time_ms()?).map_err(super::transfer_host_runtime::control_error)?;
    let receiver = TransferReceiverIntent { preparation_id: intake.staging_id.clone(), device_id: intake.native_device.clone(),
        storage_owner: intake.storage_owner.clone(), destination: intake.object.clone() };
    let mut control = DownloadControl { identity, runtime, scope, known: known.clone(), projection: None };
    let initial = if let Some(descriptor) = &intake.descriptor {
        Action::Query { identity: descriptor.identity.clone() }
    } else {
        // The same physical intake and operation are retained after a lost ACK.
        Action::Enqueue { request: TransferEnqueueRequest { operation_id,
            resource: TransferResourceRequest::AppearanceDownload { member_id: request.member_id.clone(),
                version: request.content_version.clone(), asset_id: request.asset_id.clone(), receiver: receiver.clone() }, chunk_bytes: 65_536 } }
    };
    let first = control.action(&initial)?;
    let mut response = first.response?;
    let mut transferred = 0_u64;
    let mut source_receipt = None;
    let acceptance = loop {
        match response {
            Response::Task { task, acceptance: Some(accepted), receipt } => {
                if !matches!(task.state, UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain | UnifiedTransferState::Completed) {
                    return Err("remote.response_binding_invalid");
                }
                validate_acceptance(&intake, &receiver, &accepted)?;
                if task.state == UnifiedTransferState::Completed {
                    source_receipt = Some(receipt.ok_or("remote.response_binding_invalid")?);
                }
                break accepted;
            }
            Response::Task { task, acceptance: None, .. } => {
                if task.state == UnifiedTransferState::Paused { return Err("transfer.paused"); }
                if matches!(task.state, UnifiedTransferState::Cancelled | UnifiedTransferState::Failed | UnifiedTransferState::Revoked
                    | UnifiedTransferState::Completed | UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain) {
                    return Err("transfer.invalid_state");
                }
                response = control.action(&Action::RenewTicket { identity: task.identity })?.response?;
            }
            Response::Enqueued { binding, ticket, .. } | Response::Ticket { binding, ticket } => {
                if intake.acceptance.is_some() { return Err("remote.response_binding_invalid"); }
                let descriptor = binding.descriptor.clone();
                let context = binding.context.clone();
                let source_id = super::transfer_host_runtime::operation_digest(&(&known.workspace_id, &request.member_id,
                    &request.content_version, &request.asset_id)).map_err(super::transfer_host_runtime::control_error)?;
                if descriptor.source.object_id != source_id { return Err("remote.response_binding_invalid"); }
                let guard = Arc::new(ReceiverGuard { app: runtime.app_handle()?, scope: scope.clone(), known: control.known.clone(),
                    descriptor: descriptor.clone(), actor: context.actor.clone() });
                let mut sink = cache.bind_receiver_intake(&intake, descriptor.clone(), context.clone(), guard.clone())
                    .map_err(super::transfer_host_runtime::control_error)?;
                let source = BinaryDescriptorSource(descriptor.clone());
                let mut chunks = Vec::new();
                loop {
                    let page = sink.authenticated_chunks(chunks.last().map(|chunk: &VerifiedTransferChunk| chunk.offset), 256)
                        .map_err(super::transfer_host_runtime::control_error)?;
                    let done = page.len() < 256;
                    chunks.extend(page);
                    if done { break; }
                }
                let mut session = TransferSession::restore(TransferResumeState { descriptor: descriptor.clone(), actor: context.actor.clone(),
                    staging_id: intake.staging_id.clone(), state: UnifiedTransferState::Admitted,
                    verified_chunks: chunks, verified_sha256: None, expires_at_unix_ms: binding.expires_at_unix_ms },
                    descriptor.clone(), context.clone(), ipc::unix_time_ms()?, CoreLimits::default(), guard.as_ref(), &source, &mut sink)
                    .map_err(super::transfer_host_runtime::control_error)?;
                let io = tokio::runtime::Builder::new_multi_thread().worker_threads(1).max_blocking_threads(2).enable_all().build()
                    .map_err(|_| "transfer.storage_unavailable")?;
                let binary = io.block_on(BinaryDataClient::connect(first.endpoint, &first.pinned, BinaryDataLimits::default())).map_err(map_binary_error)?;
                let scheduler = runtime.app_handle()?.state::<super::transfer_host_runtime::DesktopTransferHostState>().scheduler();
                let principal = match &context.actor { TransferActor::ServerMember { member_id, .. } => member_id.clone(),
                    _ => return Err("remote.response_binding_invalid") };
                let scheduled = ScheduledTransfer { transfer_id: super::transfer_host_runtime::operation_digest(&descriptor.identity)
                    .map_err(super::transfer_host_runtime::control_error)?, source_id: descriptor.identity.source_id.clone(),
                    principal_id: principal, class: TrafficClass::Bulk, quantum_bytes: descriptor.chunk_bytes };
                let cancelled = AtomicBool::new(false);
                while let Some(offset) = session.next_missing_offset() {
                    guard.authorize(&context, &descriptor, AuthorizationPoint::ReadSource).map_err(super::transfer_host_runtime::control_error)?;
                    let length = descriptor.chunk_length(offset).map_err(|_| "transfer.invalid_request")?;
                    let _quantum = scheduler.acquire(scheduled.clone(), std::time::Instant::now() + Duration::from_secs(15), &cancelled)
                        .map_err(super::transfer_host_runtime::control_error)?;
                    let chunk = io.block_on(binary.download(ticket.bearer.expose(), &BinaryRangeRequest {
                        transfer_id: descriptor.identity.transfer_id.clone(), object: descriptor.source.clone(),
                        direction: TransferDirection::Download, offset, length })).map_err(map_binary_error)?;
                    session.receive_chunk(&descriptor.source.version, offset, &chunk.bytes, &chunk.sha256, ipc::unix_time_ms()?, guard.as_ref(), &mut sink)
                        .map_err(super::transfer_host_runtime::control_error)?;
                    sink.record_authenticated_chunk(&VerifiedTransferChunk { offset, length, sha256: chunk.sha256 })
                        .map_err(super::transfer_host_runtime::control_error)?;
                    transferred += u64::from(length);
                }
                let sha256 = session.verify_received(ipc::unix_time_ms()?, guard.as_ref(), &source, &mut sink)
                    .map_err(super::transfer_host_runtime::control_error)?;
                let claims = TransferReceivedStreamClaims { protocol_version: 1, descriptor, context,
                    ticket_id: ticket.ticket_id, receiver: receiver.clone(), sha256 };
                let proof = identity.with_current_interconnect_material(scope, |_, device, _|
                    yichen_interconnect::sign_transfer_received_stream(device, claims).map_err(map_binary_error))?;
                identity.check_interconnect_scope(scope)?;
                cache.mark_appearance_receiver_commit_requested(&intake, &proof.claims.descriptor,
                    &proof.claims.context, ipc::unix_time_ms()?).map_err(super::transfer_host_runtime::control_error)?;
                identity.check_interconnect_scope(scope)?;
                let accepted = control.action(&Action::PrepareReceiverCommit { proof })?.response?;
                let Response::ReceiverCommitAccepted { acceptance, .. } = accepted else { return Err("remote.response_binding_invalid"); };
                validate_acceptance(&intake, &receiver, &acceptance)?;
                break acceptance;
            }
            _ => return Err("remote.response_binding_invalid"),
        }
    };
    let guard = Arc::new(ReceiverGuard { app: runtime.app_handle()?, scope: scope.clone(), known: control.known.clone(),
        descriptor: acceptance.claims.descriptor.clone(), actor: acceptance.claims.context.actor.clone() });
    let receipt = cache.commit_accepted_receiver(&intake, &acceptance, guard).map_err(super::transfer_host_runtime::control_error)?;
    if let Some(received) = source_receipt {
        if received != receipt { return Err("transfer.integrity"); }
    } else {
        let proof = identity.with_current_interconnect_material(scope, |_, device, _|
            yichen_interconnect::sign_transfer_receiver_receipt(device, TransferReceiverReceiptClaims { protocol_version: 1,
                acceptance, receipt: receipt.clone() }).map_err(map_binary_error))?;
        let final_response = control.action(&Action::ReceiverReceipt { proof })?.response?;
        if !matches!(final_response, Response::Task { task, receipt: Some(ref received), .. }
            if task.state == UnifiedTransferState::Completed && received == &receipt) {
            return Err("transfer.effect_uncertain");
        }
    }
    identity.check_interconnect_scope(scope)?;
    let result = WorkspaceRemoteResourceResult { content_id: resource.content_id.clone(), operation: resource.operation.clone(),
        data: json!({ "member_id": request.member_id, "content_version":request.content_version,
            "asset_id": asset.asset_id, "sha256":asset.sha256, "byte_length":asset.byte_length,
            "cached":true, "range":null, "binary_network_asset_bytes":transferred }) };
    Ok(KnownServerResourceInvocation { resource_result: Ok(result), projection_update: control.projection })
}

fn validate_acceptance(intake: &AppearanceReceiverIntake, receiver: &TransferReceiverIntent,
    accepted: &TransferReceiverCommitAcceptance) -> Result<(), &'static str> {
    let claims = &accepted.claims;
    accepted.validate().map_err(|_| "remote.response_invalid")?;
    if claims.receiver != *receiver || claims.descriptor.identity.source_id != intake.source_id
        || claims.descriptor.identity.idempotency_key != intake.operation_id || claims.descriptor.sink != intake.object
        || claims.descriptor.source.domain != "pixel.appearance" || claims.descriptor.source.version != intake.asset.sha256
        || claims.descriptor.source.object_id != super::transfer_host_runtime::operation_digest(&(&intake.source_id,
            &intake.member, &intake.version, &intake.asset.asset_id)).map_err(super::transfer_host_runtime::control_error)?
        || claims.descriptor.total_bytes != intake.asset.byte_length || claims.sha256 != intake.asset.sha256
        || claims.descriptor.expected_sha256.as_ref() != Some(&intake.asset.sha256)
        || intake.descriptor.as_ref().is_some_and(|old| *old != claims.descriptor)
        || intake.context.as_ref().is_some_and(|old| old.actor != claims.context.actor || old.source_id != claims.context.source_id)
        || intake.acceptance.as_ref().is_some_and(|old| old != accepted) {
        return Err("remote.response_binding_invalid");
    }
    Ok(())
}

pub(super) fn needs_binary_asset(known: &KnownWorkspaceConnection, scope: &AuthenticatedInterconnectScope,
    resource: &WorkspaceRemoteResourceRequest) -> Result<bool, &'static str> {
    let request: crate::server_pixel_room_appearance::AssetRead = serde_json::from_value(resource.arguments.clone())
        .map_err(|_| "remote.capability_arguments_invalid")?;
    let cache = crate::server_pixel_room_appearance::cache_for_profile(&scope.profile)?;
    let manifest = cache.manifest(&format!("received:{}", known.workspace_id), &request.member_id, &request.content_version)?;
    let asset = manifest.asset(&request.asset_id)?;
    // Existing built-in/verified blob reuse still asks the source for its
    // current cache ACK. An unfinished original intake must finish its receipt.
    Ok(!cache.has_blob(asset)? || cache.receiver_intake(&scope.native.personal_workspace_id, &known.workspace_id,
        &receiver_operation(known, scope, &request)?).map_err(super::transfer_host_runtime::control_error)?.is_some())
}

fn receiver_operation(known: &KnownWorkspaceConnection, scope: &AuthenticatedInterconnectScope,
    request: &crate::server_pixel_room_appearance::AssetRead) -> Result<String, &'static str> {
    super::transfer_host_runtime::operation_digest(&("appearance-receive", &known.workspace_id,
        &scope.native.personal_workspace_id, &scope.native.device_id, &request.member_id, &request.content_version, &request.asset_id))
        .map_err(super::transfer_host_runtime::control_error)
}
