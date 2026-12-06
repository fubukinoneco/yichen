//! Local-owner-only IPC. A remote adapter never invokes these commands or
//! supplies an actor, source path, database or publication rule.

use tauri::{AppHandle, Manager};
use yichen_contracts::{
    LocalFileEffectReceipt, LocalFileEntryView, LocalFileListPage, LocalFileListRequest, LocalFileQualificationRequest, LocalFileQualificationOutcome,
    LocalFileMutationRequest, LocalFileMutationSubmission, LocalFileRootView,
    LocalFilePublishDirectoryRequest, LocalFileDirectoryPublicationReceipt,
    LocalFileDirectoryTargetsRequest, LocalFileDirectoryTargetsPage, LocalFileEnterPublishedDirectoryRequest,
    LocalFilePublishRootRequest, LocalFileRootPublicationReceipt,
    LocalFilePendingPublicationsRequest, LocalFilePendingPublicationsPage,
    LocalFileDirectorySharingRequest, LocalFileDirectorySharingReceipt,
    LocalFileDirectoryBindingRequest, LocalFileDirectoryBindingReceipt,
    LocalFileViewLease, LocalFileViewDirectory, LocalFilePublishedEntrySelector,
    LocalFileShortcutView, LocalFileShortcutSaveRequest, LocalFileShortcutDeleteRequest,
    LocalFileWindowCloseAck,
    TransferTaskStatus,
};
use yichen_local_files::FileError;

#[path = "local_files/recycle.rs"]
pub(crate) mod recycle;
#[path = "local_files/diagnostics.rs"]
mod diagnostics;
pub(crate) use diagnostics::local_files_browse_diagnostics;

use crate::{
    auth::DesktopIdentityState,
    local_file_runtime::{CapturedLocalFileDomain, DesktopLocalFilesState, captured_owner_domain},
};

#[tauri::command]
pub(crate) async fn local_files_roots(
    app: AppHandle,
    view: Option<LocalFileViewLease>,
) -> Result<Vec<LocalFileRootView>, &'static str> {
    with_owner(app, false, move |domain, now| {
        if let Some(view) = &view { domain.manager.discover_roots_in_browse_view(&domain.actor, view, now) }
        else { domain.manager.discover_root_views(&domain.actor, now) }
    })
    .await
}

/// Persistent bound IDs for local sharing management, never This PC choices.
/// Metadata remains Unchecked; publish_root performs the actual native proof.
#[tauri::command]
pub(crate) async fn local_files_known_roots(app: AppHandle) -> Result<Vec<LocalFileRootView>, &'static str> {
    with_owner(app, false, |domain, _| domain.manager.known_root_views(&domain.actor)).await
}

#[tauri::command]
pub(crate) async fn local_files_enter_root(
    app: AppHandle,
    root_id: String,
    view: Option<LocalFileViewLease>,
) -> Result<LocalFileEntryView, &'static str> {
    diagnostics::with_browse_owner(app, diagnostics::Stage::Enter, view.clone(), None, false, move |domain, now, _| {
        if let Some(view) = &view { domain.manager.enter_choice_in_browse_view(&domain.actor, &root_id, view, now) }
        else { domain.manager.enter_discovered_root(&domain.actor, &root_id, now) }
    }, diagnostics::Summary::entry)
    .await
}

#[tauri::command]
pub(crate) async fn local_files_list(
    app: AppHandle,
    request: LocalFileListRequest,
    view: Option<LocalFileViewLease>,
) -> Result<LocalFileListPage, &'static str> {
    diagnostics::with_browse_owner(app, diagnostics::Stage::List, view.clone(), Some(request.page_size as usize), request.cursor.is_some(), move |domain, now, _| {
        if let Some(view) = &view { domain.manager.list_in_browse_view(&domain.actor, &request, view, now) }
        else { domain.manager.list(&domain.actor, &request, now) }
    }, diagnostics::Summary::page)
    .await
}

