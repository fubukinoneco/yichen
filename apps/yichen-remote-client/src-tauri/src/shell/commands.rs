use tauri::{Manager, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use yichen_identity::SecretInput;
use yichen_contracts::RemoteRegistrationSecret;
use yichen_interconnect::client::ClientError;
use std::time::{Duration, Instant};

use crate::{ClientSnapshot, ConversationMutation, ConversationRead, ForumMutation, ForumRead,
    LocalFilesRead, LocalFilesResult, PixelRoomMutation, PixelRoomRead, RemoteClient, SourceSelection};
use super::{ShellState, check_window};

pub(super) fn public_error(error: ClientError) -> String {
    // Raw remote messages/data never enter shell errors or manual diagnostics.
    if crate::connection::is_local_tls_timeout(&error) { return "client.offline".into(); }
    if matches!(&error, ClientError::Remote(failure) if failure.code == "remote.idempotency_conflict"
        && failure.retryability == yichen_contracts::Retryability::Never) {
        return "remote.idempotency_conflict".into();
    }
    match error.code() {
        "server.account_login_required" => "server.account_login_required",
        "server.membership_required" => "server.membership_required",
        "remote.effect_unknown" => "remote.effect_unknown",
        "remote.mutation_outcome_unknown" => "remote.mutation_outcome_unknown",
        "remote.mutation_effect_uncertain" => "remote.mutation_effect_uncertain",
        "server.owner_required" => "server.owner_required",
        "server.authorization_conflict" => "server.authorization_conflict",
        "server.authorization_denied" => "server.authorization_denied",
        "server.authorization_not_active" => "server.authorization_not_active",
        "server.authorization_invalid" => "server.authorization_invalid",
        "server.authorization_not_found" => "server.authorization_not_found",
        "server.authorization_group_not_empty" => "server.authorization_group_not_empty",
        "server.authorization_limit" => "server.authorization_limit",
        "server.authorization_unavailable" => "server.authorization_unavailable",
        "server.authorization_effect_uncertain" => "server.authorization_effect_uncertain",
        "client.conversation_arguments_invalid" => "client.conversation_arguments_invalid",
        "client.forum_arguments_invalid" => "client.forum_arguments_invalid",
        "client.pixel_room_arguments_invalid" => "client.pixel_room_arguments_invalid",
        "remote.capability_forbidden" => "remote.capability_forbidden",
        "remote.request_context_changed" => "remote.request_context_changed",
        "remote.control_busy" => "remote.control_busy",
        "remote.content_unavailable" => "remote.content_unavailable",
        "pixel_room.space_capacity_reached" => "pixel_room.space_capacity_reached",
        "transfer.denied" => "transfer.denied",
        "transfer.conflict" => "transfer.conflict",
        "transfer.revoked" => "transfer.revoked",
        "transfer.expired" => "transfer.expired",
        "transfer.invalid_state" => "transfer.invalid_state",
        "transfer.paused" => "transfer.paused",
        "transfer.integrity" => "transfer.integrity",
        "transfer.receiver_data_corrupt" => "transfer.receiver_data_corrupt",
        "transfer.effect_uncertain" => "transfer.effect_uncertain",
        "transfer.source_unavailable" => "transfer.source_unavailable",
        "transfer.limited" => "transfer.limited",
        "transfer.storage_unavailable" => "transfer.storage_unavailable",
        "transfer.storage_insufficient" => "transfer.storage_insufficient",
        "client.selection_invalid" => "client.selection_invalid",
        "client.selection_expired" => "client.selection_expired",
        "client.selection_unavailable" => "client.selection_unavailable",
        "client.native_files_unsupported" => "client.native_files_unsupported",
        "local_files.denied" => "local_files.denied",
        "local_files.not_found" => "local_files.not_found",
        "local_files.stale_reference" => "local_files.stale_reference",
        "local_files.conflict" => "local_files.conflict",
        "local_files.unavailable" => "local_files.unavailable",
        "local_files.limit_exceeded" => "local_files.limit_exceeded",
        "local_files.invalid_request" | "transfer.invalid_request" => "transfer.invalid_request",
        "remote.timeout" | "remote.transport_interrupted" | "remote.request_timeout" | "remote.request_send_failed" | "remote.response_receive_failed" | "remote.port_closed_or_unreachable"
        | "remote.connection_timed_out" | "remote.connection_failed" | "remote.name_resolution_failed" => "client.offline",
        _ => "client.request_rejected",
    }.into()
}

pub(super) async fn blocking<T: Send + 'static>(client: RemoteClient,
    call: impl FnOnce(RemoteClient) -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(move || call(client)).await.map_err(|_| "client.request_unavailable".to_owned())?
}

