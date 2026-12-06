use tauri::{State, WebviewWindow};
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
use tauri::Manager;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
use tauri_plugin_dialog::DialogExt;

use crate::{SourceSelection, native_files::{FileChoice, FilePickPurpose}};
use super::{ShellState, check_window};

#[tauri::command]
pub(super) async fn client_file_pick(window: WebviewWindow, state: State<'_, ShellState>,
    selection: SourceSelection, purpose: FilePickPurpose) -> Result<Option<FileChoice>, String> {
    check_window(&window)?;
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (state, selection, purpose);
        Err("client.native_files_unsupported".into())
    }
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
        // Admission precedes spawn_blocking. Repeated IPC cannot accumulate
        // sleeping picker threads while a user keeps one real dialog open.
        let operation = state.client.begin_file_pick(&selection).map_err(str::to_owned)?;
        let client = state.client.clone();
        let app = window.app_handle().clone();
        tauri::async_runtime::spawn_blocking(move || {
            let config = super::native_file_worker_config(&app.state::<ShellState>()).map_err(str::to_owned)?;
            client.pick_native_file(operation, purpose, config, || {
                check_window(&window).map_err(|_| "client.untrusted_window")?;
                // No incoming path, default path or remote filename can select
                // a local object. The system dialog's return is native-only.
                let picked = match purpose {
                    FilePickPurpose::UploadSource => app.dialog().file().blocking_pick_file(),
                    FilePickPurpose::DownloadDestination => app.dialog().file().blocking_save_file(),
                };
                check_window(&window).map_err(|_| "client.untrusted_window")?;
                picked.map(|value| value.into_path().map_err(|_| "client.selection_invalid")).transpose()
            }).map_err(super::commands::public_error)
        }).await.map_err(|_| "client.request_unavailable".to_owned())?
    }
}

#[tauri::command]
pub(super) fn client_file_discard_unused_choices(window: WebviewWindow, state: State<'_, ShellState>,
    selection: SourceSelection) -> Result<(), String> {
    check_window(&window)?;
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (state, selection);
        Err("client.native_files_unsupported".into())
    }
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    state.client.discard_unused_file_choices(&selection).map_err(str::to_owned)
}
