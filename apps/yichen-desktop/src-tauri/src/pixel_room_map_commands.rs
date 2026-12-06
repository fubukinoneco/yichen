//! Fixed Desktop map writes retain both their native sender and published source.
use serde_json::json;
use tauri::AppHandle;
use yichen_contracts::{CommandEnvelope, CommandOutcome, CommandResponseEnvelope, RemoteAuthenticatedSession,
    RemoteRequestEffect, ServerPixelRoomWorldReadRange, WorkspaceEntryKind, WorkspacePixelRoomMapBinding,
    WorkspacePixelRoomMapBindingReadRequest, WorkspacePixelRoomMapWriteRequest,
    WorkspaceRemoteCapabilityInvokeRequest, WorkspaceRemoteCapabilityInvokeResult};

use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::interconnect_runtime::{DesktopInterconnectState, invoke_known_server_capability_bound_scoped};
use crate::remote_capability_commands::known_server_connection;
use crate::workspace_connections::{KnownWorkspaceConnection, LocatorAccountSelector, VerifiedLocatorTarget};
use crate::workspace_directory::DesktopWorkspaceState;

pub const CAPTURE_COMMAND: &str = "workspace.pixel_room.map_binding_read";
pub const WRITE_COMMAND: &str = "workspace.pixel_room.map_write_part";
const CHANGED: &str = "remote.request_context_changed";

