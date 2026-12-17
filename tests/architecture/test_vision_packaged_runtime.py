from __future__ import annotations

from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]


def _rust(name: str) -> str:
    return (ROOT / "apps/yichen-desktop/src-tauri/src" / name).read_text(encoding="utf-8")


def test_desktop_vision_uses_bounded_packaged_sidecar_utility() -> None:
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(
        encoding="utf-8"
    )
    bridge = (
        ROOT / "apps/yichen-desktop/src-tauri/src/agent_bridge.rs"
    ).read_text(encoding="utf-8")
    utility = (
        ROOT / "apps/yichen-desktop/src-tauri/src/vision_utility.rs"
    ).read_text(encoding="utf-8")
    beichen = (
        ROOT / "apps/yichen-desktop/src-tauri/src/beichen.rs"
    ).read_text(encoding="utf-8")

    assert 'Command::new("python")' not in main
    assert 'Command::new("python")' not in bridge
    assert "quick_capture_cli.py" not in main
    assert "quick_capture_cli.py" not in bridge
    assert "std::env::current_dir()" not in main[main.index("fn map_vision_control_cli_status"):]
    assert 'const VISION_UTILITY_SWITCH: &str = "--vision-control-utility"' in utility
    assert "CREATE_NO_WINDOW" in utility
    assert "child.try_wait()" in utility
    assert "child.kill()" in utility
    assert "stdout_size > max_stdout_bytes" in utility
    assert "stderr_size > STDERR_MAX_BYTES" in utility
    assert "pub(crate) fn vision_utility_roots" in beichen
    assert 'runtime.join("beichen-sidecar.exe")' in beichen
    assert 'runtime.join("_internal")' in beichen
    assert ".directory(DataDirectory::BeichenSidecar)" in beichen


def test_periodic_target_validation_never_starts_the_capture_utility() -> None:
    heartbeat = _rust("main.rs").split("fn beichen_vision_control_target_validate(", 1)[1].split(
        "#[tauri::command]", 1
    )[0]
    assert "try_normal_profile_read(" in heartbeat
    assert "validate_vision_capture_target(" in heartbeat
    assert "vision_utility" not in heartbeat
    assert "--validate-target" not in heartbeat


def test_manual_vision_is_not_a_registry_or_gateway_model_entry() -> None:
    registry = _rust("capability_registry.rs")
    beichen = _rust("beichen.rs")
    static_prompt = registry.split("fn render_saved_prompt(", 1)[1].split("fn quick_commands(", 1)[0]
    assert 'entry.source_id != "system.vision_control"' in static_prompt
    assert "append_vision_prompt" not in registry
    assert ".with_vision_control(beichen.vision_control())" not in registry
    assert "vision_control_tool_package()" not in beichen
    assert "computer_use_tool_handlers()" in beichen
    gateway = beichen.split("impl DesktopToolGateway {", 1)[1].split("impl std::ops::Deref", 1)[0]
    assert "apply_framework_capture_visibility(&mut current)" in gateway
    assert "beichen_computer_use::apply_visibility(&mut current)" in gateway
    assert "self.vision_control.apply_visibility" not in gateway
    for operation in ("visible_catalog", "search", "describe", "prepare", "invoke"):
        assert f"fn {operation}(" in gateway
    assert "let _ = self.vision_control.clear()" in beichen


def test_computer_use_group_has_one_capture_dispatch_and_five_control_gated_inputs() -> None:
    tools = _rust("agent_control_tools.rs")
    package = tools.split("pub fn computer_use_tool_package()", 1)[1].split(
        "pub fn agent_control_tool_handlers(", 1
    )[0]
    assert package.count("computer_use_definition(") == 10
    capture = package.split("COMPUTER_USE_CAPTURE_TOOL_ID,", 1)[1].split("computer_use_definition(", 1)[0]
    assert "computer_use_capture_target_schema()" in capture
    definition = tools.split("fn computer_use_definition(", 1)[1].split("fn definition(", 1)[0]
    assert "SESSION_PERMISSION" in definition
    assert "VISION_INPUT_PERMISSION" in definition
    assert "YichenToolSideEffect::Read" in definition
    assert "YichenToolSideEffect::Write" in definition
    assert "YichenToolConfirmationPolicy::NotRequired" in definition
    assert '"/api/agent/v1/vision/capture"' not in tools
    assert '"/api/agent/v1/vision/capture"' not in _rust("agent_bridge.rs")
    assert "VisionControlToolHandler" not in tools


