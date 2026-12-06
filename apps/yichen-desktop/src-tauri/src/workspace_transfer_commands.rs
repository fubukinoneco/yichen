use super::*;
use crate::mode::DesktopModeState;
use crate::workspace_directory::{DesktopWorkspaceState, RemoteWorkspaceScope, TaskSourceScope};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope, TransferDirection,
    TransferManagementRequest as Action, TransferManagementResponse as Response,
    WorkspaceTransferCancelDownloadRequest, WorkspaceTransferQueuePage, WorkspaceTransferQueueRequest,
    WorkspaceTransferTaskRequest, WorkspaceTransferTaskView, UnifiedTransferState};

#[derive(Clone)]
pub(super) struct SelectedServer {
    pub(super) scope: AuthenticatedInterconnectScope,
    pub(super) workspace_scope: RemoteWorkspaceScope,
    pub(super) task_source_scope: Option<TaskSourceScope>,
    pub(super) known: KnownWorkspaceConnection,
}

pub(super) fn capture(app: &AppHandle, workspace_id: &str) -> Result<SelectedServer, &'static str> {
    capture_server(app, workspace_id, true).map(|(selected, _)| selected)
}

fn capture_server_scope(workspaces: &DesktopWorkspaceState, local_workspace_id: &str, workspace_id: &str,
    require_active: bool) -> Result<(RemoteWorkspaceScope, bool), &'static str> {
    let (workspace_scope, page) = workspaces.capture_remote_scope(local_workspace_id, workspace_id, require_active)?;
    if !page.is_some_and(|page| page.kind == WorkspaceEntryKind::Server && page.workspace_id == workspace_id) {
        return Err("remote.resource_binding_invalid");
    }
    let active = workspaces.list(local_workspace_id)?.active_workspace_id.as_deref() == Some(workspace_id);
    workspaces.check_remote_scope(&workspace_scope)?;
    Ok((workspace_scope, active))
}

fn capture_server(app: &AppHandle, workspace_id: &str, require_active: bool)
    -> Result<(SelectedServer, bool), &'static str> {
    capture_server_for_scope(app, authenticated_scope(app)?, workspace_id, require_active)
}

fn authenticated_scope(app: &AppHandle) -> Result<AuthenticatedInterconnectScope, &'static str> {
    if !app.state::<DesktopModeState>().workspace_client_available()? { return Err("workspace.client_unavailable"); }
    app.state::<DesktopIdentityState>().authenticated_interconnect_scope()?.ok_or("identity.authentication_required")
}

pub(super) fn capture_personal_source(app: &AppHandle, workspace_id: &str)
    -> Result<Option<AuthenticatedInterconnectScope>, &'static str> {
    let scope = authenticated_scope(app)?;
    app.state::<DesktopIdentityState>().check_interconnect_scope(&scope)?;
    Ok((workspace_id == scope.native.personal_workspace_id).then_some(scope))
}

fn capture_server_for_scope(app: &AppHandle, scope: AuthenticatedInterconnectScope, workspace_id: &str, require_active: bool)
    -> Result<(SelectedServer, bool), &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let workspaces = app.state::<DesktopWorkspaceState>();
    identity.check_interconnect_scope(&scope)?;
    let (workspace_scope, active) = identity.with_current_interconnect_scope(&scope, |profile| {
        capture_server_scope(&workspaces, profile.personal_workspace_id(), workspace_id, require_active)
    })?;
    let known = WorkspaceConnectionStore::load(&scope.profile)?.into_iter()
        .find(|known| known.workspace_id == workspace_id && known.kind == WorkspaceEntryKind::Server && known.member_card.is_some())
        .ok_or("workspace.remote_projection_unavailable")?;
    identity.check_interconnect_scope(&scope)?;
    workspaces.check_remote_scope(&workspace_scope)?;
    Ok((SelectedServer { scope, workspace_scope, task_source_scope: None, known }, active))
}

fn capture_native_source(app: &AppHandle, workspace_id: &str)
    -> Result<(AuthenticatedInterconnectScope, Option<transfer_host_runtime::CapturedNativeTransferSource>), &'static str> {
    let scope = authenticated_scope(app)?;
    let identity = app.state::<DesktopIdentityState>();
    let native = transfer_host_runtime::CapturedNativeTransferSource::capture(app, &scope, workspace_id)?;
    identity.check_interconnect_scope(&scope)?;
    Ok((scope, native))
}