#[tauri::command]
pub(crate) async fn local_files_qualify(
    app: AppHandle,
    view: LocalFileViewLease,
    request: LocalFileQualificationRequest,
) -> Result<Vec<LocalFileQualificationOutcome>, &'static str> {
    diagnostics::with_browse_owner(app, diagnostics::Stage::Qualify, Some(view.clone()), Some(request.selectors.len()), false, move |domain, now, trace| {
        domain.manager.qualify_display_entries_traced(&domain.actor, &view, &request, now,
            |slot, error| trace.child(slot, error), |point| trace.checkpoint(point))
    }, |rows| diagnostics::Summary::qualification(rows)).await
}

#[tauri::command]
pub(crate) async fn local_files_shortcut_lookup(app: AppHandle, view: LocalFileViewLease,
    request: LocalFileShortcutSaveRequest) -> Result<Option<LocalFileShortcutView>, &'static str> {
    with_owner(app, false, move |domain, _| {
        domain.manager.lookup_saved_file_shortcut(&domain.actor, &view, &request)
    }).await
}

#[tauri::command]
pub(crate) async fn local_files_read_preview(
    app: AppHandle,
    entry_ref: String,
    expected_revision: String,
    max_bytes: u32,
    view: Option<LocalFileViewLease>,
) -> Result<tauri::ipc::Response, &'static str> {
    let bytes = with_owner(app, false, move |domain, now| {
        if let Some(view) = &view { domain.manager.read_preview_in_browse_view(&domain.actor, view,
            &entry_ref, &expected_revision, max_bytes, now) } else { domain.manager.read_preview(
            &domain.actor,
            &entry_ref,
            &expected_revision,
            max_bytes,
            now,
        ) }
    })
    .await?;
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
pub(crate) async fn local_files_mutate(
    app: AppHandle,
    request: LocalFileMutationRequest,
) -> Result<LocalFileMutationSubmission, &'static str> {
    let captured_app = app.clone();
    with_owner(app, true, move |domain, now| {
        let cross_volume = match domain.manager.is_cross_volume_move_request(&domain.actor, &request, now) {
            Ok(value) => value,
            Err(FileError::InvalidRequest | FileError::Denied | FileError::NotFound | FileError::StaleReference
                | FileError::Conflict | FileError::Unavailable | FileError::SourceUnsupported
                | FileError::SourceUnavailable | FileError::LimitExceeded) => false,
            Err(error) => return Err(error),
        };
        if cross_volume {
            let scope = captured_app.state::<DesktopIdentityState>().authenticated_interconnect_scope()
                .map_err(|_| FileError::Denied)?.ok_or(FileError::Denied)?;
            captured_app.state::<crate::interconnect_runtime::DesktopTransferHostState>()
                .local_copy_for_owner(&captured_app, &scope)
                .and_then(|runtime| runtime.submit(&request, now))
                .map_err(crate::interconnect_runtime::move_core_error)
        } else {
            domain.manager.mutate_receipted(&domain.actor, &request, now)
                .map(|effect| LocalFileMutationSubmission { effect, accepted_transfer: None })
        }
    })
    .await
}

#[tauri::command]
pub(crate) async fn local_files_lookup_effect(
    app: AppHandle,
    operation_id: String,
) -> Result<Option<LocalFileEffectReceipt>, &'static str> {
    with_owner(app, false, move |domain, _| {
        domain.manager.lookup_effect(&domain.actor, &operation_id)
    })
    .await
}

#[tauri::command]
pub(crate) async fn local_files_lookup_move_acceptance(app: AppHandle, operation_id: String)
    -> Result<Option<TransferTaskStatus>, &'static str> {
    let captured_app = app.clone();
    with_owner(app, false, move |_domain, now| {
        let scope = captured_app.state::<DesktopIdentityState>().authenticated_interconnect_scope()
            .map_err(|_| FileError::Denied)?.ok_or(FileError::Denied)?;
        captured_app.state::<crate::interconnect_runtime::DesktopTransferHostState>()
            .local_copy_for_owner(&captured_app, &scope)
            .and_then(|runtime| runtime.lookup_accepted(&operation_id, now))
            .map_err(crate::interconnect_runtime::move_core_error)
    }).await
}

#[tauri::command]
pub(crate) async fn local_files_register_directory_binding(app: AppHandle, request: LocalFileDirectoryBindingRequest)
    -> Result<LocalFileDirectoryBindingReceipt, &'static str> {
    with_owner(app, true, move |domain, now| domain.manager.register_directory_binding_receipted(&domain.actor, &request, now)).await
}