def test_computer_use_capture_and_manual_staging_preserve_separate_target_provenance() -> None:
    bridge = _rust("agent_bridge.rs")
    main = _rust("main.rs")
    capture = bridge.split("fn capture_selected_vision_frame(", 1)[1].split("pub fn start(", 1)[0]
    for field in ("target.matches_selection(selection)", "target.verify_snapshot(&snapshot)",
                  '"--target-kind"', '"--target-id"', '"--resolution"'):
        assert field in capture
    assert '"--metadata-json"' in capture
    assert '"yichen_computer_use_read_only_capture"' in capture
    assert 'receipt["observation_target"]' in capture
    assert "DesktopPageCaptureState" in capture
    assert capture.index("target.verify_snapshot(&snapshot)") < capture.index(".commit(") < capture.index(".consume(")
    stage = main.split("fn beichen_conversation_screen_capture_stage(", 1)[1].split(
        "fn beichen_vision_control_cache_capture(", 1
    )[0]
    expected_order = [
        "authenticated_interconnect_scope()",
        "try_normal_profile_read(",
        "vision_control.try_operation()",
        "authorized_session(",
        "matches_capture_request(",
        "vision_runtime_generation(",
        "vision_utility::capture_conversation_png(",
        "vision_runtime_generation(",
        "session_is_current(",
        "validate_capture(",
        "check_interconnect_scope(",
        "session_is_current(",
        ".stage_image_png(",
        "vision_control.record_staged_capture(",
    ]
    end = 0
    for marker in expected_order:
        end = stage.index(marker, end) + len(marker)
    assert "std::fs" not in stage
    validator = bridge.split("fn validate_selected_vision_capture(", 1)[1].split("fn vision_observation_status(", 1)[0]
    assert "snapshot.target.target_id != target_id" in validator
    assert "snapshot.frame_width" in validator and "snapshot.frame_height" in validator
    assert "record_staged_capture" not in validator


def test_input_fence_has_one_shared_gate_snapshot_geometry_and_cooperative_cancellation() -> None:
    computer_use = _rust("beichen_computer_use.rs")
    utility = _rust("vision_utility.rs")
    assert "view.try_operation()?" in computer_use
    assert "bind_delivered_frame(ticket, snapshot.visible_frame(&target)?)" in computer_use
    assert "CaptureFrame::consume(" in computer_use
    assert "self.may_dispatch(" in computer_use
    assert "self.lease.write_fence_current(&self.coordinator)" in computer_use
    assert "vision_utility::run_guarded(" in _rust("agent_bridge.rs")
    assert "Stdio::piped()" in utility
    assert "drop(guard_stdin.take())" in utility
    assert "CANCELLATION_GRACE" in utility
    assert "VisionUtilityError::Cancelled" in utility


def test_framework_page_capture_is_separate_and_windows_tool_and_route_are_retired() -> None:
    tools = _rust("agent_control_tools.rs")
    bridge = _rust("agent_bridge.rs")
    registry = _rust("capability_registry.rs")
    assert "AGENT_SCREEN_CAPTURE_TOOL_ID" not in tools
    assert "AgentControlOperation::ScreenCapture" not in tools
    assert "ScreenCaptureRequest" not in bridge
    assert "quick-screen-capture" not in bridge
    assert "yichen_screen_capture" not in bridge
    assert "screen_capture" not in registry
    selection = bridge.split("fn visible_page_capture_renderer", 1)[1].split(
        "async fn handle_page_capture(", 1
    )[0]
    assert '.get_webview("main")' in selection
    assert ".filter(is_main_renderer)" in selection
    assert "let window = renderer.window();" in selection
    assert "window.is_visible()" in selection and "window.is_minimized()" in selection
    assert "renderer.url()" in selection
    page = bridge.split("async fn handle_page_capture(", 1)[1].split("pub(crate) enum VisionCaptureSource", 1)[0]
    assert page.index("page_capture.scope_mismatch") < page.index("visible_page_capture_renderer(app)")
    assert '"yichen_page_capture": true' in page
    permissions = tools.split("pub(crate) fn apply_framework_capture_visibility(", 1)[1].split(
        "const COMPUTER_USE_PACKAGE_ID", 1
    )[0]
    assert "native_was_visible" in permissions
    assert "modules.contains(PROVIDER_MODULE)" in permissions
    assert "NATIVE_CONTROL_PERMISSION" in tools
    assert "tool_id == AGENT_PAGE_CAPTURE_TOOL_ID" in tools
    main = _rust("main.rs")
    assert "vision_full_control_session" not in main
    assert "vision_session_enter_input" not in main
    assert "vision_session_enter_input" not in bridge
    for operation in ("apply", "status", "stop", "exit_input", "set_input_authorized"):
        assert f"agent_bridge::beichen_vision_session_{operation}" in main
