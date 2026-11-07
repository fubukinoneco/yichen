use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::webview::{DownloadEvent, NewWindowResponse};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Url, WebviewUrl, WebviewWindowBuilder};

use crate::browser_financial_policy::{document_guard_script, require_nonfinancial_url};

use super::{BrowserNavigationGrant, ServiceSurfaceOpenError, surface_label};

const REQUEST_GUARD_TIMEOUT: Duration = Duration::from_secs(5);

pub(super) async fn build_service_window(
    app: &AppHandle,
    browser_instance_id: &str,
    profile: PathBuf,
    grant: Arc<Mutex<BrowserNavigationGrant>>,
    beichen_controlled: bool,
) -> Result<tauri::Webview<tauri::Wry>, ServiceSurfaceOpenError> {
    crate::webview2::check_profile(app, &profile)?;
    let label = surface_label(browser_instance_id);
    let closure_label = label.clone();
    let browser_instance_id = browser_instance_id.to_owned();
    let builder_app = app.clone();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    // Always leave a synchronous IPC/UI callback before constructing a child.
    // run_on_main_thread alone can execute immediately and reenter WebView2.
    let dispatch_app = app.clone();
    tauri::async_runtime::spawn(async move {
    dispatch_app.run_on_main_thread(move || {
        if beichen_controlled {
            let result = (|| {
                let parent = builder_app.get_window("main")
                    .ok_or_else(|| "native_main_owner_missing".to_owned())?;
                let webview = parent.add_child(
                    crate::browser::browser_webview_builder(
                        &builder_app, &browser_instance_id, profile, 100, Some(grant),
                    ),
                    LogicalPosition::new(0.0, 0.0),
                    LogicalSize::new(1280.0, 720.0),
                ).map_err(|error| error.to_string())?;
                webview.hide().map_err(|error| error.to_string())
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
        .data_directory(profile)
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
        .map_err(|error| error.to_string());
        let _ = sender.send(result);
    })
    }).await.map_err(|_| ServiceSurfaceOpenError::from("browser_service.surface_create_failed"))?
    .map_err(|_| ServiceSurfaceOpenError {
        error: "browser_service.surface_create_failed",
        cleanup_browser_instance_id: None,
        diagnostic: Some("main_thread_dispatch_failed".to_owned()),
    })?;
    receiver
        .await
        .map_err(|_| ServiceSurfaceOpenError {
            error: "browser_service.surface_create_failed",
            cleanup_browser_instance_id: None,
            diagnostic: Some("main_thread_dispatch_dropped".to_owned()),
        })?
        .map_err(|diagnostic| ServiceSurfaceOpenError {
            error: "browser_service.surface_create_failed",
            cleanup_browser_instance_id: None,
            diagnostic: Some(diagnostic),
        })?;
    let webview = app.get_webview(&label)
        .ok_or_else(|| ServiceSurfaceOpenError {
            error: "browser_service.surface_create_failed",
            cleanup_browser_instance_id: None,
            diagnostic: Some("native_window_missing_after_create".to_owned()),
        })?;
    if let Err(error) = crate::webview2::check_created_webview(&webview) {
        let _ = webview.close();
        return Err(error.into());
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
