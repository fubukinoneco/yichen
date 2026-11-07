use tauri::{Manager, State, WebviewWindow};

use crate::{SourceSelection, received_cache::{
    PixelAppearanceAssetRequest, PixelImageOpen, PixelManifestPart, PixelViewOpen,
}};

use super::{ShellState, check_window, commands::blocking, native_file_worker_config};

#[tauri::command]
pub(super) async fn client_pixel_appearance_open_view(
    window: WebviewWindow,
    state: State<'_, ShellState>,
    selection: SourceSelection,
) -> Result<PixelViewOpen, String> {
    check_window(&window)?;
    let config = native_file_worker_config(&state).map_err(str::to_owned)?;
    blocking(state.client.clone(), move |client| {
        client.pixel_appearance_open_view(&selection, config).map_err(|error| error.code().into())
    }).await
}

#[tauri::command]
pub(super) async fn client_pixel_appearance_describe(
    window: WebviewWindow,
    state: State<'_, ShellState>,
    selection: SourceSelection,
    view_id: String,
    member_id: String,
) -> Result<serde_json::Value, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| {
        client.core.pixel_cache.sources.view(&selection, &view_id)
            .and_then(|view| view.describe(&member_id)).map_err(|error| error.code().into())
    }).await
}

#[tauri::command]
pub(super) async fn client_pixel_appearance_manifest_part(
    window: WebviewWindow,
    state: State<'_, ShellState>,
    selection: SourceSelection,
    view_id: String,
    member_id: String,
    version: String,
    offset: usize,
) -> Result<PixelManifestPart, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| {
        client.core.pixel_cache.sources.view(&selection, &view_id)
            .and_then(|view| view.manifest_part(&member_id, &version, offset)).map_err(|error| error.code().into())
    }).await
}

#[tauri::command]
pub(super) async fn client_pixel_appearance_open(
    window: WebviewWindow,
    state: State<'_, ShellState>,
    selection: SourceSelection,
    view_id: String,
    request: PixelAppearanceAssetRequest,
) -> Result<PixelImageOpen, String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| {
        client.core.pixel_cache.sources.view(&selection, &view_id)
            .and_then(|view| view.open(&request)).map_err(|error| error.code().into())
    }).await
}

#[tauri::command]
pub(super) async fn client_pixel_appearance_release(
    window: WebviewWindow,
    state: State<'_, ShellState>,
    selection: SourceSelection,
    view_id: String,
    lease_id: String,
) -> Result<(), String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| {
        client.core.pixel_cache.sources.view(&selection, &view_id)
            .and_then(|view| view.release(&lease_id)).map_err(|error| error.code().into())
    }).await
}

#[tauri::command]
pub(super) async fn client_pixel_appearance_close(
    window: WebviewWindow,
    state: State<'_, ShellState>,
    selection: SourceSelection,
    view_id: String,
) -> Result<(), String> {
    check_window(&window)?;
    blocking(state.client.clone(), move |client| {
        client.core.pixel_cache.sources.close(&selection, &view_id).map_err(|error| error.code().into())
    }).await
}

pub(super) fn protocol(
    context: tauri::UriSchemeContext<'_, tauri::Wry>,
    request: tauri::http::Request<Vec<u8>>,
    responder: tauri::UriSchemeResponder,
) {
    let Some(state) = context.app_handle().try_state::<ShellState>() else {
        responder.respond(unavailable());
        return;
    };
    if context.webview_label() != "main" || state.exit_requested.load(std::sync::atomic::Ordering::Acquire) {
        responder.respond(unavailable());
        return;
    }
    // Try-only display admission occurs before scheduling any byte response.
    match state.client.core.pixel_cache.sources.admit_protocol(&request) {
        Ok(read) => {
            std::mem::drop(tauri::async_runtime::spawn_blocking(move || {
                responder.respond(read.response());
                drop(read);
            }));
        }
        Err(response) => responder.respond(response),
    }
}

fn unavailable() -> tauri::http::Response<Vec<u8>> {
    tauri::http::Response::builder().status(404).header("Content-Length", "0")
        .header("Cache-Control", "no-store").header("X-Content-Type-Options", "nosniff")
        .body(Vec::new()).expect("fixed unavailable image response")
}
