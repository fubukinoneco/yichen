from __future__ import annotations

import ctypes
import json

import pytest

from core.beichen_hub.tools.vision_control import quick_capture_cli, screen_capture, targets
from core.beichen_hub.tools.vision_control.settings import (
    LEGACY_DEFAULT_PASSIVE_PROMPT,
    VisionControlSettings,
    VisionControlSettingsStore,
)


def test_metadata_describes_the_actual_fallback_target_without_an_extra_capture(monkeypatch):
    original = {
        "kind": "window", "target_id": "window:0000000000000064:200",
        "native_handle": 100, "process_id": 200, "label": "private title",
        "bounds": {"x": 10, "y": 20, "width": 100, "height": 80},
    }
    current = {**original, "bounds": {**original["bounds"], "x": 25}}
    resolved = []
    captured = []

    def resolve(*_args):
        resolved.append(True)
        return original if len(resolved) == 1 else current

    def fallback(target):
        captured.append(target)
        return screen_capture.Image.new("RGB", (100, 80), (40, 80, 120))

    monkeypatch.setattr(screen_capture, "available", lambda: True)
    monkeypatch.setattr(screen_capture, "resolve_capture_target", resolve)
    monkeypatch.setattr(screen_capture, "_window_class_name", lambda _handle: screen_capture.FIREFOX_WINDOW_CLASS)
    monkeypatch.setattr(screen_capture, "_capture_window_with_print_window", lambda _target: None)
    monkeypatch.setattr(screen_capture, "_capture_window_bounds_fallback", fallback)
    monkeypatch.setattr(screen_capture, "_target_user32", lambda: object())
    monkeypatch.setattr(screen_capture, "read_window_bounds", lambda *_: current["bounds"])
    monkeypatch.setattr(screen_capture, "read_window_process_id", lambda *_: current["process_id"])
    metadata = {}
    data = screen_capture.capture_target_png(
        target_kind="window", target_id=original["target_id"], metadata=metadata,
    )
    assert data.startswith(b"\x89PNG\r\n\x1a\n")
    assert len(resolved) == 2
    assert captured == [current]
    assert metadata == {
        "ok": True,
        "target": {
            **{key: value for key, value in current.items() if key != "label"},
            "frame_geometry": {"kind": "bounds"},
        },
        "frame_width": 100, "frame_height": 80,
    }


def test_metadata_cli_is_explicit_and_does_not_print_output_path(tmp_path, monkeypatch, capsys):
    payload = {"ok": True, "target": {"kind": "display"}, "frame_width": 100, "frame_height": 80}
    def capture(**arguments):
        arguments["metadata"].update(payload)
        return b"mock pixels"
    monkeypatch.setattr(quick_capture_cli, "capture_target_png", capture)
    path = tmp_path / "private-path.png"
    assert quick_capture_cli.main(["--output", str(path), "--metadata-json"]) == 0
    result = capsys.readouterr()
    assert json.loads(result.out) == payload
    assert "private-path" not in result.out
    assert path.read_bytes() == b"mock pixels"


def test_single_monitor_check_uses_bound_handle_not_enumeration():
    class User32:
        def GetMonitorInfoW(self, handle, output):
            assert handle.value == 0x100000001
            info = ctypes.cast(output, ctypes.POINTER(targets._MonitorInfoExW)).contents
            info.szDevice = "monitor-one"
            info.rcMonitor.left = -100
            info.rcMonitor.top = 0
            info.rcMonitor.right = 900
            info.rcMonitor.bottom = 800
            return True
    assert targets.read_display_target(0x100000001, User32()) == {
        "target_id": "display:monitor-one", "native_handle": 0x100000001,
        "bounds": {"x": -100, "y": 0, "width": 1000, "height": 800},
    }


def test_client_rectangle_translates_both_corners_to_device_coordinates():
    points = []

    class User32:
        def GetClientRect(self, handle, output):
            assert handle == 0x100000001
            client = ctypes.cast(output, ctypes.POINTER(targets.wintypes.RECT)).contents
            client.right, client.bottom = 200, 100
            return True

        def ClientToScreen(self, handle, output):
            assert handle == 0x100000001
            point = ctypes.cast(output, ctypes.POINTER(targets.wintypes.POINT)).contents
            points.append((point.x, point.y))
            point.x -= 602
            point.y += 138
            return True

    assert targets.read_window_client_bounds(0x100000001, User32()) == {
        "x": -602, "y": 138, "width": 200, "height": 100,
    }
    assert points == [(0, 0), (200, 100)]


def test_physical_screen_coordinates_restore_previous_context_on_error(monkeypatch):
    contexts = []

    def set_context(context):
        contexts.append(context)
        return 123

    monkeypatch.setattr(targets.platform, "system", lambda: "Windows")
    monkeypatch.setattr(targets, "_dpi_context_setter", lambda: set_context)
    with pytest.raises(RuntimeError, match="capture failed"):
        with targets.physical_screen_coordinates():
            assert contexts == [targets.DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE]
            raise RuntimeError("capture failed")
    assert contexts == [targets.DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, 123]


def test_unavailable_physical_dpi_context_cannot_execute_capture(monkeypatch):
    monkeypatch.setattr(targets.platform, "system", lambda: "Windows")
    monkeypatch.setattr(targets, "_dpi_context_setter", lambda: lambda _: None)
    with pytest.raises(targets.VisionCaptureTargetUnavailableError, match="capture_dpi_context_unavailable"):
        with targets.physical_screen_coordinates():
            pytest.fail("must not use virtualized coordinates")


def test_old_default_prompt_is_migrated_and_custom_prompt_is_preserved(tmp_path):
    store = VisionControlSettingsStore(tmp_path / "settings.json")
    store.save(VisionControlSettings(passive_prompt=LEGACY_DEFAULT_PASSIVE_PROMPT))
    assert store.load().passive_prompt == VisionControlSettings().passive_prompt
    store.save(VisionControlSettings(passive_prompt="custom"))
    assert store.load().passive_prompt == "custom"


def test_display_only_enumeration_never_scans_application_windows(monkeypatch):
    monkeypatch.setattr(targets, "_display_targets", lambda: [{"target_id": "display:one"}])
    monkeypatch.setattr(targets, "_window_targets", lambda: (_ for _ in ()).throw(AssertionError("unexpected window scan")))
    assert targets.enumerate_capture_targets(include_windows=False) == {
        "displays": [{"target_id": "display:one"}], "windows": [],
    }