pub fn capture(
    app: &AppHandle,
    identity: &DesktopIdentityState,
    runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState,
    request: CommandEnvelope<WorkspacePixelRoomMapBindingReadRequest>,
) -> Result<CommandResponseEnvelope<Option<WorkspacePixelRoomMapBinding>>, &'static str> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    request.payload.validate().map_err(|_| "pixel_room.invalid_payload")?;
    if request.command != CAPTURE_COMMAND || request.idempotency.is_some() { return Err("desktop.invalid_command_name"); }
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    let workspace_id = request.payload.workspace_id;
    // Reuse the normal published reader, including its existing minimal-space initialization;
    // this capture never submits an editor intent.
    let read = CommandEnvelope { protocol_version: request.protocol_version, trace: request.trace.clone(),
        command_id: request.command_id.clone(), command: crate::remote_capability_commands::WORKSPACE_REMOTE_CAPABILITY_INVOKE_COMMAND.into(),
        payload: WorkspaceRemoteCapabilityInvokeRequest { workspace_id: workspace_id.clone(), content_id: "server.pixel_room".into(),
            action: "pixel_room.world_read".into(), effect: RemoteRequestEffect::ReadOnly, idempotency_key: None,
            arguments: json!({"channel":"published","byte_offset":0,"max_bytes":1,
                "expected_revision":null,"expected_source_revision":null}) }, idempotency: None };
    let response =
        crate::remote_capability_commands::invoke(app, identity, runtime, workspaces, read)?;
    let CommandOutcome::Succeeded { data } = response.outcome else { return Err("remote.capability_response_invalid"); };
    let range: ServerPixelRoomWorldReadRange = serde_json::from_value(data.data["range"].clone())
        .map_err(|_| "remote.capability_response_invalid")?;
    identity.check_interconnect_scope(&scope)?;
    let known = known_server_connection(&scope.profile, &workspace_id)?;
    let binding = match range.map_write_binding {
        None => None,
        Some(publication) => {
            publication.validate().map_err(|_| "remote.capability_response_invalid")?;
            if publication.published_workspace_id != workspace_id || publication.member_id != range.current_member_id
                || Some(&publication.published_source) != range.published_source.as_ref()
                || known.member_card.as_ref().map(|card| card.claims.member_id.as_str()) != Some(publication.member_id.as_str()) {
                return Err(CHANGED);
            }
            Some(WorkspacePixelRoomMapBinding { schema_version: 1, native_epoch: scope.epoch.clone(),
                owner_person_id: scope.native.owner_person_id.clone(), personal_workspace_id: scope.native.personal_workspace_id.clone(),
                device_id: scope.native.device_id.clone(), connection_sha256: connection_sha256(&scope, &known)?, publication })
        }
    };
    identity.check_interconnect_scope(&scope)?;
    CommandResponseEnvelope::succeeded(request.trace, request.command_id, binding)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub fn write(identity: &DesktopIdentityState, runtime: &DesktopInterconnectState,
    workspaces: &DesktopWorkspaceState, request: CommandEnvelope<WorkspacePixelRoomMapWriteRequest>)
    -> Result<CommandResponseEnvelope<WorkspaceRemoteCapabilityInvokeResult>, &'static str> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    request.payload.validate().map_err(|_| "pixel_room.map_binding_required")?;
    if request.command != WRITE_COMMAND || request.idempotency.is_some() { return Err("desktop.invalid_command_name"); }
    let expected = request.payload.binding;
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    let workspace_id = &expected.publication.published_workspace_id;
    let (workspace_scope, page) = identity.with_current_interconnect_scope(&scope, |profile|
        workspaces.capture_remote_scope(profile.personal_workspace_id(), workspace_id, true))?;
    if page.is_none_or(|page| page.kind != WorkspaceEntryKind::Server || page.workspace_id != *workspace_id) {
        return Err("remote.capability_workspace_mismatch");
    }
    let known = known_server_connection(&scope.profile, workspace_id)?;
    check_binding(&scope, &known, &expected)?;
    let part = request.payload.part;
    let invocation = WorkspaceRemoteCapabilityInvokeRequest { workspace_id: workspace_id.clone(), content_id: "server.pixel_room".into(),
        action: "pixel_room.map_write_part".into(), effect: RemoteRequestEffect::Mutation,
        idempotency_key: Some(part.mutation_id.clone()), arguments: serde_json::to_value(part).map_err(|_| "pixel_room.invalid_payload")? };
    let check = |session: &RemoteAuthenticatedSession| {
        let current = known_server_connection(&scope.profile, workspace_id)?;
        check_binding(&scope, &current, &expected)?;
        if !yichen_interconnect::client::session_matches_member_card(workspace_id, known.member_card.as_ref(), session)
            || session.member_id.as_deref() != Some(expected.publication.member_id.as_str())
            || session.server_id != known.server_id { return Err(CHANGED); }
        // Only bounded in-memory admission runs under the identity guard. The prepared
        // request still addresses this exact old session if logout follows admission.
        identity.with_current_interconnect_scope(&scope, |_| workspaces.check_remote_scope(&workspace_scope))
    };
    let outcome = invoke_known_server_capability_bound_scoped(identity, runtime, &known, invocation, &scope, &check)?;
    // All work below follows a possible physical send. Failure must not assert rollback.
    let result = (|| {
        identity.check_interconnect_scope(&scope)?;
        workspaces.check_remote_scope(&workspace_scope)?;
        let current = known_server_connection(&scope.profile, workspace_id)?;
        check_binding(&scope, &current, &expected)?;
        if let Some(update) = outcome.projection_update {
            crate::interconnect_runtime::commit_authenticated_connection(identity, runtime, &scope, Some(&known),
                update.updated_connection, update.selected_locator.as_ref())?;
            identity.with_current_interconnect_scope(&scope, |_| workspaces.refresh_remote_projection_if_current(
                &workspace_scope, update.entry, update.page))?;
        }
        outcome.capability_result
    })().map_err(|code| if code == "remote.idempotency_conflict" { code } else { "remote.mutation_outcome_unknown" })?;
    CommandResponseEnvelope::succeeded(request.trace, request.command_id, result)
        .map_err(|_| "remote.mutation_outcome_unknown")
}

fn connection_sha256(scope: &AuthenticatedInterconnectScope, known: &KnownWorkspaceConnection) -> Result<String, &'static str> {
    let yichen_contracts::WorkspaceInvitation::Server { server_license } =
        yichen_interconnect::decode_invitation_code(&known.invitation_code).map_err(|_| CHANGED)? else { return Err(CHANGED); };
    if known.workspace_id != server_license.claims.workspace_id || known.server_id.as_deref() != Some(server_license.claims.server_id.as_str()) {
        return Err(CHANGED);
    }
    // Reuse the existing stable native+signed-peer+member binding. Locator changes,
    // display/cache refreshes and renewal of the same member card do not change it.
    VerifiedLocatorTarget::from_server_license(&server_license)?.account_binding_id(scope, &LocatorAccountSelector::for_connection(known)?)
}

