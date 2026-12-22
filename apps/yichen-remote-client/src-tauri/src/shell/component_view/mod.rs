pub(super) mod commands;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
mod preparation;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(windows)]
use windows as platform;

use serde::Deserialize;
use std::sync::OnceLock;
use tauri::Manager;

use crate::component_projection::{BundledCatalog, BundledRenderer, MAX_CATALOG_BYTES, PortLease};

static UI_THREAD: OnceLock<std::thread::ThreadId> = OnceLock::new();

pub(super) fn initialize_on_ui() -> Result<(), String> {
    let current = std::thread::current().id();
    if UI_THREAD.get().is_some_and(|thread| *thread != current) {
        return Err("component.ui_thread_invalid".into());
    }
    let _ = UI_THREAD.set(current);
    Ok(())
}

fn check_ui_thread() -> Result<(), String> {
    if UI_THREAD.get() != Some(&std::thread::current().id()) {
        return Err("component.ui_thread_invalid".into());
    }
    Ok(())
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ViewLayout {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub visible: bool,
}

impl ViewLayout {
    fn validate(&self) -> Result<(), String> {
        if ![self.x, self.y, self.width, self.height]
            .into_iter()
            .all(f64::is_finite)
            || self.x < 0.0
            || self.y < 0.0
            || self.x > 16384.0
            || self.y > 16384.0
            || self.width < 1.0
            || self.height < 1.0
            || self.width > 16384.0
            || self.height > 16384.0
        {
            return Err("component.view_layout_invalid".into());
        }
        Ok(())
    }
}

fn catalog(app: &tauri::AppHandle) -> Result<BundledCatalog, String> {
    let asset = app
        .asset_resolver()
        .get("component-author/catalog.json".into())
        .ok_or("component.renderer_unsupported")?;
    if asset.bytes().len() > MAX_CATALOG_BYTES {
        return Err("component.local_catalog_invalid".into());
    }
    BundledCatalog::parse(asset.bytes()).map_err(str::to_owned)
}

#[cfg(any(windows, target_os = "macos"))]
struct RendererAssets {
    script: Vec<u8>,
    style: Vec<u8>,
    renderer: BundledRenderer,
}

#[cfg(any(windows, target_os = "macos"))]
fn assets(
    app: &tauri::AppHandle,
    catalog: &BundledCatalog,
    port: &PortLease,
) -> Result<RendererAssets, String> {
    let renderer = catalog.resolve(&port.binding).map_err(str::to_owned)?;
    let script = app
        .asset_resolver()
        .get(renderer.script_path.clone())
        .ok_or("component.renderer_unsupported")?;
    let style = app
        .asset_resolver()
        .get(renderer.style_path.clone())
        .ok_or("component.renderer_unsupported")?;
    if script.bytes().is_empty()
        || script.bytes().len() > 8 * 1024 * 1024
        || style.bytes().len() > 1024 * 1024
    {
        return Err("component.local_catalog_invalid".into());
    }
    Ok(RendererAssets {
        script: script.bytes().to_vec(),
        style: style.bytes().to_vec(),
        renderer,
    })
}

// Must be called on the UI thread before the parent Window can be destroyed.
// Display revocation precedes removal. The original instance Close never cancels accepted work.
pub(super) fn retire_all_on_ui(app: &tauri::AppHandle, terminal: bool) -> Result<Vec<String>, String> {
    check_ui_thread()?;
    let state = app.state::<super::ShellState>();
    let owner = &state.components;
    let ids = owner.retire_all(terminal).map_err(str::to_owned)?;
    #[cfg(windows)]
    windows::drop_all();
    #[cfg(target_os = "macos")]
    macos::drop_all()?;
    owner.complete_drop(&ids).map_err(str::to_owned)?;
    Ok(ids)
}

pub(super) fn close_after_drop(app: &tauri::AppHandle, ids: Vec<String>) {
    if ids.is_empty() { return; }
    let state = app.state::<super::ShellState>();
    let owner = state.components.clone();
    let client = state.client.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if owner.close_retired(&ids).is_err() {
            client.core.diagnostics.record(crate::FeedbackStage::Component,
                Err("remote.mutation_effect_uncertain"), 0);
        }
    });
}

pub(super) fn drop_retired_on_ui(app: &tauri::AppHandle, ids: Vec<String>) -> Result<(), String> {
    check_ui_thread()?;
    #[cfg(windows)]
    for id in &ids {
        windows::drop_one(id);
    }
    #[cfg(target_os = "macos")]
    for id in &ids {
        macos::drop_one(id)?;
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = &ids;
    app.state::<super::ShellState>()
        .components
        .complete_drop(&ids)
        .map_err(str::to_owned)
}

#[cfg(any(windows, target_os = "macos"))]
fn execute_admitted(
    app: &tauri::AppHandle,
    admitted: &mut crate::component_projection::AdmittedRequest,
) -> Result<serde_json::Value, yichen_interconnect::client::ClientError> {
    if admitted.is_media_request() {
        super::native_file_worker_config(&app.state::<super::ShellState>())
            .map_err(yichen_interconnect::client::ClientError::from)
            .and_then(|config| admitted.execute_media(config))
    } else if admitted.is_userdata_bulk_request() {
        super::native_file_worker_config(&app.state::<super::ShellState>())
            .map_err(yichen_interconnect::client::ClientError::from)
            .and_then(|config| admitted.execute_userdata_bulk(config))
    } else if admitted.is_file_request() {
        super::native_file_worker_config(&app.state::<super::ShellState>())
            .map_err(yichen_interconnect::client::ClientError::from)
            .and_then(|config| admitted.execute_file(config, &mut NativeDialogs(app)))
    } else {
        admitted.execute()
    }
}

#[cfg(any(windows, target_os = "macos"))]
struct NativeDialogs<'a>(&'a tauri::AppHandle);