fn retain_active_download_control(task: &mut yichen_contracts::TransferTaskStatus, active: bool) {
    task.can_cancel &= active;
}

fn qualify_remote_download_cancel(task: &yichen_contracts::TransferTaskStatus, expected_revision: u64)
    -> Result<(), &'static str> {
    if task.direction != TransferDirection::Download { return Err("transfer.denied"); }
    if task.state == UnifiedTransferState::Cancelled {
        return if expected_revision.checked_add(1) == Some(task.revision) { Ok(()) }
            else { Err("transfer.conflict") };
    }
    if !task.can_cancel { return Err("transfer.denied"); }
    if task.revision != expected_revision { return Err("transfer.conflict"); }
    Ok(())
}

impl SelectedServer {
    pub(super) fn check_workspace(&self, workspaces: &DesktopWorkspaceState) -> Result<(), &'static str> {
        match &self.task_source_scope {
            Some(scope) => workspaces.check_task_source_scope(scope),
            None => workspaces.check_remote_scope(&self.workspace_scope),
        }
    }
    pub(super) fn retain_accepted_task(&mut self, app: &AppHandle, descriptor: &yichen_contracts::UnifiedTransferDescriptor)
        -> Result<(), &'static str> {
        if descriptor.identity.source_id != self.known.workspace_id { return Err("remote.response_binding_invalid"); }
        if self.task_source_scope.is_none() {
            self.task_source_scope = Some(app.state::<DesktopWorkspaceState>().retain_accepted_task_source_scope(
                &self.workspace_scope, descriptor, self.known.server_id.as_deref().ok_or("remote.response_binding_invalid")?)?);
        }
        self.check_workspace(&app.state::<DesktopWorkspaceState>())
    }
}

/// The caller has just loaded this association through the current local file
/// owner. A descriptor-less uncertain send is not proof of task acceptance.
pub(super) fn capture_existing_task(app: &AppHandle, binding: &yichen_local_files::NativeFileTransferRequestBinding)
    -> Result<SelectedServer, &'static str> {
    let Some(descriptor) = &binding.descriptor else { return capture(app, &binding.remote_source_id); };
    if !app.state::<DesktopModeState>().workspace_client_available()? { return Err("workspace.client_unavailable"); }
    descriptor.validate().map_err(|_| "remote.response_binding_invalid")?;
    if descriptor.identity.source_id != binding.remote_source_id || descriptor.identity.idempotency_key != binding.request.operation_id {
        return Err("remote.response_binding_invalid");
    }
    let identity = app.state::<DesktopIdentityState>();
    let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
    let workspaces = app.state::<DesktopWorkspaceState>();
    let (workspace_scope, page) = identity.with_current_interconnect_scope(&scope, |profile|
        workspaces.capture_remote_scope(profile.personal_workspace_id(), &binding.remote_source_id, false))?;
    if !page.is_some_and(|page| page.kind == WorkspaceEntryKind::Server && page.workspace_id == binding.remote_source_id) {
        return Err("remote.resource_binding_invalid");
    }
    let known = WorkspaceConnectionStore::load(&scope.profile)?.into_iter()
        .find(|known| known.workspace_id == binding.remote_source_id && known.kind == WorkspaceEntryKind::Server)
        .ok_or("workspace.remote_projection_unavailable")?;
    let WorkspaceInvitation::Server { server_license } = decode_invitation_code(&known.invitation_code)
        .map_err(|_| "workspace.invitation_invalid")? else { return Err("workspace.invitation_target_mismatch"); };
    if known.server_id.as_deref() != Some(binding.server_id.as_str()) || server_license.claims.server_id != binding.server_id
        || server_license.claims.workspace_id != binding.remote_source_id || server_license.claims.tls_certificate_sha256 != binding.tls_certificate_sha256
        || !matches!(&binding.actor, yichen_contracts::TransferActor::ServerMember { member_id, device_id }
            if device_id == &scope.native.device_id && Some(member_id) == known.member_card.as_ref().map(|card| &card.claims.member_id)) {
        return Err("remote.request_context_changed");
    }
    let task_source_scope = Some(identity.with_current_interconnect_scope(&scope, |profile|
        workspaces.capture_accepted_task_source_scope(profile.personal_workspace_id(), descriptor, &binding.server_id))?);
    identity.check_interconnect_scope(&scope)?;
    Ok(SelectedServer { scope, workspace_scope, task_source_scope, known })
}

