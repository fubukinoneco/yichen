mod commands;
mod component_view;
mod file_picker;
mod file_transfer;
mod pixel_appearance;
mod webview_runtime;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread::JoinHandle;

use tauri::{Emitter, Manager};

use crate::{ClientMaintenance, RemoteClient};

struct ShellState {
    client: RemoteClient,
    components: crate::component_projection::ComponentProjectionOwner,
    #[cfg(windows)]
    program_root: std::path::PathBuf,
    maintenance: Mutex<Option<ClientMaintenance>>,
    exit_job: Mutex<Option<JoinHandle<()>>>,
    exit_requested: AtomicBool,
    exit_done: AtomicBool,
}

#[cfg(windows)]
fn native_file_worker_config(state: &ShellState) -> Result<crate::native_files::NativeFileConfig, &'static str> {
    yichen_file_worker::FileWorkerConfig::production_from_program_root(&state.program_root)
        .map_err(|_| "transfer.source_unavailable")
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn native_file_worker_config(_: &ShellState) -> Result<crate::native_files::NativeFileConfig, &'static str> {
    Ok(crate::native_files::NativeFileConfig)
}

fn local_url(url: &tauri::Url) -> bool {
    if !url.username().is_empty() || url.password().is_some() { return false; }
    (url.scheme() == "tauri" && url.host_str() == Some("localhost") && url.port().is_none())
        || (matches!(url.scheme(), "http" | "https") && url.host_str() == Some("tauri.localhost") && url.port().is_none())
        || (cfg!(debug_assertions) && url.scheme() == "http" && url.host_str() == Some("127.0.0.1") && url.port() == Some(1431))
}

fn check_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() != "main" || !window.url().is_ok_and(|url| local_url(&url)) {
        return Err("client.untrusted_window".into());
    }
    if window.app_handle().state::<ShellState>().exit_requested.load(Ordering::Acquire) {
        return Err("client.shutdown_pending".into());
    }
    Ok(())
}

#[tauri::command]
fn client_file_transfer_available(window: tauri::WebviewWindow) -> Result<bool, String> {
    check_window(&window)?;
    Ok(cfg!(any(windows, target_os = "macos", target_os = "linux")))
}

fn request_exit(app: &tauri::AppHandle) {
    let state = app.state::<ShellState>();
    state.exit_requested.store(true, Ordering::Release);
    let ids = match component_view::retire_all_on_ui(app, true) {
        Ok(ids) => ids,
        Err(_) => { let _ = app.emit("client-shutdown-pending", ()); return; }
    };
    if state.client.core.pixel_cache.sources.retire().is_err() {
        let _ = app.emit("client-shutdown-pending", ());
        return;
    }
    let Ok(mut owned) = state.exit_job.lock() else { return; };
    if owned.as_ref().is_some_and(|job| !job.is_finished()) { return; }
    if let Some(previous) = owned.take() { let _ = previous.join(); }
    let handle = app.clone();
    *owned = std::thread::Builder::new().name("remote-client-exit".into()).spawn(move || {
        let state = handle.state::<ShellState>();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        if let Err(error) = state.components.close_retired_until(&ids, Some(deadline)) {
            state.client.core.diagnostics.record(crate::FeedbackStage::Component, Err(error.code()), 0);
        }
        if state.client.retire().is_err() {
            let _ = handle.emit("client-shutdown-pending", ());
            return;
        }
        if let Ok(mut maintenance) = state.maintenance.lock() && let Some(worker) = maintenance.take() { worker.stop(); }
        match state.client.shutdown() {
            Ok(()) => { state.exit_done.store(true, Ordering::Release); handle.exit(0); }
            Err(_) => { let _ = handle.emit("client-shutdown-pending", ()); }
        }
    }).ok();
}