async fn changing<T: Send + 'static>(app: tauri::AppHandle, client: RemoteClient,
    call: impl for<'a> FnOnce(RemoteClient, crate::state::BeforeScopeChange<'a>) -> Result<T, String> + Send + 'static) -> Result<T, String> {
    let components = app.state::<ShellState>().components.clone();
    let transition_app = app.clone();
    let (result, retired) = blocking(client, move |client| {
        let _gate = components.enter_retirement().map_err(str::to_owned)?;
        let before = |epoch: &str, scope: Option<&crate::state::Scope>| {
            let settle = || -> Result<(), ClientError> {
                let ids = components.retire_matching(epoch, scope)?;
                if ids.is_empty() { return Ok(()); }
                let deadline = Instant::now() + Duration::from_secs(3);
                let (sender, receiver) = std::sync::mpsc::sync_channel(1);
                let cleanup_app = transition_app.clone();
                let dropped_ids = ids.clone();
                transition_app.run_on_main_thread(move || {
                    let dropped = super::component_view::drop_retired_on_ui(&cleanup_app, dropped_ids).is_ok();
                    let _ = sender.try_send(dropped);
                }).map_err(|_| "component.view_cleanup_pending")?;
                if receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) != Ok(true) {
                    return Err("component.view_cleanup_pending".into());
                }
                components.close_retired_until(&ids, Some(deadline))
            };
            if let Err(error) = settle() {
                client.core.diagnostics.record(crate::FeedbackStage::Component, Err(error.code()), 0);
            }
        };
        let result = call(client.clone(), &before);
        // Some failures follow a committed native revocation. Check facts, not
        // the frontend outcome, and never revive an old port after A-B-A.
        let retired = components.retire_stale();
        if let Err(error) = client.core.pixel_cache.sources.retire_stale() {
            client.core.diagnostics.record(crate::FeedbackStage::PixelRoom, Err(error.code()), 0);
        }
        Ok((result, retired))
    }).await?;
    let ids = match retired {
        Ok(ids) => ids,
        Err(_) => {
            app.state::<ShellState>().client.core.diagnostics.record(crate::FeedbackStage::Component,
                Err("component.port_unavailable"), 0);
            return result;
        }
    };
    if ids.is_empty() { return result; }
    let (sender, mut receiver) = tauri::async_runtime::channel(1);
    let cleanup_app = app.clone();
    let scheduled = app.run_on_main_thread(move || {
        let close_ids = ids.clone();
        let cleanup = super::component_view::drop_retired_on_ui(&cleanup_app, ids);
        if cleanup.is_err() {
            cleanup_app.state::<ShellState>().client.core.diagnostics.record(crate::FeedbackStage::Component,
                Err("component.port_unavailable"), 0);
        } else {
            super::component_view::close_after_drop(&cleanup_app, close_ids);
        }
        let _ = sender.try_send(());
    });
    if scheduled.is_ok() { let _ = receiver.recv().await; }
    else {
        app.state::<ShellState>().client.core.diagnostics.record(crate::FeedbackStage::Component,
            Err("component.port_unavailable"), 0);
    }
    // UI resource teardown cannot turn a confirmed source mutation into a
    // fictitious zero-admission or justify reissuing its business operation.
    result
}

#[tauri::command]
pub(super) async fn client_snapshot(window: WebviewWindow, state: State<'_, ShellState>) -> Result<ClientSnapshot, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| client.snapshot().map_err(str::to_owned)).await
}

