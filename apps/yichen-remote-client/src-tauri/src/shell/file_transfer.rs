use tauri::{State, WebviewWindow};
use yichen_contracts::{WorkspaceTransferDownloadRequest, WorkspaceTransferTaskView,
    WorkspaceTransferUploadRequest};

use crate::SourceSelection;
use super::{ShellState, check_window};

#[tauri::command]
pub(super) async fn client_transfer_upload(window: WebviewWindow, state: State<'_, ShellState>,
    selection: SourceSelection, request: WorkspaceTransferUploadRequest)
    -> Result<WorkspaceTransferTaskView, String> {
    check_window(&window)?;
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (state, selection, request);
        Err("client.native_files_unsupported".into())
    }
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
    let config = super::native_file_worker_config(&state).map_err(str::to_owned)?;
    let operation = state.client.begin_workspace_upload(&selection, &request).map_err(super::commands::public_error)?;
    let client = state.client.clone();
    // Page disposal is not a task cancellation. This admitted original driver
    // keeps its captured source and holds work only through actual IO/drain.
    tauri::async_runtime::spawn_blocking(move || client.upload_workspace_file(operation, request, config)
        .map_err(super::commands::public_error)).await.map_err(|_| "transfer.effect_uncertain".to_owned())?
    }
}

#[tauri::command]
pub(super) async fn client_transfer_download(window: WebviewWindow, state: State<'_, ShellState>,
    selection: SourceSelection, request: WorkspaceTransferDownloadRequest)
    -> Result<WorkspaceTransferTaskView, String> {
    check_window(&window)?;
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (state, selection, request);
        Err("client.native_files_unsupported".into())
    }
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
    let config = super::native_file_worker_config(&state).map_err(str::to_owned)?;
    let operation = state.client.begin_workspace_download(&selection, &request).map_err(super::commands::public_error)?;
    let client = state.client.clone();
    tauri::async_runtime::spawn_blocking(move || client.download_workspace_file(operation, request, config)
        .map_err(super::commands::public_error)).await.map_err(|_| "transfer.effect_uncertain".to_owned())?
    }
}