pub(super) fn apply_control(app: &AppHandle, selected: &mut SelectedServer,
    control: transfer_client_runtime::NativeTransferControl, mutation: bool) -> Result<Response, &'static str> {
    apply_control_result(app, selected, control.response, control.projection_update, mutation)
}

pub(super) fn apply_control_result(app: &AppHandle, selected: &mut SelectedServer,
    response: Result<Response, &'static str>, projection_update: Option<KnownServerProjection>,
    mutation: bool) -> Result<Response, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let runtime = app.state::<DesktopInterconnectState>();
    let workspaces = app.state::<DesktopWorkspaceState>();
    let check = (|| {
        identity.check_interconnect_scope(&selected.scope)?;
        selected.check_workspace(&workspaces)
    })();
    let changed = |code| if mutation { "remote.mutation_effect_uncertain" } else { code };
    check.map_err(changed)?;
    if let Some(update) = projection_update {
        crate::interconnect_runtime::commit_authenticated_connection(
            &identity, &runtime, &selected.scope, Some(&selected.known),
            update.updated_connection.clone(), update.selected_locator.as_ref(),
        ).map_err(changed)?;
        selected.known = update.updated_connection;
        identity.with_current_interconnect_scope(&selected.scope, |_| {
            match &selected.task_source_scope {
                Some(scope) => workspaces.refresh_task_source_projection_if_current(scope, update.entry, update.page),
                None => workspaces.refresh_remote_projection_if_current(&selected.workspace_scope, update.entry, update.page),
            }
        }).map_err(changed)?;
    }
    response
}

pub(super) fn public_task(workspace_id: &str, response: Response) -> Result<WorkspaceTransferTaskView, &'static str> {
    yichen_interconnect::client::transfer_task_view(workspace_id, response)
}

pub(crate) fn handle_queue(app: &AppHandle, request: CommandEnvelope<WorkspaceTransferQueueRequest>)
    -> Result<CommandResponseEnvelope<WorkspaceTransferQueuePage>, &'static str> {
    let trace = validate_command(&request, "workspace.transfer.queue")?;
    request.payload.validate().map_err(|_| "transfer.invalid_request")?;
    let runtime = app.state::<DesktopInterconnectState>();
    let _work = runtime.register_owned_source_work()?;
    let (scope, native) = capture_native_source(app, &request.payload.workspace_id)?;
    if let Some(native) = native {
        return CommandResponseEnvelope::succeeded(trace, request.command_id, native.queue(&request.payload)?)
            .map_err(|_| "desktop.response_envelope_unavailable");
    }
    let (mut selected, active) = capture_server_for_scope(app, scope, &request.payload.workspace_id, false)?;
    let action = Action::Queue { after_sequence: request.payload.after_sequence, limit: request.payload.limit };
    let control = transfer_client_runtime::manage(&app.state::<DesktopIdentityState>(), &runtime,
        &selected.known, &selected.scope, &action)?;
    let Response::Queue { mut tasks, next_sequence } = apply_control(app, &mut selected, control, false)?
        else { return Err("remote.response_binding_invalid"); };
    for task in &mut tasks { retain_active_download_control(task, active); }
    CommandResponseEnvelope::succeeded(trace, request.command_id,
        WorkspaceTransferQueuePage { workspace_id: request.payload.workspace_id, tasks, next_sequence })
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub(crate) fn handle_query(app: &AppHandle, request: CommandEnvelope<WorkspaceTransferTaskRequest>)
    -> Result<CommandResponseEnvelope<WorkspaceTransferTaskView>, &'static str> {
    let trace = validate_command(&request, "workspace.transfer.query")?;
    request.payload.validate().map_err(|_| "transfer.invalid_request")?;
    let runtime = app.state::<DesktopInterconnectState>();
    let _work = runtime.register_owned_source_work()?;
    let (scope, native) = capture_native_source(app, &request.payload.workspace_id)?;
    if let Some(native) = native {
        return CommandResponseEnvelope::succeeded(trace, request.command_id, native.query(&request.payload)?)
            .map_err(|_| "desktop.response_envelope_unavailable");
    }
    let (mut selected, active) = capture_server_for_scope(app, scope, &request.payload.workspace_id, false)?;
    let action = Action::Query { identity: request.payload.identity };
    let control = transfer_client_runtime::manage(&app.state::<DesktopIdentityState>(), &runtime,
        &selected.known, &selected.scope, &action)?;
    let mut view = public_task(&request.payload.workspace_id, apply_control(app, &mut selected, control, false)?)?;
    retain_active_download_control(&mut view.task, active);
    CommandResponseEnvelope::succeeded(trace, request.command_id, view).map_err(|_| "desktop.response_envelope_unavailable")
}

