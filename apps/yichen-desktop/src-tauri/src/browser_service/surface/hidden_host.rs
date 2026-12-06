use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::webview::{DownloadEvent, NewWindowResponse};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Url, WebviewUrl, WebviewWindowBuilder};

use crate::browser_financial_policy::{document_guard_script, require_nonfinancial_url};
use crate::browser::open_diagnostics::{BrowserOpenCause, BrowserOpenDiagnostics, BrowserOpenStage};
use crate::browser::profile_attestation;
use crate::browser::storage::BrowserDirectory;

use super::{BrowserNavigationGrant, ServiceSurfaceOpenError, surface_label};

const REQUEST_GUARD_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) async fn build_service_window(
    app: &AppHandle,
    browser_instance_id: &str,
    profile: &BrowserDirectory,
    grant: Arc<Mutex<BrowserNavigationGrant>>,
    embedded_child: bool,
    diagnostic: BrowserOpenDiagnostics<'_>,
    native_creation: Arc<()>,
) -> Result<tauri::Webview<tauri::Wry>, ServiceSurfaceOpenError> {
    profile_attestation::check_profile_preflight(app, profile)
        .map_err(|error| diagnostic.fail(BrowserOpenStage::ProfilePreflight, error))?;
    let loader_path = profile.webview_loader_path()
        .map_err(|error| diagnostic.fail(BrowserOpenStage::ProfilePreflight, error))?;
    let label = surface_label(browser_instance_id);
    let closure_label = label.clone();
    let browser_instance_id = browser_instance_id.to_owned();
    let builder_app = app.clone();
    let native_profile = profile.clone();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    // Always leave a synchronous IPC/UI callback before constructing a child.
    // run_on_main_thread alone can execute immediately and reenter WebView2.
    let dispatch_app = app.clone();
    tauri::async_runtime::spawn(async move {
    dispatch_app.run_on_main_thread(move || {
        // Retain the originating surface's construction marker even if the
        // waiting request was dropped after this callback was queued.
        let _native_creation = native_creation;
        let _profile_guard = native_profile;
        if embedded_child {
            let result = (|| -> Result<(), BrowserOpenCause> {
                let parent = builder_app.get_window("main")
                    .ok_or("browser_service.native_main_owner_missing")?;
                let webview = parent.add_child(
                    crate::browser::browser_webview_builder(
                        &builder_app, &browser_instance_id, loader_path, 100, Some(grant),
                    ),
                    LogicalPosition::new(0.0, 0.0),
                    LogicalSize::new(1280.0, 720.0),
                ).map_err(|error| BrowserOpenCause::tauri("browser_service.surface_create_failed", &error))?;
                webview.hide().map_err(|error| BrowserOpenCause::tauri("browser_service.surface_hide_failed", &error))
            })();
            let _ = sender.send(result);
            return;
        }
        let navigation_grant = Arc::clone(&grant);
        let result = WebviewWindowBuilder::new(
            &builder_app,
            closure_label,
            WebviewUrl::External(Url::parse("about:blank").expect("valid static URL")),
        )
        .title("YiChen BrowserService")
        .inner_size(1280.0, 720.0)
        .visible(false)
        .focused(false)
        .skip_taskbar(true)
        .decorations(false)
        .data_directory(loader_path)
        .disable_drag_drop_handler()
        .zoom_hotkeys_enabled(false)
        .initialization_script(document_guard_script())
        .on_navigation(move |url| {
            url.as_str() == "about:blank"
                || navigation_grant
                    .lock()
                    .is_ok_and(|grant| grant.permits(url))
        })
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_download(|_, event| matches!(event, DownloadEvent::Finished { .. }))
        .build()
        .map(|_| ())
        .map_err(|error| BrowserOpenCause::tauri("browser_service.surface_create_failed", &error));
        let _ = sender.send(result);
    })
    }).await.map_err(|_| {
        diagnostic.fail(BrowserOpenStage::NativeDispatch, "browser_service.surface_dispatch_worker_failed");
        ServiceSurfaceOpenError::from("browser_service.surface_create_failed")
    })?
    .map_err(|error| {
        diagnostic.fail(
            BrowserOpenStage::NativeDispatch,
            BrowserOpenCause::tauri("browser_service.surface_dispatch_failed", &error),
        );
        ServiceSurfaceOpenError::from("browser_service.surface_create_failed")
    })?;
    receiver
        .await
        .map_err(|_| {
            diagnostic.fail(BrowserOpenStage::NativeDispatch, "browser_service.surface_dispatch_dropped");
            ServiceSurfaceOpenError::from("browser_service.surface_create_failed")
        })?
        .map_err(|cause| {
            diagnostic.fail(BrowserOpenStage::NativeCreate, cause);
            ServiceSurfaceOpenError::from("browser_service.surface_create_failed")
        })?;
    let webview = app.get_webview(&label)
        .ok_or_else(|| {
            diagnostic.fail(BrowserOpenStage::NativeCreate, "browser_service.native_webview_missing_after_create");
            ServiceSurfaceOpenError::from("browser_service.surface_create_failed")
        })?;
    if let Err(error) = profile_attestation::check_created_browser(&webview, profile) {
        // The surface registry owns teardown; closing the webview alone here
        // would orphan the service's top-level native window.
        return Err(diagnostic.fail(BrowserOpenStage::ControllerAttestation, error).into());
    }
    Ok(webview)
}

pub(super) async fn install_request_guard(
    webview: &tauri::Webview<tauri::Wry>,
    grant: Arc<Mutex<BrowserNavigationGrant>>,
) -> Result<(), ServiceSurfaceOpenError> {
    #[cfg(not(windows))]
    {
        let _ = (webview, grant);
        Err("browser_service.request_guard_unsupported".into())
    }
    #[cfg(windows)]
    {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let sender = Arc::new(Mutex::new(Some(sender)));
        let callback_sender = Arc::clone(&sender);
        webview
            .with_webview(move |platform| {
                let installed = yichen_webview_native::install_web_resource_request_guard(
                    &platform.controller(),
                    &platform.environment(),
                    move |uri| {
                        uri.parse::<Url>()
                            .is_ok_and(|url| grant.lock().is_ok_and(|grant| grant.permits(&url)))
                    },
                    |uri| require_nonfinancial_url(uri).is_ok(),
                )
                .is_ok();
                if let Ok(mut sender) = callback_sender.lock()
                    && let Some(sender) = sender.take()
                {
                    let _ = sender.send(installed);
                }
            })
            .map_err(|_| "browser_service.request_guard_failed")?;
        tokio::time::timeout(REQUEST_GUARD_TIMEOUT, receiver)
            .await
            .map_err(|_| "browser_service.request_guard_timeout")?
            .map_err(|_| "browser_service.request_guard_failed")?
            .then_some(())
            .ok_or_else(|| "browser_service.request_guard_failed".into())
    }
}