#[tauri::command]
pub(crate) async fn local_files_lookup_directory_binding(app: AppHandle, operation_id: String)
    -> Result<Option<LocalFileDirectoryBindingReceipt>, &'static str> {
    with_owner(app, true, move |domain, _| domain.manager.lookup_directory_binding(&domain.actor, &operation_id)).await
}

#[tauri::command]
pub(crate) async fn local_files_publish_directory(app: AppHandle, request: LocalFilePublishDirectoryRequest)
    -> Result<LocalFileDirectoryPublicationReceipt, &'static str> {
    with_owner(app, true, move |domain, now| domain.manager.publish_directory(&domain.actor, &request, now)).await
}

#[tauri::command]
pub(crate) async fn local_files_lookup_directory_publication(app: AppHandle, operation_id: String)
    -> Result<Option<LocalFileDirectoryPublicationReceipt>, &'static str> {
    with_owner(app, true, move |domain, _| domain.manager.lookup_directory_publication(&domain.actor, &operation_id)).await
}

#[tauri::command]
pub(crate) async fn local_files_publish_root(app: AppHandle, request: LocalFilePublishRootRequest)
    -> Result<LocalFileRootPublicationReceipt, &'static str> {
    with_owner(app, true, move |domain, _| domain.manager.publish_root(&domain.actor, &request)).await
}

#[tauri::command]
pub(crate) async fn local_files_lookup_root_publication(app: AppHandle, operation_id: String)
    -> Result<Option<LocalFileRootPublicationReceipt>, &'static str> {
    with_owner(app, true, move |domain, _| domain.manager.lookup_root_publication(&domain.actor, &operation_id)).await
}

#[tauri::command]
pub(crate) async fn local_files_pending_publications(app: AppHandle, request: LocalFilePendingPublicationsRequest)
    -> Result<LocalFilePendingPublicationsPage, &'static str> {
    with_owner(app, false, move |domain, _| domain.manager.pending_publications(&domain.actor, &request)).await
}

#[tauri::command]
pub(crate) async fn local_files_directory_targets(app: AppHandle, request: LocalFileDirectoryTargetsRequest)
    -> Result<LocalFileDirectoryTargetsPage, &'static str> {
    with_owner(app, false, move |domain, _| domain.manager.published_directory_targets(&domain.actor, &request)).await
}

#[tauri::command]
pub(crate) async fn local_files_enter_published_directory(app: AppHandle, request: LocalFileEnterPublishedDirectoryRequest)
    -> Result<LocalFileEntryView, &'static str> {
    with_owner(app, false, move |domain, now| domain.manager.enter_published_directory(&domain.actor, &request.directory_anchor, now)).await
}

#[tauri::command]
pub(crate) async fn local_files_set_directory_sharing(app: AppHandle, request: LocalFileDirectorySharingRequest)
    -> Result<LocalFileDirectorySharingReceipt, &'static str> {
    with_owner(app, true, move |domain, now| domain.manager.set_directory_sharing(&domain.actor, &request, now)).await
}

#[tauri::command]
pub(crate) async fn local_files_lookup_directory_sharing(app: AppHandle, operation_id: String)
    -> Result<Option<LocalFileDirectorySharingReceipt>, &'static str> {
    with_owner(app, true, move |domain, _| domain.manager.lookup_directory_sharing(&domain.actor, &operation_id)).await
}

#[tauri::command]
pub(crate) async fn local_files_view_open(app: AppHandle, window_key: Option<String>) -> Result<LocalFileViewLease, &'static str> {
    with_owner(app, false, move |domain, now| domain.manager.open_file_window(&domain.actor, window_key.as_deref(), now)).await
}

#[tauri::command]
pub(crate) async fn local_files_view_home(app: AppHandle, view: LocalFileViewLease) -> Result<LocalFileViewLease, &'static str> {
    with_owner(app, false, move |domain, now| domain.manager.home_file_window(&domain.actor, &view, now)).await
}

