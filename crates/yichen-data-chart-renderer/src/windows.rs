use serde_json::{Value, json};
use std::{
    borrow::Cow,
    fs,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tao::{
    event::Event,
    event_loop::{ControlFlow, EventLoop},
    platform::{run_return::EventLoopExtRunReturn, windows::WindowBuilderExtWindows},
    window::WindowBuilder,
};
use wry::{
    WebContext, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows,
    dpi::{PhysicalPosition, PhysicalSize},
};
use yichen_data_chart_renderer::{
    Handshake, MAX_DOCUMENT, Message, Request, Result, document_policy, inspect_png, raster_budget,
};
use yichen_webview_native::{
    NativeWebviewError, OFFLINE_CAPTURE_SCALE, capture_preview_png_create_new,
    configure_offline_capture_rasterization, install_component_realm_guard,
    observe_browser_environment_exit,
    runtime::{self, BundledRuntime},
};

const PAGE: &str = "http://yichen-chart.localhost/document";
const PROTOCOL_PAGE: &str = "yichen-chart://localhost/document";

pub fn render(request: Request, worker_deadline: Instant) -> Result<Value> {
    let (mode, version) = runtime::selection_policy()?;
    let bundle = if matches!(mode.as_str(), "fixed_version" | "bundled_preview") {
        let bundle = BundledRuntime::from_program_root(&request.program_root)?;
        if bundle.version() != version {
            return Err("runtime/version");
        }
        bundle.check_host()?;
        Some(bundle)
    } else {
        None
    };
    validate_environment(&request, bundle.as_ref())?;
    runtime::prepare_creation()?;
    if mode == "system_registered" {
        runtime::available_selected_system_version()?;
    }
    let document = read_document(&request)?;
    let policy = document_policy(&document)?;
    let _workspace_lease =
        yichen_file_native::NativeDirectory::open_trusted(&request.workspace_root)
            .map_err(|_| "request/workspace")?;
    let profile = request.workspace_root.join("webview-profile");
    fs::create_dir(&profile).map_err(|_| "runtime/profile")?;
    runtime::check_profile_for_version(&profile, &version)?;
    let mut event_loop = EventLoop::new();
    let scale = f64::from(OFFLINE_CAPTURE_SCALE);
    let (initial_width, initial_height) = raster_size(1280, 900)?;
    let window = WindowBuilder::new()
        .with_title("Yichen chart renderer")
        .with_visible(false)
        .with_skip_taskbar(true)
        .with_decorations(false)
        .with_inner_size(tao::dpi::PhysicalSize::new(initial_width, initial_height))
        .build(&event_loop)
        .map_err(|_| "runtime/window")?;
    let mut context = WebContext::new(Some(profile));
    let denied = Arc::new(AtomicBool::new(false));
    let messages = Arc::new(Mutex::new(Vec::<String>::new()));
    let ipc_queue = Arc::clone(&messages);
    let ipc_denied = Arc::clone(&denied);
    let nav_denied = Arc::clone(&denied);
    let protocol_denied = Arc::clone(&denied);
    let popup_denied = Arc::clone(&denied);
    let download_denied = Arc::clone(&denied);
    let navigation_used = AtomicBool::new(false);
    let document_used = AtomicBool::new(false);
    let view = WebViewBuilder::new_with_web_context(&mut context)
        .with_visible(true).with_focused(false).with_devtools(false).with_clipboard(false)
        .with_browser_accelerator_keys(false).with_browser_extensions_enabled(false)
        .with_additional_browser_args("--disable-background-networking --disable-component-update --disable-sync --no-first-run --disable-features=msEdgeSidebarV2")
        .with_bounds(physical_bounds(initial_width,initial_height))
        .with_custom_protocol("yichen-chart".into(), move |_, req| {
            let allowed = req.method() == "GET" && req.uri().to_string() == PROTOCOL_PAGE && req.body().is_empty() && !document_used.swap(true, Ordering::SeqCst);
            if !allowed { protocol_denied.store(true, Ordering::SeqCst); }
            wry::http::Response::builder().status(if allowed {200} else {403})
                .header("Content-Type", "text/html; charset=utf-8")
                .header("X-Content-Type-Options", "nosniff")
                .header("Cache-Control", "no-store")
                .header("Content-Security-Policy", policy.as_str())
                .body(Cow::<'static, [u8]>::Owned(if allowed { document.clone() } else { Vec::new() })).expect("fixed response")
        })
        .with_ipc_handler(move |req| {
            if req.uri().to_string() != PAGE || req.body().len() > 32768 {
                ipc_denied.store(true, Ordering::SeqCst); return;
            }
            if let Ok(mut queue) = ipc_queue.lock() {
                if queue.len() >= 3 { ipc_denied.store(true, Ordering::SeqCst); }
                else { queue.push(req.body().clone()); }
            } else { ipc_denied.store(true, Ordering::SeqCst); }
        })
        .with_navigation_handler(move |uri| {
            let allow = uri == PAGE && !navigation_used.swap(true, Ordering::SeqCst);
            if !allow { nav_denied.store(true, Ordering::SeqCst); } allow
        })
        .with_new_window_req_handler(move |_,_| { popup_denied.store(true, Ordering::SeqCst); wry::NewWindowResponse::Deny })
        .with_download_started_handler(move |_,_| { download_denied.store(true, Ordering::SeqCst); false })
        .build_as_child(&window).map_err(|_| "runtime/webview")?;
    let browser_exit = observe_browser_environment_exit(&view.controller(), &view.environment())
        .map_err(|_| "runtime/browser-exit-observer")?;
    let result = (|| -> Result<Value> {
        configure_offline_capture_rasterization(&view.controller()).map_err(|_| "render/scale")?;
        let observed = runtime::controller_version(&view.controller())?;
        if let Err(error) = runtime::check_controller_version(&view.controller(), &version) {
            let image = runtime::controller_image_path(&view.controller())
                .map(|path| json!({"path": path}))
                .unwrap_or_else(|code| json!({"error": code}));
            return Ok(json!({"schema_version":1,"ok":false,"error":error,
            "runtime":{"version":observed,"distribution_mode":mode,"process_image":image},
            "required_version":version}));
        }
        if let Some(bundle) = &bundle {
            bundle.check_controller(&view.controller())?;
        }
        let guard_denied = Arc::clone(&denied);
        let lifecycle_denied = Arc::clone(&denied);
        install_component_realm_guard(
            &view.controller(),
            &view.environment(),
            PAGE,
            move |method, uri| {
                let allow = method == "GET" && uri == PAGE;
                if !allow {
                    guard_denied.store(true, Ordering::SeqCst);
                }
                allow
            },
            move |_| {
                lifecycle_denied.store(true, Ordering::SeqCst);
            },
        )
        .map_err(|_| "runtime/guard")?;
        view.load_url(PAGE).map_err(|_| "render/load")?;
        let mut handshake = Handshake::default();
        let mut receipt = None;
        let mut failure = None;
        let captured = Arc::new(Mutex::new(None));
        let mut physical_size = None;
        let deadline = (Instant::now() + Duration::from_secs(35)).min(worker_deadline);
        event_loop.run_return(|event, _, flow| {
        *flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(10));
        if !matches!(event, Event::MainEventsCleared) { return; }
        let mut step = || -> Result<()> {
            if denied.load(Ordering::SeqCst) { return Err("render/denied"); }
            if Instant::now() >= deadline { return Err("render/timeout"); }
            let queue = std::mem::take(&mut *messages.lock().map_err(|_| "render/protocol")?);
            for text in queue {
                match handshake.accept(&text)? {
                    Message::Layout {width,height,..} => {
                        let (physical_width,physical_height) = raster_size(width,height)?;
                        physical_size = Some((physical_width,physical_height));
                        window.set_inner_size(tao::dpi::PhysicalSize::new(physical_width,physical_height));
                        view.set_bounds(physical_bounds(physical_width,physical_height)).map_err(|_| "render/resize")?;
                        view.evaluate_script("window.__YICHEN_CHART_VIEWPORT_APPLIED__();").map_err(|_| "render/resize")?;
                    }
                    Message::Ready {geometry,audit,..} => {
                        #[cfg(feature = "exit-diagnostics")]
                        eprintln!("YICHEN-CHART-CAPTURE-DIAGNOSTIC {}", json!({
                            "expected_physical":physical_size,"output_scale":scale,
                            "current_window_scale":window.scale_factor(),
                            "window_size":format!("{:?}",window.inner_size()),
                            "view_bounds":format!("{:?}",view.bounds())}));
                        // Recheck absence immediately before the native writer opens the path.
                        if fs::symlink_metadata(&request.output_path).is_ok() { return Err("output/exists"); }
                        let done = Arc::clone(&captured);
                        capture_preview_png_create_new(&view.controller(), request.output_path.clone(), move |success| {
                            if let Ok(mut result) = done.lock() { *result = Some(success); }
                        }).map_err(|error| if error == NativeWebviewError::CaptureStreamUnavailable
                            && fs::symlink_metadata(&request.output_path).is_ok() {
                            "output/exists"
                        } else { "render/capture" })?;
                        receipt = Some(json!({"schema_version":1,"ok":true,"geometry":geometry,"audit":audit,
                            "runtime":{"version":observed,"distribution_mode":mode,"scale_factor":scale}}));
                    }
                    Message::Error {code,diagnostics} => {
                        receipt = Some(json!({"schema_version":1,"ok":false,"error":code,"diagnostics":diagnostics}));
                        *flow = ControlFlow::Exit;
                    },
                }
            }
            Ok(())
        };
        if let Err(error) = step() { failure=Some(error); *flow=ControlFlow::Exit; return; }
        if let Ok(result) = captured.lock() {
            if let Some(success) = *result {
                if !success { failure=Some("render/capture"); }
                *flow=ControlFlow::Exit;
            }
        }
    });
        if let Some(error) = failure {
            return Err(error);
        }
        let mut receipt = receipt.ok_or("render/protocol")?;
        if receipt["ok"] == false {
            return Ok(receipt);
        }
        let (width, height) = physical_size.ok_or("render/protocol")?;
        let geometry =
            serde_json::from_value(receipt["geometry"].clone()).map_err(|_| "render/protocol")?;
        receipt["pixels"] = inspect_png(&request.output_path, width, height, &geometry, scale)?;
        Ok(receipt)
    })();
    #[cfg(feature = "exit-diagnostics")]
    eprintln!(
        "YICHEN-CHART-EXIT-DIAGNOSTIC {}",
        json!({
            "phase":"before_close","observation":browser_exit.diagnostic_snapshot()
        })
    );
    drop(view);
    drop(context);
    #[cfg(feature = "exit-diagnostics")]
    let exit_started = Instant::now();
    // A fresh environment can finish its normal shutdown after five seconds.
    // Wait for its real event within the original worker budget, not a sleep
    // or an empty process-list assumption, and never restart the deadline.
    let exit_deadline = worker_deadline;
    #[cfg(feature = "exit-diagnostics")]
    let mut exit_pump_steps = 0_u64;
    event_loop.run_return(|event, _, flow| {
        *flow = ControlFlow::WaitUntil(Instant::now() + Duration::from_millis(10));
        #[cfg(feature = "exit-diagnostics")]
        if matches!(event, Event::MainEventsCleared) {
            exit_pump_steps = exit_pump_steps.saturating_add(1);
        }
        if matches!(event, Event::MainEventsCleared)
            && (browser_exit.has_exited() || Instant::now() >= exit_deadline)
        {
            *flow = ControlFlow::Exit;
        }
    });
    let exited = browser_exit.has_exited();
    #[cfg(feature = "exit-diagnostics")]
    eprintln!(
        "YICHEN-CHART-EXIT-DIAGNOSTIC {}",
        json!({
            "phase":"after_wait","elapsed_ms":exit_started.elapsed().as_millis(),
            "pump_steps":exit_pump_steps,"observation":browser_exit.diagnostic_snapshot()
        })
    );
    drop(browser_exit);
    drop(window);
    if !exited {
        eprintln!("YICHEN-CHART-BROWSER-EXIT:timeout");
    }
    finish_render_after_browser_exit(result, exited, denied.load(Ordering::SeqCst))
}

fn finish_render_after_browser_exit(
    result: Result<Value>,
    exited: bool,
    denied: bool,
) -> Result<Value> {
    match result {
        Ok(value) if value["ok"] == true => {
            if !exited {
                return Err("runtime/browser-exit-timeout");
            }
            if denied {
                return Err("render/denied");
            }
            Ok(value)
        }
        original => original,
    }
}

#[cfg(test)]
mod browser_exit_tests {
    use super::{finish_render_after_browser_exit, raster_size};
    use serde_json::json;

    #[test]
    fn browser_exit_timeout_cannot_deliver_an_unconfirmed_capture() {
        assert_eq!(
            finish_render_after_browser_exit(Ok(json!({"ok":true})), false, false),
            Err("runtime/browser-exit-timeout")
        );
        assert_eq!(
            finish_render_after_browser_exit(Ok(json!({"ok":true})), true, true),
            Err("render/denied")
        );
        assert_eq!(
            finish_render_after_browser_exit(Ok(json!({"ok":true})), true, false),
            Ok(json!({"ok":true}))
        );
    }

    #[test]
    fn browser_exit_timeout_preserves_the_original_render_failure() {
        assert_eq!(
            finish_render_after_browser_exit(Err("render/geometry"), false, false),
            Err("render/geometry")
        );
        let rejected = json!({"ok":false,"error":"runtime/version"});
        assert_eq!(
            finish_render_after_browser_exit(Ok(rejected.clone()), false, false),
            Ok(rejected)
        );
    }

    #[test]
    fn fixed_raster_has_no_fractional_monitor_rounding() {
        assert_eq!(raster_size(1280, 849), Ok((2560, 1698)));
        assert_eq!(raster_size(1281, 851), Ok((2562, 1702)));
        assert_eq!(raster_size(1280, 900), Ok((2560, 1800)));
    }

    #[test]
    fn fixed_raster_preserves_the_physical_pixel_budget() {
        assert_eq!(raster_size(0, 1), Err("render/size"));
        assert_eq!(raster_size(1, 0), Err("render/size"));
        assert_eq!(raster_size(u32::MAX, 1), Err("render/size"));
        assert_eq!(raster_size(3200, 12000), Err("render/size"));
        assert_eq!(raster_size(4096, 4096), Ok((8192, 8192)));
        assert_eq!(raster_size(4096, 4097), Err("render/size"));
    }
}

fn raster_size(width: u32, height: u32) -> Result<(u32, u32)> {
    if OFFLINE_CAPTURE_SCALE != 2 {
        return Err("render/scale");
    }
    raster_budget(width, height)
}

fn physical_bounds(width: u32, height: u32) -> wry::Rect {
    wry::Rect {
        position: PhysicalPosition::new(0, 0).into(),
        size: PhysicalSize::new(width, height).into(),
    }
}

fn read_document(request: &Request) -> Result<Vec<u8>> {
    let directory = yichen_file_native::NativeDirectory::open_trusted(&request.workspace_root)
        .map_err(|_| "request/workspace")?;
    let mut file = directory
        .open_file(std::ffi::OsStr::new("document.html"), false)
        .map_err(|_| "request/document")?;
    let snapshot = file.snapshot().map_err(|_| "request/document")?;
    if snapshot.length > MAX_DOCUMENT {
        return Err("request/document-size");
    }
    let mut document = Vec::new();
    while (document.len() as u64) < snapshot.length {
        let bytes = file
            .read_range(
                snapshot,
                document.len() as u64,
                (snapshot.length - document.len() as u64).min(1024 * 1024) as u32,
            )
            .map_err(|_| "request/document")?;
        if bytes.is_empty() {
            return Err("request/document");
        }
        document.extend_from_slice(&bytes);
    }
    if file.snapshot().map_err(|_| "request/document")? != snapshot {
        return Err("request/document-changed");
    }
    if document.len() as u64 > MAX_DOCUMENT {
        return Err("request/document-size");
    }
    Ok(document)
}

fn validate_environment(request: &Request, bundle: Option<&BundledRuntime>) -> Result<()> {
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("WEBVIEW2_") && upper != "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER" {
            return Err("runtime/environment");
        }
    }
    match (
        bundle,
        std::env::var_os("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER"),
    ) {
        (None, None) => Ok(()),
        (Some(bundle), Some(folder))
            if std::path::Path::new(&folder) == request.program_root.join("runtime/webview2")
                && bundle.directory() == request.program_root.join("runtime/webview2") =>
        {
            Ok(())
        }
        _ => Err("runtime/environment"),
    }
}