#[tauri::command]
pub(super) async fn client_identity_import(window: WebviewWindow, state: State<'_, ShellState>,
    scope_epoch: String, account_name: String, passphrase: String, device_name: String) -> Result<(), String> {
    check_window(&window)?;
    let app = window.app_handle().clone();
    let secret = SecretInput::from_utf8(passphrase).map_err(|_| "client.secret_invalid")?;
    changing(app.clone(), state.client.clone(), move |client, before| {
        let selected = app.dialog().file().add_filter("易辰身份凭证", &["yid"]).blocking_pick_file().ok_or("client.cancelled")?
            .into_path().map_err(|_| "client.selection_invalid")?;
        client.import_identity_before(&scope_epoch, &selected, &account_name, secret, &device_name, before).map_err(str::to_owned)
    }).await
}

#[tauri::command]
pub(super) async fn client_identity_unlock(window: WebviewWindow, state: State<'_, ShellState>,
    scope_epoch: String, person_id: String, passphrase: String) -> Result<(), String> {
    check_window(&window)?;
    let secret = SecretInput::from_utf8(passphrase).map_err(|_| "client.secret_invalid")?;
    changing(window.app_handle().clone(), state.client.clone(), move |client, before|
        client.unlock_identity_before(&scope_epoch, &person_id, secret, before).map_err(str::to_owned)).await
}

#[tauri::command]
pub(super) async fn client_identity_lock(window: WebviewWindow, state: State<'_, ShellState>, scope_epoch: String) -> Result<(), String> {
    check_window(&window)?;
    changing(window.app_handle().clone(), state.client.clone(), move |client, before|
        client.lock_identity_before(&scope_epoch, before).map_err(str::to_owned)).await
}

#[tauri::command]
pub(super) async fn client_source_add(window: WebviewWindow, state: State<'_, ShellState>, scope_epoch: String, invitation: String) -> Result<String, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| client.add_source(&scope_epoch, &invitation).map_err(str::to_owned)).await
}

