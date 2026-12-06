from __future__ import annotations

import re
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


def test_vision_prompt_and_gateway_use_the_same_live_session_not_static_settings() -> None:
    registry = _rust("capability_registry.rs")
    beichen = _rust("beichen.rs")
    bridge = _rust("agent_bridge.rs")
    static_prompt = registry.split("fn render_saved_prompt(", 1)[1].split("fn quick_commands(", 1)[0]
    assert 'entry.source_id != "system.vision_control"' in static_prompt
    assert "append_vision_prompt(content, &session.mode_name)" in registry
    assert ".with_vision_control(beichen.vision_control())" in registry
    assert "vision_exposed" in registry
    assert "self.vision_control.session_for(person_id, workspace_id)" in registry
    assert 'mode_name == "full_control"' in registry
    gateway = beichen.split("impl DesktopToolGateway {", 1)[1].split("impl std::ops::Deref", 1)[0]
    assert "apply_framework_capture_visibility(&mut current)" in gateway
    assert "self.vision_control.apply_visibility(&mut current)" in gateway
    for operation in ("visible_catalog", "search", "describe", "prepare", "invoke"):
        assert f"fn {operation}(" in gateway
    assert 'vision_control.binding.s{}' in bridge
    assert "let _ = self.vision_control.clear()" in beichen


def test_vision_tool_group_has_one_target_free_capture_and_five_control_gated_inputs() -> None:
    tools = _rust("agent_control_tools.rs")
    package = tools.split("pub fn vision_control_tool_package()", 1)[1].split(
        "pub fn agent_control_tool_handlers(", 1
    )[0]
    assert package.count("vision_control_definition(") == 6
    capture = package.split("VISION_CONTROL_CAPTURE_TOOL_ID,", 1)[1].split("vision_control_definition(", 1)[0]
    assert "empty_input_schema()" in capture
    definition = tools.split("fn vision_control_definition(", 1)[1].split("fn definition(", 1)[0]
    assert "VISION_CAPTURE_PERMISSION" in definition
    assert "VISION_INPUT_PERMISSION" in definition
    assert "YichenToolSideEffect::Read" in definition
    assert "YichenToolSideEffect::Write" in definition
    assert "YichenToolConfirmationPolicy::NotRequired" in definition
    assert '"/api/agent/v1/vision/capture"' in tools
    assert '"owner_person_id": context.actor_id' in tools


def test_vision_recapture_is_managed_selected_target_and_success_only_snapshot() -> None:
    bridge = _rust("agent_bridge.rs")
    main = _rust("main.rs")
    capture = bridge.split("fn handle_vision_capture(", 1)[1].split("fn handle_vision_control_input(", 1)[0]
    for field in ("session.target_kind", "session.target_id", "session.resolution"):
        assert field in capture
    assert '"--metadata-json"' in capture
    assert '"yichen_vision_capture": true' in capture
    assert "DesktopPageCaptureState" in capture
    assert "vision_control" in capture
    record_snapshot = re.search(r"\bstate\s*\.\s*record_snapshot\(", capture)
    assert record_snapshot is not None
    assert capture.index(".consume(") < record_snapshot.start()
    stage = main.split("fn beichen_conversation_screen_capture_stage(", 1)[1].split(
        "fn beichen_vision_control_cache_capture(", 1
    )[0]
    expected_order = [
        "authenticated_component_context()",
        "try_normal_profile_read(",
        "vision_control.try_operation()",
        "authorized_session(",
        "matches_capture_request(",
        "vision_runtime_generation(",
        "vision_utility::capture_conversation_png(",
        "vision_runtime_generation(",
        "session_is_current(",
        "validate_capture(",
        "session_is_current(",
        "authenticated_component_context()",
        ".stage_image_png(",
        "vision_control.record_snapshot(",
    ]
    end = 0
    for marker in expected_order:
        end = stage.index(marker, end) + len(marker)
    assert "std::fs" not in stage
    validator = bridge.split("pub(crate) fn validate_capture(", 1)[1].split("fn ensure_vision_session_current(", 1)[0]
    assert "snapshot.target.target_id != session.target_id" in validator
    assert "snapshot.frame_width" in validator and "snapshot.frame_height" in validator
    assert "record_snapshot" not in validator


def test_input_fence_has_one_shared_gate_snapshot_geometry_and_cooperative_cancellation() -> None:
    bridge = _rust("agent_bridge.rs")
    utility = _rust("vision_utility.rs")
    operation = bridge.split("fn handle_vision_control_input(", 1)[1].split(
        "fn project_vision_control_partial_result(", 1
    )[0]
    for marker in ("state.try_operation()", "vision_control.snapshot_required", "vision_control.snapshot_dimensions_mismatch",
                   '"--expected-target-json"', '"--session-guard-stdin"', "run_guarded(", "Some(10)"):
        assert marker in operation
    assert '"vision_control.session_ended"' in bridge.split("fn project_vision_control_partial_result(", 1)[1].split(
        "pub fn start(", 1
    )[0]
    assert "executed_input_events" in operation
    assert "Stdio::piped()" in utility
    assert "drop(guard_stdin.take())" in utility
    assert "CANCELLATION_GRACE" in utility
    assert "VisionUtilityError::Cancelled" in utility
    assert 'state.session_is_current(&session)' in operation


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
    page = bridge.split("async fn handle_page_capture(", 1)[1].split("fn handle_vision_capture(", 1)[0]
    assert page.index("page_capture.scope_mismatch") < page.index("visible_page_capture_renderer(app)")
    assert '"yichen_page_capture": true' in page
    permissions = tools.split("pub(crate) fn apply_framework_capture_visibility(", 1)[1].split(
        "pub const VISION_CONTROL_HOTKEY_TOOL_ID", 1
    )[0]
    assert "native_was_visible" in permissions
    assert "modules.contains(PROVIDER_MODULE)" in permissions
    assert "NATIVE_CONTROL_PERMISSION" in tools
    assert "tool_id == AGENT_PAGE_CAPTURE_TOOL_ID" in tools
    main = _rust("main.rs")
    assert "vision_full_control_session" not in main
    for operation in ("apply", "status", "stop"):
        assert f"agent_bridge::beichen_vision_session_{operation}" in main