#[tauri::command]
pub(crate) async fn local_files_window_close(app: AppHandle, window_key: String) -> Result<(), &'static str> {
    let scope = app.state::<DesktopIdentityState>().authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    tauri::async_runtime::spawn_blocking(move || {
        let Some(domain) = app.state::<DesktopLocalFilesState>().existing_for_scope(&app, &scope).map_err(error_code)? else {
            return Ok(());
        };
        domain.validate_current_scope().map_err(error_code)?;
        domain.manager.close_file_window(&domain.actor, &window_key, crate::ipc::unix_time_ms()?).map_err(error_code)?;
        domain.validate_current_scope().map_err(error_code)
    }).await.map_err(|_| "local_files.unavailable")?
}

#[tauri::command]
pub(crate) async fn workspace_local_files_window_close(app: AppHandle, workspace_id: String, window_key: String)
    -> Result<LocalFileWindowCloseAck, &'static str> {
    crate::interconnect_runtime::workspace_local_files_window_close(app, workspace_id, window_key).await
}

#[tauri::command]
pub(crate) async fn local_files_shortcuts(app: AppHandle) -> Result<Vec<LocalFileShortcutView>, &'static str> {
    with_owner(app, false, |domain, _| domain.manager.file_shortcuts(&domain.actor)).await
}

#[tauri::command]
pub(crate) async fn local_files_shortcut_save(app: AppHandle, view: LocalFileViewLease, request: LocalFileShortcutSaveRequest)
    -> Result<LocalFileShortcutView, &'static str> {
    with_owner(app, true, move |domain, now| domain.manager.save_file_shortcut(&domain.actor, &view, &request, now).map(|(view, _)| view)).await
}

#[tauri::command]
pub(crate) async fn local_files_shortcut_delete(app: AppHandle, request: LocalFileShortcutDeleteRequest) -> Result<(), &'static str> {
    with_owner(app, true, move |domain, _| domain.manager.delete_file_shortcut(&domain.actor, &request).map(|_| ())).await
}

#[tauri::command]
pub(crate) async fn local_files_shortcut_open(app: AppHandle, view: LocalFileViewLease, shortcut_id: String)
    -> Result<LocalFileViewDirectory, &'static str> {
    with_owner(app, false, move |domain, now| domain.manager.open_file_shortcut(&domain.actor, &view, &shortcut_id, now)).await
}

#[tauri::command]
pub(crate) async fn local_files_view_replace(app: AppHandle, view: LocalFileViewLease) -> Result<LocalFileViewLease, &'static str> {
    with_owner(app, false, move |domain, now| domain.manager.replace_browse_page(&domain.actor, &view, now)).await
}

#[tauri::command]
pub(crate) async fn local_files_view_close(app: AppHandle, view: LocalFileViewLease) -> Result<(), &'static str> {
    with_owner(app, false, move |domain, now| domain.manager.close_browse_view(&domain.actor, &view, now)).await
}

#[tauri::command]
pub(crate) async fn local_files_view_refresh(app: AppHandle, view: LocalFileViewLease) -> Result<LocalFileViewDirectory, &'static str> {
    diagnostics::with_browse_owner(app, diagnostics::Stage::Refresh, Some(view.clone()), None, false,
        move |domain, now, _| domain.manager.refresh_browse_directory(&domain.actor, &view, now), diagnostics::Summary::directory).await
}

#[tauri::command]
pub(crate) async fn local_files_view_fork(app: AppHandle, view: LocalFileViewLease) -> Result<LocalFileViewDirectory, &'static str> {
    with_owner(app, false, move |domain, now| domain.manager.fork_owner_browse_directory(&domain.actor, &view, now)).await
}

#[tauri::command]
pub(crate) async fn local_files_view_navigate(app: AppHandle, view: LocalFileViewLease, directory_ref: String)
    -> Result<LocalFileViewDirectory, &'static str> {
    diagnostics::with_browse_owner(app, diagnostics::Stage::Navigate, Some(view.clone()), None, false,
        move |domain, now, _| domain.manager.navigate_browse_directory(&domain.actor, &view, &directory_ref, now), diagnostics::Summary::directory).await
}

#[tauri::command]
pub(crate) async fn local_files_view_navigate_display(app: AppHandle, view: LocalFileViewLease, selector: String)
    -> Result<LocalFileViewDirectory, &'static str> {
    diagnostics::with_browse_owner(app, diagnostics::Stage::DisplayNavigate, Some(view.clone()), Some(1), false,
        move |domain, now, trace| domain.manager.navigate_display_directory_traced(&domain.actor, &view,
            &selector, now, |point| trace.checkpoint(point)), diagnostics::Summary::directory).await
}

