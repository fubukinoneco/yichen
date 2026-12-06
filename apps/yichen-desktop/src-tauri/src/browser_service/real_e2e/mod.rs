mod loopback;
mod profile_probe;
mod scenario;
mod controlled;
mod conversation;
mod public_page;
pub(super) mod standard_tools;

use std::fs;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use self::loopback::LoopbackFixture;
use self::scenario::run_scenario;
use crate::auth::DesktopIdentityState;
use crate::browser::authenticated_browser_context;

const ENABLE_ENV: &str = "YICHEN_BROWSER_SERVICE_REAL_E2E";

pub(crate) fn requested() -> bool {
    matches!(std::env::var(ENABLE_ENV).ok().as_deref(), Some("1" | "public-page"))
}

pub(crate) fn isolated_shell_profile(app: &AppHandle) -> Result<Option<PathBuf>, &'static str> {
    if !requested() { return Ok(None); }
    let profile = seeded_root(app)?.join("fixture-shell-profile");
    fs::create_dir(&profile).map_err(|_| "browser_service.real_e2e_fresh_shell_profile_required")?;
    Ok(Some(profile))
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

fn seeded_root(app: &AppHandle) -> Result<PathBuf, &'static str> {
    let configured_root = std::env::var_os("YICHEN_DATA_ROOT")
        .ok_or("browser_service.real_e2e_isolated_root_required")?;
    let metadata = fs::symlink_metadata(&configured_root)
        .map_err(|_| "browser_service.real_e2e_isolated_root_unavailable")?;
    if metadata.file_attributes() & 0x400 != 0 || !metadata.is_dir() {
        return Err("browser_service.real_e2e_isolated_root_unavailable");
    }
    let data_root = fs::canonicalize(configured_root)
        .map_err(|_| "browser_service.real_e2e_isolated_root_unavailable")?;
    require_seeded_identity(app, &data_root)?;
    Ok(data_root)
}

async fn run(app: &AppHandle) -> Result<Value, &'static str> {
    let data_root = seeded_root(app)?;
    if std::env::var(ENABLE_ENV).ok().as_deref() == Some("public-page") {
        return public_page::run(app, &data_root).await;
    }
    let fixture = LoopbackFixture::start()?;
    let conversation_sidebar = conversation::run(app, &fixture).await;
    let standard = standard_tools::run(app, &fixture, &data_root).await;
    let mut receipt = run_scenario(app, &fixture, &data_root).await;
    let standard_tools = match standard {
        Ok(evidence) => evidence,
        Err(code) => {
            receipt["status"] = json!("failed");
            json!({"status": "failed", "code": code})
        }
    };
    receipt["standard_tools"] = standard_tools;
    receipt["conversation_sidebar"] = match conversation_sidebar {
        Ok(evidence) => evidence,
        Err(code) => {
            receipt["status"] = json!("failed");
            json!({"status":"failed","code":code})
        }
    };
    Ok(receipt)
}

fn require_seeded_identity(app: &AppHandle, data_root: &Path) -> Result<(), &'static str> {
    let invalid = "browser_service.real_e2e_seeded_identity_required";
    let owner = authenticated_browser_context(&app.state::<DesktopIdentityState>())?
        .ok_or(invalid)?;
    if data_root.file_name().and_then(|value| value.to_str()) != Some("data")
        || !owner.identity_directory.canonicalize().is_ok_and(|path| path.starts_with(data_root))
    {
        return Err(invalid);
    }
    let seed = data_root.parent().ok_or(invalid)?.join("identity-seed.json");
    let metadata = fs::symlink_metadata(&seed).map_err(|_| invalid)?;
    if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 || metadata.len() > 1024 {
        return Err(invalid);
    }
    let receipt: Value = serde_json::from_slice(&fs::read(seed).map_err(|_| invalid)?)
        .map_err(|_| invalid)?;
    if receipt["schema_version"] != 1
        || receipt["account_name"] != "beichen-real-acceptance"
        || receipt["person_id"] != owner.person_id
    {
        return Err(invalid);
    }
    Ok(())
}