pub(crate) fn handle_cancel_download(app: &AppHandle, request: CommandEnvelope<WorkspaceTransferCancelDownloadRequest>)
    -> Result<CommandResponseEnvelope<WorkspaceTransferTaskView>, &'static str> {
    let trace = validate_command(&request, "workspace.transfer.cancel_download")?;
    request.payload.validate().map_err(|_| "transfer.invalid_request")?;
    let runtime = app.state::<DesktopInterconnectState>();
    let _work = runtime.register_owned_source_work()?;
    let (scope, native) = capture_native_source(app, &request.payload.workspace_id)?;
    if native.is_some() {
        let view = super::file_transfer_client::cancel_personal(app, &request.payload)?;
        return CommandResponseEnvelope::succeeded(trace, request.command_id, view)
            .map_err(|_| "desktop.response_envelope_unavailable");
    }
    let (mut selected, _) = capture_server_for_scope(app, scope, &request.payload.workspace_id, true)?;
    let identity = app.state::<DesktopIdentityState>();
    let query = transfer_client_runtime::manage(&identity, &runtime, &selected.known, &selected.scope,
        &Action::Query { identity: request.payload.identity.clone() })?;
    let current = public_task(&request.payload.workspace_id, apply_control(app, &mut selected, query, false)?)?;
    qualify_remote_download_cancel(&current.task, request.payload.expected_revision)?;
    let action = Action::Cancel { identity: request.payload.identity, expected_revision: request.payload.expected_revision };
    let control = transfer_client_runtime::manage(&identity, &runtime, &selected.known, &selected.scope, &action)?;
    let view = public_task(&request.payload.workspace_id, apply_control(app, &mut selected, control, true)?)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, view).map_err(|_| "desktop.response_envelope_unavailable")
}

pub(crate) fn handle_upload(app: &AppHandle, request: CommandEnvelope<yichen_contracts::WorkspaceTransferUploadRequest>)
    -> Result<CommandResponseEnvelope<WorkspaceTransferTaskView>, &'static str> {
    let trace = validate_command(&request, "workspace.transfer.upload")?;
    let view = super::file_transfer_client::start_upload(app, &request.payload)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, view).map_err(|_| "desktop.response_envelope_unavailable")
}

pub(crate) fn handle_download(app: &AppHandle, request: CommandEnvelope<yichen_contracts::WorkspaceTransferDownloadRequest>)
    -> Result<CommandResponseEnvelope<WorkspaceTransferTaskView>, &'static str> {
    let trace = validate_command(&request, "workspace.transfer.download")?;
    let view = super::file_transfer_client::start_download(app, &request.payload)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, view).map_err(|_| "desktop.response_envelope_unavailable")
}