#[tauri::command]
pub(super) async fn client_source_connect(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection) -> Result<(), String> {
    check_window(&window)?;
    changing(window.app_handle().clone(), state.client.clone(), move |client, before|
        client.connect_before(&selection, before).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_source_page_refresh(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection) -> Result<(), String> {
    check_window(&window)?;
    changing(window.app_handle().clone(), state.client.clone(), move |client, _|
        client.refresh_workspace_page(&selection).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_source_login(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection,
    account_name: String, password: String) -> Result<(), String> {
    check_window(&window)?;
    let secret = RemoteRegistrationSecret::new(password).map_err(|_| "client.secret_invalid")?;
    changing(window.app_handle().clone(), state.client.clone(), move |client, before|
        client.login_before(&selection, account_name, secret, before).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_source_disconnect(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection) -> Result<(), String> {
    check_window(&window)?;
    changing(window.app_handle().clone(), state.client.clone(), move |client, before|
        client.disconnect_before(&selection, before).map_err(str::to_owned)).await
}

#[tauri::command]
pub(super) async fn client_source_forget(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection) -> Result<(), String> {
    check_window(&window)?;
    changing(window.app_handle().clone(), state.client.clone(), move |client, before|
        client.forget_before(&selection, before).map_err(str::to_owned)).await
}

#[tauri::command]
pub(super) async fn client_account_logout(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection) -> Result<(), String> {
    check_window(&window)?;
    changing(window.app_handle().clone(), state.client.clone(), move |client, before|
        client.logout_account_before(&selection, before).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_forum_read(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection,
    read: ForumRead) -> Result<serde_json::Value, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| client.forum_read(&selection, read).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_conversation_read(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection,
    read: ConversationRead) -> Result<yichen_contracts::WorkspaceRemoteCapabilityInvokeResult, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| client.conversation_read(&selection, read).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_conversation_mutate(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection,
    mutation: ConversationMutation) -> Result<yichen_contracts::WorkspaceRemoteCapabilityInvokeResult, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| client.conversation_mutate(&selection, mutation).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_forum_mutate(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection,
    mutation: ForumMutation) -> Result<yichen_contracts::WorkspaceRemoteCapabilityInvokeResult, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| client.forum_mutate(&selection, mutation).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_pixel_room_read(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection,
    read: PixelRoomRead) -> Result<yichen_contracts::WorkspaceRemoteCapabilityInvokeResult, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| client.pixel_room_read(&selection, read).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_pixel_room_mutate(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection,
    mutation: PixelRoomMutation) -> Result<yichen_contracts::WorkspaceRemoteCapabilityInvokeResult, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| client.pixel_room_mutate(&selection, mutation).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_server_authorization_manage(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection,
    request: yichen_contracts::ServerAuthorizationManagementRequest) -> Result<yichen_contracts::ServerAuthorizationManagementResponse, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| client.manage_server_authorization(&selection, request).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_local_files_read(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection,
    read: LocalFilesRead) -> Result<LocalFilesResult, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| client.read_local_files(&selection, read).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_transfer_queue(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection,
    request: yichen_contracts::WorkspaceTransferQueueRequest) -> Result<yichen_contracts::WorkspaceTransferQueuePage, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| client.transfer_queue(&selection, request).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_transfer_query(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection,
    request: yichen_contracts::WorkspaceTransferTaskRequest) -> Result<yichen_contracts::WorkspaceTransferTaskView, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| client.transfer_query(&selection, request).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_transfer_cancel_download(window: WebviewWindow, state: State<'_, ShellState>, selection: SourceSelection,
    request: yichen_contracts::WorkspaceTransferCancelDownloadRequest) -> Result<yichen_contracts::WorkspaceTransferTaskView, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| client.transfer_cancel_download(&selection, request).map_err(public_error)).await
}

#[tauri::command]
pub(super) async fn client_feedback_save(window: WebviewWindow, state: State<'_, ShellState>) -> Result<(), String> {
    check_window(&window)?;
    let app = window.app_handle().clone();
    blocking(state.client.clone(), move |client| {
        let selected = app.dialog().file().set_file_name("yichen-client-feedback.json").add_filter("JSON", &["json"])
            .blocking_save_file().ok_or("client.cancelled")?.into_path().map_err(|_| "client.selection_invalid")?;
        client.export_feedback_to_selected_file(&selected).map_err(str::to_owned)
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{ErrorCategory, ErrorEnvelope, ErrorSeverity, Retryability};

    #[test]
    fn mutation_conflict_shell_error_requires_verified_remote_never_rejection() {
        let conflict = ErrorEnvelope::new("remote.idempotency_conflict", ErrorCategory::Conflict,
            "error.remote.idempotency_conflict", Retryability::Never, ErrorSeverity::Error, "1".repeat(32)).unwrap();
        assert_eq!(public_error(ClientError::Remote(Box::new(conflict.clone()))), "remote.idempotency_conflict");
        assert_eq!(public_error(ClientError::from("remote.idempotency_conflict")), "client.request_rejected");
        let mut retryable = conflict; retryable.retryability = Retryability::Manual;
        assert_eq!(public_error(ClientError::Remote(Box::new(retryable))), "client.request_rejected");
        assert_eq!(public_error(ClientError::from("remote.mutation_outcome_unknown")), "remote.mutation_outcome_unknown");
    }

    #[test]
    fn fixed_file_shell_errors_preserve_uncertainty_without_remote_text_or_native_details() {
        for code in ["remote.mutation_effect_uncertain", "transfer.revoked", "transfer.expired", "transfer.conflict",
            "transfer.storage_insufficient", "transfer.storage_unavailable",
            "local_files.denied", "local_files.stale_reference", "local_files.limit_exceeded"] {
            assert_eq!(public_error(ClientError::from(code)), code);
        }
        let mut rejected = ErrorEnvelope::new("transfer.denied", ErrorCategory::Authorization,
            "error.transfer.denied", Retryability::Never, ErrorSeverity::Error, "1".repeat(32)).unwrap();
        rejected.safe_params.insert("detail".into(), yichen_contracts::SafeValue::String("private-canary".into()));
        assert_eq!(public_error(ClientError::Remote(Box::new(rejected))), "transfer.denied");
        assert_eq!(public_error(ClientError::from("unknown-private-canary")), "client.request_rejected");
    }
}