#[cfg(windows)]
impl NativeDialogs<'_> {
    fn save_modal(&self) -> Option<yichen_webview_native::save_dialog::SaveDialog> {
        let window = self.0.get_webview_window("main")?;
        let native = window.hwnd().ok()?;
        yichen_webview_native::save_dialog::SaveDialog::for_window(native.0 as isize)
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl crate::component_file_assets::NativeFileDialogs for NativeDialogs<'_> {
    fn select(
        &mut self,
        request: &yichen_contracts::SystemFilePickerRequest,
    ) -> Result<Option<Vec<std::path::PathBuf>>, &'static str> {
        use tauri_plugin_dialog::DialogExt;
        use yichen_contracts::SystemFilePickerMode;
        let parent = self.0.get_webview_window("main").ok_or("file_picker.dialog_unavailable")?;
        let mut dialog = self.0.dialog().file().set_parent(&parent);
        if let Some(title) = &request.title { dialog = dialog.set_title(title); }
        for filter in &request.filters {
            let extensions = filter.extensions.iter().map(String::as_str).collect::<Vec<_>>();
            dialog = dialog.add_filter(&filter.name, &extensions);
        }
        let chosen = match (request.mode, request.multiple) {
            (SystemFilePickerMode::Files, true) => dialog.blocking_pick_files(),
            (SystemFilePickerMode::Files, false) => dialog.blocking_pick_file().map(|path| vec![path]),
            (SystemFilePickerMode::Directories, true) => dialog.blocking_pick_folders(),
            (SystemFilePickerMode::Directories, false) => dialog.blocking_pick_folder().map(|path| vec![path]),
        };
        chosen.map(|paths| paths.into_iter().map(|path| path.into_path()
            .map_err(|_| "file_picker.reference_invalid")).collect()).transpose()
    }

    fn save(
        &mut self,
        request: &crate::component_file_assets::LocalSaveRequest,
    ) -> Result<Option<std::path::PathBuf>, &'static str> {
        use tauri_plugin_dialog::DialogExt;
        let parent = self.0.get_webview_window("main").ok_or("file_picker.dialog_unavailable")?;
        self.0.dialog().file().set_parent(&parent).set_title("Save As")
            .set_file_name(&request.suggested_name)
            .add_filter(request.format.to_ascii_uppercase(), &[request.format.as_str()])
            .blocking_save_file().map(|path| path.into_path()
                .map_err(|_| "file_picker.reference_invalid")).transpose()
    }

    #[cfg(windows)]
    fn local_recovery_base(&self) -> Result<std::path::PathBuf, &'static str> {
        self.0.path().app_local_data_dir().map_err(|_| "file_picker.native_unavailable")
    }

    #[cfg(windows)]
    fn confirm_overwrite(&mut self, path: &std::path::Path) -> bool {
        self.save_modal().is_some_and(|dialog| dialog.confirm_overwrite(path))
    }

    #[cfg(windows)]
    fn show_overwrite_readback(&mut self, prior: &yichen_files::local_save::LocalSaveReadback) {
        use yichen_files::local_save::LocalSaveReadbackState as S;
        use yichen_webview_native::save_dialog::OverwriteReadback as R;
        if let Some(dialog) = self.save_modal() {
            let state = match prior.state() {
                S::OriginalBytesPresent => R::Original,
                S::SavedBytesPresent => R::Requested,
                S::VerifiedOriginalCopy => R::BackupVerified,
                S::Uncertain => R::Unknown,
            };
            dialog.show_readback(state, prior.verified_backup());
        }
    }
}

fn public_error(error: yichen_interconnect::client::ClientError) -> String {
    match error.code() {
        "component.renderer_unsupported"
        | "component.local_catalog_invalid"
        | "component.port_request_invalid"
        | "component.port_unavailable"
        | "component.port_request_pending"
        | "component.port_message_too_large"
        | "component.view_capacity_reached"
        | "component.view_cleanup_pending"
        | "component.view_already_open"
        | "remote.component_unavailable"
        | "component.catalog_stale"
        | "component.instance_status_revision_conflict"
        | "component.content_revision_conflict"
        | "remote.component_instance_capacity_reached"
        | "remote.component_operation_pending"
        | "remote.operation_pending"
        | "remote.idempotency_expired"
        | "component.user_data_busy"
        | "annotation_store.busy"
        | "llm_workbench.busy"
        | "llm_workbench.not_ready"
        | "file_picker.effect_uncertain"
        | "file_picker.native_unavailable"
        | "file_picker.dialog_unavailable" => error.code().to_owned(),
        _ => super::commands::public_error(error),
    }
}
