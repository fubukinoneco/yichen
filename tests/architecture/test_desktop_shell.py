from __future__ import annotations

import json
import tomllib
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
DESKTOP = ROOT / "apps/yichen-desktop/src-tauri"


def test_tauri_shell_uses_loopback_dev_server_and_built_frontend() -> None:
    config = json.loads((DESKTOP / "tauri.conf.json").read_text(encoding="utf-8"))

    assert config["build"]["devUrl"] == "http://127.0.0.1:1420"
    assert config["build"]["frontendDist"] == "../../../build/yichen-desktop-ui"
    assert config["bundle"]["active"] is False
    assert config["app"]["windows"][0]["visible"] is False


def test_private_tool_response_hook_preserves_original_main_window_configuration() -> None:
    config = json.loads((DESKTOP / "tauri.conf.json").read_text(encoding="utf-8"))
    assert config["app"]["windows"] == [{
        "label": "main", "create": False, "title": "易辰",
        "width": 1280, "height": 800, "minWidth": 960, "minHeight": 640,
        "center": True, "visible": False, "resizable": False, "maximizable": False,
    }]
    source = (DESKTOP / "src/main.rs").read_text(encoding="utf-8")
    setup = source[source.index(".setup(move |app| {"):]
    create = setup.index("tauri::WebviewWindowBuilder::from_config(app, &main_window_config)")
    hook = setup.index("private_tool_worker_assets::protect_private_tool_worker_response")
    built = setup.index(".build()?;", hook)
    early_return = setup.index("if browser_service::real_e2e::requested()")
    assert create < hook < built < early_return
    assert 'find(|window| window.label == "main")' in setup[:create]
    assert "private_worker_response_assets.as_deref()" in setup[hook:built]
    assert "tauri_context.assets()" in source
    assert ".manage(private_worker_assets)" in source
    assert "'unsafe-eval'" not in config["app"]["security"]["csp"]


def test_desktop_crate_owns_tauri_and_depends_on_stable_core_crates() -> None:
    manifest = tomllib.loads((DESKTOP / "Cargo.toml").read_text(encoding="utf-8"))

    assert manifest["dependencies"]["tauri"] == {
        "version": "2.11.3",
        "features": ["tray-icon", "unstable"],
    }
    assert manifest["dependencies"]["yichen-kernel"]["path"] == (
        "../../../crates/yichen-kernel"
    )
    assert manifest["dependencies"]["yichen-contracts"]["path"] == (
        "../../../crates/yichen-contracts"
    )
    assert manifest["dependencies"]["yichen-identity"]["path"] == (
        "../../../crates/yichen-identity"
    )
    assert manifest["dependencies"]["yichen-platform-windows"]["path"] == (
        "../../../crates/yichen-platform-windows"
    )
    assert manifest["dependencies"]["yichen-postgres-runtime"]["path"] == (
        "../../../crates/yichen-postgres-runtime"
    )
    assert manifest["dependencies"]["yichen-runtime"]["path"] == (
        "../../../crates/yichen-runtime"
    )
    assert manifest["dependencies"]["tauri-plugin-dialog"] == "=2.7.1"
    assert manifest["dependencies"]["tauri-plugin-autostart"] == "=2.5.1"
    assert manifest["dependencies"]["getrandom"] == "=0.4.3"
    assert manifest["features"]["custom-protocol"] == ["tauri/custom-protocol"]
    assert "axum" not in manifest["dependencies"]
    assert "hyper" not in manifest["dependencies"]


def test_webview2_preflight_runs_before_tauri_builder() -> None:
    main_source = (DESKTOP / "src/main.rs").read_text(encoding="utf-8")
    webview_source = (DESKTOP / "src/webview2.rs").read_text(encoding="utf-8")

    assert main_source.index("webview2::installed_version") < main_source.index(
        "tauri::Builder::default"
    )
    assert "{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}" in webview_source
    assert "YICHEN-DESKTOP-WEBVIEW2-MISSING" in webview_source
    assert main_source.startswith(
        '#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]'
    )