pub(super) fn validate_command<T>(request: &CommandEnvelope<T>, command: &str) -> Result<TraceContext, &'static str> {
    request.validate().map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != command { return Err("desktop.invalid_command_name"); }
    request.trace.child(ipc::random_hex(8)?).map_err(|_| "desktop.trace_unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{TransferActor, TransferCommitReceipt, TransferCommitStatus,
        TransferObjectRef, TransferTaskCategory, TransferTaskStatus, UnifiedTransferIdentity};

    fn connected_projection() -> (WorkspaceEntry, WorkspacePageDeclaration) {
        let entry = WorkspaceEntry {
            workspace_id: "authenticated-source".into(), display_name: "Authenticated source".into(),
            kind: WorkspaceEntryKind::Server, connection_state: yichen_contracts::WorkspaceConnectionState::Connected,
            is_current: false, server_id: Some("source-server".into()), device_id: None, local_alias: None,
            cached_role: Some(yichen_contracts::WorkspaceCachedRole::Member), cached_role_id: Some("member".into()),
            cached_role_display_name: Some("Member".into()), public_description: None,
            cached_role_at_unix_ms: Some(1), last_diagnostic: None,
        };
        let page = WorkspacePageDeclaration { schema_version: yichen_contracts::WORKSPACE_PAGE_SCHEMA_VERSION,
            workspace_id: entry.workspace_id.clone(), display_name: entry.display_name.clone(),
            kind: entry.kind, public_description: None, fixed_modules: vec![], components: vec![],
            channels: vec![], missing_components: vec![] };
        (entry, page)
    }

    #[test]
    fn native_upload_cancel_does_not_expand_the_existing_remote_download_command() {
        let mut original = task(); original.can_cancel = true;
        assert_eq!(qualify_remote_download_cancel(&original, original.revision), Ok(()));
        assert_eq!(qualify_remote_download_cancel(&original, original.revision + 1), Err("transfer.conflict"));
        for direction in [TransferDirection::Upload, TransferDirection::LocalCopy] {
            original.direction = direction;
            assert_eq!(qualify_remote_download_cancel(&original, original.revision), Err("transfer.denied"));
        }
        original.direction = TransferDirection::Download; original.can_cancel = false;
        assert_eq!(qualify_remote_download_cancel(&original, original.revision), Err("transfer.denied"));
    }

    #[test]
    fn cancelled_remote_download_accepts_only_the_original_retry_revision() {
        let mut original = task();
        original.revision = 5;
        original.state = UnifiedTransferState::Cancelled;
        original.can_cancel = false;
        assert_eq!(qualify_remote_download_cancel(&original, 4), Ok(()));
        for unrelated in [3, 5, u64::MAX] {
            assert_eq!(qualify_remote_download_cancel(&original, unrelated), Err("transfer.conflict"));
        }
        original.direction = TransferDirection::Upload;
        assert_eq!(qualify_remote_download_cancel(&original, 4), Err("transfer.denied"));
    }

    #[test]
    fn inactive_authenticated_transfer_reads_do_not_switch_workspace_or_grant_download_control() {
        let workspaces = DesktopWorkspaceState::default();
        let (entry, page) = connected_projection();
        workspaces.install_remote_projection("native-source", entry.clone(), page).unwrap();
        let (read_scope, active) = capture_server_scope(&workspaces, "native-source", &entry.workspace_id, false).unwrap();
        assert!(!active);
        assert_eq!(workspaces.list("native-source").unwrap().active_workspace_id.as_deref(), Some("native-source"));
        workspaces.check_remote_scope(&read_scope).unwrap();
        assert_eq!(capture_server_scope(&workspaces, "native-source", &entry.workspace_id, true).err(),
            Some("workspace.page_not_active"));
        let mut status = task(); status.can_cancel = true;
        retain_active_download_control(&mut status, active);
        assert!(!status.can_cancel);
        workspaces.switch("native-source", &entry.workspace_id).unwrap();
        let (_, active) = capture_server_scope(&workspaces, "native-source", &entry.workspace_id, true).unwrap();
        status.can_cancel = true;
        retain_active_download_control(&mut status, active);
        assert!(status.can_cancel);
        status.can_cancel = false;
        retain_active_download_control(&mut status, active);
        assert!(!status.can_cancel, "the renderer cannot add a Host-denied action");
    }

    #[test]
    fn transfer_read_results_stay_fenced_by_workspace_selection_and_owner_epochs() {
        let workspaces = DesktopWorkspaceState::default();
        let (entry, page) = connected_projection();
        workspaces.install_remote_projection("native-source", entry.clone(), page).unwrap();
        let (read_scope, _) = capture_server_scope(&workspaces, "native-source", &entry.workspace_id, false).unwrap();
        workspaces.switch("native-source", &entry.workspace_id).unwrap();
        workspaces.switch("native-source", "native-source").unwrap();
        assert_eq!(workspaces.check_remote_scope(&read_scope), Err("remote.request_context_changed"));
        let (read_scope, _) = capture_server_scope(&workspaces, "native-source", &entry.workspace_id, false).unwrap();
        workspaces.list("different-native-owner").unwrap();
        assert_eq!(workspaces.check_remote_scope(&read_scope), Err("remote.request_context_changed"));
        assert_eq!(capture_server_scope(&workspaces, "different-native-owner", &entry.workspace_id, false).err(),
            Some("remote.resource_binding_invalid"));
    }

    #[test]
    fn transfer_read_source_requires_current_connected_server_projection() {
        let workspaces = DesktopWorkspaceState::default();
        let (mut entry, page) = connected_projection();
        workspaces.install_remote_projection("native-source", entry.clone(), page.clone()).unwrap();
        let (read_scope, _) = capture_server_scope(&workspaces, "native-source", &entry.workspace_id, false).unwrap();
        assert_eq!(capture_server_scope(&workspaces, "native-source", "foreign-source", false).err(),
            Some("remote.resource_binding_invalid"));
        for state in [yichen_contracts::WorkspaceConnectionState::Disconnected,
            yichen_contracts::WorkspaceConnectionState::SessionExpired] {
            entry.connection_state = state;
            workspaces.remember_disconnected_workspace("native-source", entry.clone()).unwrap();
            assert_eq!(workspaces.check_remote_scope(&read_scope), Err("remote.request_context_changed"));
            assert_eq!(capture_server_scope(&workspaces, "native-source", &entry.workspace_id, false).err(),
                Some("remote.resource_binding_invalid"));
        }
        entry.connection_state = yichen_contracts::WorkspaceConnectionState::Connected;
        workspaces.install_remote_projection("native-source", entry.clone(), page).unwrap();
        assert_eq!(workspaces.check_remote_scope(&read_scope), Err("remote.request_context_changed"),
            "a reconnect cannot revive the expired projection generation");
    }

    fn task() -> TransferTaskStatus {
        TransferTaskStatus {
            identity: UnifiedTransferIdentity {
                protocol_version: 1, source_id: "source".into(), transfer_id: "task".into(),
                idempotency_key: "operation".into(),
            },
            category: TransferTaskCategory::File, direction: TransferDirection::Download,
            state: UnifiedTransferState::Completed, total_bytes: 8, verified_bytes: 8, sent_bytes: 8,
            accepted_sequence: 1, revision: 4, display_name: None, owner: None, can_cancel: false, error: None,
        }
    }

    fn receipt(task: &TransferTaskStatus) -> TransferCommitReceipt {
        TransferCommitReceipt {
            identity: task.identity.clone(), status: TransferCommitStatus::Committed,
            object: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "native-destination".into(),
                version: "1".into(), binding_generation: 1 },
            storage_owner: "native-storage".into(),
            actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "native-device".into() },
            size_bytes: task.total_bytes, sha256: "a".repeat(64), receipt_id: "native-receipt".into(),
        }
    }

    #[test]
    fn task_projection_keeps_current_visibility_and_only_safe_receipt_facts() {
        let task = task();
        let receipt = receipt(&task);
        receipt.validate().expect("receipt contract");
        let result = Response::Task { task: task.clone(), acceptance: None, receipt: Some(receipt.clone()) };
        let public = public_task("source", result.clone()).expect("safe task view");
        assert_eq!(public.receipt.as_ref().expect("receipt").sha256, receipt.sha256);
        assert!(public.task.owner.is_none());
        assert!(public.task.display_name.is_none());
        let json = serde_json::to_value(public).expect("renderer projection");
        assert_eq!(json["receipt"].as_object().expect("summary").len(), 2);
        for forbidden in ["acceptance", "actor", "object", "storage_owner", "receipt_id", "device_id", "ticket", "context"] {
            assert!(!json.to_string().contains(forbidden), "not projected: {forbidden}");
        }
        assert!(public_task("other-source", result).is_err());
        assert!(public_task("source", Response::Task { task: task.clone(), acceptance: None, receipt: None }).is_err());
        let mut inconsistent = task.clone();
        inconsistent.verified_bytes -= 1;
        assert!(public_task("source", Response::Task { task: inconsistent, acceptance: None, receipt: Some(receipt.clone()) }).is_err());
        let mut inconsistent = task.clone();
        inconsistent.state = UnifiedTransferState::Failed;
        assert!(public_task("source", Response::Task { task: inconsistent, acceptance: None, receipt: Some(receipt.clone()) }).is_err());
        let mut wrong_size = receipt;
        wrong_size.size_bytes -= 1;
        assert!(public_task("source", Response::Task { task, acceptance: None, receipt: Some(wrong_size) }).is_err());
    }
}
