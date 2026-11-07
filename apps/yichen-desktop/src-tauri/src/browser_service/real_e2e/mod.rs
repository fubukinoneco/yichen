mod loopback;
mod scenario;
mod controlled;

use std::fs;

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use self::loopback::LoopbackFixture;
use self::scenario::run_scenario;

const ENABLE_ENV: &str = "YICHEN_BROWSER_SERVICE_REAL_E2E";

pub(crate) fn requested() -> bool {
    std::env::var(ENABLE_ENV).ok().as_deref() == Some("1")
}

pub(crate) fn start(app: AppHandle) {
    // The production personal browser is a child of the visible main window.
    // The real-E2E shell skips normal startup, so make that same parent
    // condition explicit before asking Wry to attach and navigate the child.
    let parent_ready = app
        .get_webview_window("main")
        .ok_or("browser_service.real_e2e_personal_browser_parent_unavailable")
        .and_then(|window| {
            window
                .unminimize()
                .and_then(|()| window.show())
                .map_err(|_| "browser_service.real_e2e_personal_browser_parent_unavailable")
        });
    tauri::async_runtime::spawn(async move {
        let receipt = match parent_ready {
            Ok(()) => match run(&app).await {
                Ok(receipt) => receipt,
                Err(code) => json!({"schema_version": 2, "status": "failed", "code": code}),
            },
            Err(code) => json!({"schema_version": 2, "status": "failed", "code": code}),
        };
        let passed = receipt.get("status").and_then(Value::as_str) == Some("passed");
        println!(
            "YICHEN-BROWSER-SERVICE-REAL-E2E:{}",
            serde_json::to_string(&receipt).unwrap_or_else(|_| "{\"status\":\"failed\"}".into())
        );
        app.exit(if passed { 0 } else { 1 });
    });
}

async fn run(app: &AppHandle) -> Result<Value, &'static str> {
    let configured_root = std::env::var_os("YICHEN_DATA_ROOT")
        .ok_or("browser_service.real_e2e_isolated_root_required")?;
    let metadata = fs::symlink_metadata(&configured_root)
        .map_err(|_| "browser_service.real_e2e_isolated_root_unavailable")?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("browser_service.real_e2e_isolated_root_unavailable");
    }
    let data_root = fs::canonicalize(configured_root)
        .map_err(|_| "browser_service.real_e2e_isolated_root_unavailable")?;
    let fixture = LoopbackFixture::start()?;
    run_scenario(app, &fixture, &data_root).await
}