def test_windows_icon_is_a_real_ico_file() -> None:
    icon = DESKTOP / "icons/icon.ico"

    assert icon.stat().st_size > 1024
    assert icon.read_bytes().startswith(b"\x00\x00\x01\x00")


def test_typed_ipc_command_and_event_names_match_frontend_adapter() -> None:
    ipc_source = (DESKTOP / "src/ipc.rs").read_text(encoding="utf-8")
    frontend_source = (
        ROOT / "apps/yichen-desktop-ui/src/platform/desktop-runtime.ts"
    ).read_text(encoding="utf-8")
    event_source = (
        ROOT / "apps/yichen-desktop-ui/src/platform/runtime-events.ts"
    ).read_text(encoding="utf-8")

    for stable_name in ("desktop.bootstrap_health",):
        assert stable_name in ipc_source
        assert stable_name in frontend_source
    for stable_name in ("desktop.runtime_ready", "desktop:runtime-ready"):
        assert stable_name in ipc_source
        assert stable_name in event_source

    assert "CommandEnvelope<" in ipc_source
    assert "CommandResponseEnvelope<" in ipc_source
    assert "EventEnvelope<" in ipc_source


def test_identity_commands_and_profile_gate_match_frontend_adapter() -> None:
    auth_source = (DESKTOP / "src/auth.rs").read_text(encoding="utf-8")
    frontend_source = (
        ROOT / "apps/yichen-desktop-ui/src/platform/identity-runtime.ts"
    ).read_text(encoding="utf-8")

    for stable_name in (
        "identity.auth_status",
        "identity.create",
        "identity.login",
        "identity.logout",
    ):
        assert stable_name in auth_source
        assert stable_name in frontend_source

    assert "WorkspaceDatabaseKey::new" in auth_source
    assert "IdentityProfileService::new" in auth_source


def test_runtime_mode_commands_use_authenticated_desktop_adapter() -> None:
    mode_source = (DESKTOP / "src/mode.rs").read_text(encoding="utf-8")
    frontend_source = (
        ROOT / "apps/yichen-desktop-ui/src/platform/runtime-mode.ts"
    ).read_text(encoding="utf-8")

    for stable_name in ("runtime.mode_status", "runtime.mode_change"):
        assert stable_name in mode_source
        assert stable_name in frontend_source

    assert "expected_revision" in mode_source
    assert "identity.authentication_required" in mode_source
    assert "RuntimeModeController" in mode_source


def test_desktop_lifecycle_hides_to_tray_and_requires_exit_plan() -> None:
    main_source = (DESKTOP / "src/main.rs").read_text(encoding="utf-8")
    lifecycle_source = (DESKTOP / "src/lifecycle.rs").read_text(encoding="utf-8")
    frontend_source = (
        ROOT / "apps/yichen-desktop-ui/src/platform/desktop-lifecycle.ts"
    ).read_text(encoding="utf-8")
    event_source = (
        ROOT / "apps/yichen-desktop-ui/src/platform/runtime-events.ts"
    ).read_text(encoding="utf-8")

    assert "WindowEvent::CloseRequested" in main_source
    assert "api.prevent_close()" in main_source
    assert "window.hide()" in main_source
    assert 'Some(vec!["--background"])' in main_source
    assert "TrayIconBuilder" in lifecycle_source
    assert "DesktopExitPlan" in lifecycle_source
    assert "EXIT_PLAN_LIFETIME_MS" in lifecycle_source
    for stable_name in (
        "desktop.autostart_status",
        "desktop.autostart_change",
        "desktop.exit_plan",
        "desktop.exit_confirm",
    ):
        assert stable_name in lifecycle_source
        assert stable_name in frontend_source
    assert "desktop.exit_requested" in lifecycle_source
    assert "desktop.exit_requested" in event_source