fn check_binding(scope: &AuthenticatedInterconnectScope, known: &KnownWorkspaceConnection,
    expected: &WorkspacePixelRoomMapBinding) -> Result<(), &'static str> {
    check_sender(&scope.epoch, &scope.native, known, &connection_sha256(scope, known)?, expected)
}

fn check_sender(epoch: &str, native: &crate::auth::AuthenticatedNativeIdentityContext, known: &KnownWorkspaceConnection, connection: &str,
    expected: &WorkspacePixelRoomMapBinding) -> Result<(), &'static str> {
    if expected.native_epoch != epoch || expected.owner_person_id != native.owner_person_id
        || expected.personal_workspace_id != native.personal_workspace_id || expected.device_id != native.device_id
        || known.kind != WorkspaceEntryKind::Server || known.workspace_id != expected.publication.published_workspace_id
        || known.member_card.as_ref().map(|card| card.claims.member_id.as_str()) != Some(expected.publication.member_id.as_str())
        || connection != expected.connection_sha256 { return Err(CHANGED); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_sender_rejects_epoch_identity_device_workspace_peer_and_member_substitution() {
        let native = crate::auth::AuthenticatedNativeIdentityContext { owner_person_id: "a".repeat(64),
            native_principal_id: "synthetic-native-device".into(), device_id: "b".repeat(32),
            account_name: "synthetic".into(), display_name: "Synthetic".into(), personal_workspace_id: "c".repeat(32) };
        let known: KnownWorkspaceConnection = serde_json::from_value(json!({"workspace_id":"d".repeat(32), "display_name":"Synthetic",
            "kind":"server", "invitation_code":"synthetic-signed-public-license", "server_id":"e".repeat(32), "device_id":null,
            "application_id":null, "member_card":{"claims":{"schema_version":1,"server_id":"e".repeat(32),
                "workspace_id":"d".repeat(32),"member_id":"f".repeat(32),"person_id":"a".repeat(64),"role":"member",
                "status":"active","group_ids":[],"allowed_devices":[],"policy_generation":1,
                "issued_at_unix_ms":1,"expires_at_unix_ms":2},"signature":"synthetic-public-signature"}})).unwrap();
        let expected = WorkspacePixelRoomMapBinding { schema_version: 1, native_epoch: "native-epoch-1".into(),
            owner_person_id: native.owner_person_id.clone(), personal_workspace_id: native.personal_workspace_id.clone(),
            device_id: native.device_id.clone(), connection_sha256: "5".repeat(64),
            publication: yichen_contracts::ServerPixelRoomMapWriteBinding { schema_version: 1, source_epoch: "host-epoch-1".into(),
                published_workspace_id: known.workspace_id.clone(), member_id: "f".repeat(32),
                published_source: yichen_contracts::ServerPixelRoomPublishedSource { owner_person_id: "1".repeat(64),
                    personal_workspace_id: "2".repeat(32), owner_member_id: "3".repeat(32), framework_actor_id: None } } };
        let connection = expected.connection_sha256.clone();
        assert_eq!(check_sender("native-epoch-1", &native, &known, &connection, &expected), Ok(()));
        assert_eq!(check_sender("native-epoch-2", &native, &known, &connection, &expected), Err(CHANGED));
        assert_eq!(check_sender("native-epoch-1", &native, &known, &"6".repeat(64), &expected), Err(CHANGED));
        for field in ["owner_person_id", "personal_workspace_id", "device_id"] {
            let mut changed = serde_json::to_value(&expected).unwrap(); changed[field] = json!("4".repeat(64));
            assert_eq!(check_sender("native-epoch-1", &native, &known, &connection, &serde_json::from_value(changed).unwrap()), Err(CHANGED));
        }
        for path in ["/workspace_id", "/member_card/claims/member_id"] {
            let mut changed = serde_json::to_value(&known).unwrap(); *changed.pointer_mut(path).unwrap() = json!("changed-public-binding");
            assert_eq!(check_sender("native-epoch-1", &native, &serde_json::from_value(changed).unwrap(), &connection, &expected), Err(CHANGED));
        }
        let mut display = known.clone(); display.local_alias = Some("A local alias".into()); display.last_diagnostic = None;
        display.display_name = "A changed display name".into();
        assert_eq!(check_sender("native-epoch-1", &native, &display, &connection, &expected), Ok(()));
    }
}