pub fn run() {
    let mut context = tauri::generate_context!();
    webview_runtime::configure(&mut context).expect("remote client selected WebView2 runtime");
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .register_asynchronous_uri_scheme_protocol("yichen-media", pixel_appearance::protocol)
        .invoke_handler(tauri::generate_handler![
            commands::client_snapshot, commands::client_identity_import, commands::client_identity_unlock,
            commands::client_identity_lock, commands::client_source_add, commands::client_source_connect,
            commands::client_source_login, commands::client_source_disconnect, commands::client_source_forget,
            commands::client_account_logout, commands::client_forum_read, commands::client_feedback_save,
            commands::client_conversation_read, commands::client_conversation_mutate, commands::client_forum_mutate,
            commands::client_pixel_room_read, commands::client_pixel_room_mutate, commands::client_source_page_refresh,
            pixel_appearance::client_pixel_appearance_open_view,
            pixel_appearance::client_pixel_appearance_describe,
            pixel_appearance::client_pixel_appearance_manifest_part,
            pixel_appearance::client_pixel_appearance_open,
            pixel_appearance::client_pixel_appearance_release,
            pixel_appearance::client_pixel_appearance_close,
            commands::client_server_authorization_manage,
            commands::client_local_files_read, commands::client_transfer_queue, commands::client_transfer_query,
            commands::client_transfer_cancel_download,
            client_file_transfer_available,
            file_transfer::client_transfer_upload, file_transfer::client_transfer_download,
            file_picker::client_file_pick, file_picker::client_file_discard_unused_choices,
            component_view::commands::client_component_open,
            component_view::commands::client_component_layout,
            component_view::commands::client_component_detach,
        ])
        .setup(|app| {
            webview_runtime::check_profile(app.handle())?;
            component_view::initialize_on_ui().map_err(std::io::Error::other)?;
            let client = RemoteClient::open(&app.path().app_data_dir()?).map_err(std::io::Error::other)?;
            #[cfg(windows)]
            let program_root = std::env::current_exe()?.parent().ok_or_else(||
                std::io::Error::new(std::io::ErrorKind::NotFound, "native program root unavailable"))?.to_path_buf();
            #[cfg(windows)]
            let receiver_config = crate::ReceiverMaintenanceConfig::from_trusted_program_root(&program_root)
                .map_err(std::io::Error::other)?;
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            let receiver_config = crate::ReceiverMaintenanceConfig::native();
            let maintenance = client.start_maintenance(receiver_config).map_err(std::io::Error::other)?;
            app.manage(ShellState {
                components: crate::component_projection::ComponentProjectionOwner::new(client.clone()),
                client,
                #[cfg(windows)]
                program_root,
                maintenance: Mutex::new(Some(maintenance)),
                exit_job: Mutex::new(None), exit_requested: AtomicBool::new(false),
                exit_done: AtomicBool::new(false) });
            let navigation_app = app.handle().clone();
            let main_window = tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::App("index.html".into()))
                .title("易辰远程客户端").inner_size(1080.0, 740.0).min_inner_size(620.0, 480.0)
                .on_navigation(move |url| {
                    if !local_url(url) { return false; }
                    let Ok(ids) = component_view::retire_all_on_ui(&navigation_app, false) else { return false; };
                    component_view::close_after_drop(&navigation_app, ids);
                    navigation_app.state::<ShellState>().client.core.pixel_cache.sources.retire().is_ok()
                }).build()?;
            webview_runtime::check_window(&main_window)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && !window.app_handle().state::<ShellState>().exit_done.load(Ordering::Acquire) {
                api.prevent_close();
                request_exit(window.app_handle());
            }
        })
        .build(context).expect("remote client shell");
    app.run(|app, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event
            && !app.state::<ShellState>().exit_done.load(Ordering::Acquire) {
            api.prevent_exit();
            request_exit(app);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::local_url;

    #[test]
    fn fixed_bundled_origin_does_not_trust_a_different_local_port_or_remote_page() {
        for value in ["tauri://localhost/index.html", "http://tauri.localhost/index.html", "https://tauri.localhost/index.html"] {
            assert!(local_url(&tauri::Url::parse(value).unwrap()));
        }
        for value in ["https://example.com/", "http://tauri.localhost:1431/", "tauri://localhost:1431/",
            "http://user:password@tauri.localhost/", "http://127.0.0.1:1420/", "http://localhost:1431/"] {
            assert!(!local_url(&tauri::Url::parse(value).unwrap()));
        }
        assert_eq!(local_url(&tauri::Url::parse("http://127.0.0.1:1431/").unwrap()), cfg!(debug_assertions));
    }
}