#[tauri::command]
pub(crate) async fn local_files_view_parent(app: AppHandle, view: LocalFileViewLease) -> Result<LocalFileViewDirectory, &'static str> {
    diagnostics::with_browse_owner(app, diagnostics::Stage::Parent, Some(view.clone()), None, false,
        move |domain, now, _| domain.manager.parent_browse_directory(&domain.actor, &view, now), diagnostics::Summary::directory).await
}

#[tauri::command]
pub(crate) async fn local_files_enter_published_entry(app: AppHandle, selector: LocalFilePublishedEntrySelector,
    view: LocalFileViewLease) -> Result<LocalFileEntryView, &'static str> {
    with_owner(app, false, move |domain, now| domain.manager.enter_published_entry_in_browse_view(&domain.actor, &selector, &view, now)).await
}

pub(super) async fn with_owner<T: Send + 'static>(
    app: AppHandle,
    can_apply_effect: bool,
    operation: impl FnOnce(&CapturedLocalFileDomain, u64) -> Result<T, FileError> + Send + 'static,
) -> Result<T, &'static str> {
    let scope = app
        .state::<DesktopIdentityState>()
        .authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    tauri::async_runtime::spawn_blocking(move || {
        let domain = captured_owner_domain(&app, &scope).map_err(error_code)?;
        domain.validate_current_scope().map_err(error_code)?;
        let now = crate::ipc::unix_time_ms()?.max(1);
        let result = operation(&domain, now);
        // Do not release old-profile metadata after a switch. A known applied
        // effect remains in its original ledger; the caller must query that op.
        if result.is_ok() {
            domain.validate_current_scope().map_err(|error| {
                if can_apply_effect {
                    "local_files.effect_uncertain"
                } else {
                    error_code(error)
                }
            })?;
        }
        result.map_err(error_code)
    })
    .await
    .map_err(|_| "local_files.worker_unavailable")?
}

pub(crate) fn error_code(error: FileError) -> &'static str {
    match error {
        FileError::InvalidRequest => "local_files.invalid_request",
        FileError::Denied => "local_files.denied",
        FileError::NotFound => "local_files.not_found",
        FileError::StaleReference => "local_files.stale_reference",
        FileError::BrowseLocationChanged => "local_files.browse_location_changed",
        FileError::Conflict => "local_files.conflict",
        FileError::Unavailable => "local_files.unavailable",
        FileError::SourceUnsupported => "local_files.source_unsupported",
        FileError::SourceUnavailable => "local_files.source_unavailable",
        FileError::StorageUnavailable => "local_files.storage_unavailable",
        FileError::StorageIntegrity => "local_files.storage_integrity",
        FileError::IntakeUncertain => "local_files.intake_uncertain",
        FileError::EffectUncertain => "local_files.effect_uncertain",
        FileError::LimitExceeded => "local_files.limit_exceeded",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_file_intake_and_native_effect_uncertainty_are_not_retryable_business_failures() {
        assert_ne!(
            error_code(FileError::IntakeUncertain),
            error_code(FileError::EffectUncertain)
        );
        assert_ne!(
            error_code(FileError::IntakeUncertain),
            error_code(FileError::Conflict)
        );
        assert_ne!(
            error_code(FileError::StorageUnavailable),
            error_code(FileError::NotFound)
        );
    }

    #[test]
    fn source_profile_and_access_errors_are_not_worker_or_unknown_failures() {
        assert_eq!(error_code(FileError::SourceUnsupported), "local_files.source_unsupported");
        assert_eq!(error_code(FileError::SourceUnavailable), "local_files.source_unavailable");
        assert_eq!(error_code(FileError::Unavailable), "local_files.unavailable");
        assert_eq!(error_code(FileError::BrowseLocationChanged), "local_files.browse_location_changed");
        for error in [FileError::SourceUnsupported, FileError::SourceUnavailable, FileError::Unavailable] {
            assert_ne!(error_code(error), "local_files.worker_unavailable");
        }
    }
}
