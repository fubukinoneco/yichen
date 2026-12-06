from __future__ import annotations

import ctypes
import json
from copy import deepcopy
from typing import Any, Callable

import pytest

from core.beichen_hub.tools.vision_control import input_control


POINT = {"x": 10, "y": 20, "frame_width": 100, "frame_height": 80}


class FakeUser32:
    def __init__(self) -> None:
        self.foreground = 100
        self.focus_result = True
        self.apply_focus = True
        self.focus_attempts: list[int] = []
        self.windows = {100: 200, 300: 400}
        self.bounds = {"x": 0, "y": 0, "width": 1000, "height": 800}
        self.client_bounds = {"x": 8, "y": 32, "width": 984, "height": 760}
        self.batches: list[list[dict[str, int]]] = []
        self.after_send: Callable[[FakeUser32], None] | None = None
        self.send_counts: dict[int, int] = {}

    def GetForegroundWindow(self) -> int:
        return self.foreground

    def SetForegroundWindow(self, handle: int) -> bool:
        self.focus_attempts.append(handle)
        if self.focus_result and self.apply_focus:
            self.foreground = handle
        return self.focus_result

    def IsWindow(self, handle: int) -> bool:
        return handle in self.windows

    def IsWindowVisible(self, handle: int) -> bool:
        return self.IsWindow(handle)

    def IsIconic(self, _handle: int) -> bool:
        return False

    def GetWindowThreadProcessId(self, handle: int, output: Any) -> int:
        ctypes.cast(output, ctypes.POINTER(input_control.wintypes.DWORD))[0] = self.windows.get(handle, 0)
        return 1 if self.IsWindow(handle) else 0

    def GetWindowRect(self, handle: int, output: Any) -> bool:
        rect = ctypes.cast(output, ctypes.POINTER(input_control.wintypes.RECT)).contents
        rect.left = self.bounds["x"]
        rect.top = self.bounds["y"]
        rect.right = rect.left + self.bounds["width"]
        rect.bottom = rect.top + self.bounds["height"]
        return self.IsWindow(handle)

    def GetClientRect(self, handle: int, output: Any) -> bool:
        rect = ctypes.cast(output, ctypes.POINTER(input_control.wintypes.RECT)).contents
        rect.right = self.client_bounds["width"]
        rect.bottom = self.client_bounds["height"]
        return self.IsWindow(handle)

    def ClientToScreen(self, handle: int, output: Any) -> bool:
        point = ctypes.cast(output, ctypes.POINTER(input_control.wintypes.POINT)).contents
        point.x += self.client_bounds["x"]
        point.y += self.client_bounds["y"]
        return self.IsWindow(handle)

    def GetSystemMetrics(self, metric: int) -> int:
        return {
            input_control.SM_XVIRTUALSCREEN: 0,
            input_control.SM_YVIRTUALSCREEN: 0,
            input_control.SM_CXVIRTUALSCREEN: 2000,
            input_control.SM_CYVIRTUALSCREEN: 1200,
        }[metric]

    def SendInput(self, count: int, buffer: Any, _size: int) -> int:
        self.batches.append([
            {
                "type": int(buffer[index].type),
                "flags": int(buffer[index].mi.dwFlags if buffer[index].type == input_control.INPUT_MOUSE else buffer[index].ki.dwFlags),
                "key": int(buffer[index].ki.wVk),
                "scan": int(buffer[index].ki.wScan),
            }
            for index in range(count)
        ])
        result = self.send_counts.get(len(self.batches), count)
        if self.after_send is not None:
            self.after_send(self)
        return result


@pytest.fixture
def runtime(monkeypatch: pytest.MonkeyPatch):
    user32 = FakeUser32()
    target = {
        "kind": "window",
        "target_id": "window:0000000000000064:200",
        "native_handle": 100,
        "process_id": 200,
        "bounds": dict(user32.bounds),
    }
    resolutions: list[tuple[str, str]] = []

    def resolve(kind: str, target_id: str):
        resolutions.append((kind, target_id))
        return target

    monkeypatch.setattr(input_control, "_user32", lambda: user32)
    monkeypatch.setattr(input_control, "resolve_capture_target", resolve)
    monkeypatch.setattr(input_control, "read_display_target", lambda *_args: target)
    return user32, target, resolutions


def snapshot_of(target, client_bounds=None):
    geometry = {"kind": "bounds"} if client_bounds is None else {
        "kind": "client", "bounds": client_bounds,
    }
    return deepcopy({**target, "frame_geometry": geometry})


def execute(runtime, operation: str, arguments: dict[str, Any], *, snapshot=None):
    _user32, target, _resolutions = runtime
    return input_control.execute_input_control(
        target["kind"], target["target_id"], operation, arguments,
        expected_target=snapshot_of(target) if snapshot is None else snapshot,
    )


def mouse_flags(user32: FakeUser32) -> list[list[int]]:
    return [[event["flags"] for event in batch] for batch in user32.batches]


def test_bound_window_gets_one_entry_foreground_attempt(runtime) -> None:
    user32, _target, _resolutions = runtime
    user32.foreground = 300

    assert execute(runtime, "pointer_click", POINT)["ok"] is True
    assert user32.focus_attempts == [100]
    assert mouse_flags(user32)[1:] == [[input_control.MOUSEEVENTF_LEFTDOWN, input_control.MOUSEEVENTF_LEFTUP]]


@pytest.mark.parametrize("refused", [True, False], ids=["os-refused", "foreground-still-wrong"])
def test_entry_focus_failure_sends_no_input(runtime, refused: bool) -> None:
    user32, _target, _resolutions = runtime
    user32.foreground = 300
    user32.focus_result = not refused
    user32.apply_focus = False

    with pytest.raises(input_control.VisionInputTargetNotFocusedError):
        execute(runtime, "pointer_click", POINT)
    assert user32.focus_attempts == [100]
    assert user32.batches == []


@pytest.mark.parametrize(
    ("operation", "arguments"),
    [
        ("pointer_click", {**POINT, "button": "unknown"}),
        ("pointer_click", {**POINT, "button": []}),
        ("pointer_click", {**POINT, "clicks": 3}),
        ("pointer_click", {**POINT, "x": True}),
        ("scroll", {**POINT, "delta": 0}),
        ("text_input", {"text": "\ud800"}),
        ("hotkey", {"keys": ["ctrl", "ctrl"]}),
        ("pointer_move", {**POINT, "native_handle": 300}),
    ],
)
def test_invalid_request_does_not_move_or_focus(runtime, operation, arguments) -> None:
    user32, _target, _resolutions = runtime
    user32.foreground = 300
    with pytest.raises(input_control.VisionInputRequestError):
        execute(runtime, operation, arguments)
    assert user32.batches == []
    assert user32.focus_attempts == []


@pytest.mark.parametrize("point", [(-1, 20), (2000, 20), (20, -1), (20, 1200)])
def test_pointer_outside_virtual_desktop_is_rejected_not_clamped(point) -> None:
    user32 = FakeUser32()
    with pytest.raises(input_control.VisionInputRequestError):
        input_control._move_pointer(user32, point)
    assert user32.batches == []


def test_offscreen_window_point_is_rejected_before_foreground_attempt(runtime) -> None:
    user32, target, _resolutions = runtime
    user32.bounds["x"] = -100
    target["bounds"] = dict(user32.bounds)
    user32.foreground = 300
    with pytest.raises(input_control.VisionInputRequestError):
        execute(runtime, "pointer_click", {**POINT, "x": 0})
    assert user32.batches == []
    assert user32.focus_attempts == []


def test_focus_change_after_move_stops_before_click(runtime) -> None:
    user32, _target, _resolutions = runtime
    user32.after_send = lambda api: setattr(api, "foreground", 300)

    with pytest.raises(input_control.VisionInputPartiallyExecutedError) as error:
        execute(runtime, "pointer_click", {**POINT, "clicks": 2})
    assert error.value.cause == "vision_control.target_not_focused"
    assert error.value.sent_inputs == 1
    assert len(user32.batches) == 1
    assert user32.focus_attempts == []


def test_double_click_rechecks_before_second_click(runtime) -> None:
    user32, _target, _resolutions = runtime

    def lose_after_first_click(api: FakeUser32) -> None:
        if len(api.batches) == 2:
            api.foreground = 300

    user32.after_send = lose_after_first_click
    with pytest.raises(input_control.VisionInputPartiallyExecutedError) as error:
        execute(runtime, "pointer_click", {**POINT, "clicks": 2})
    assert error.value.sent_inputs == 3
    assert mouse_flags(user32)[1:] == [[input_control.MOUSEEVENTF_LEFTDOWN, input_control.MOUSEEVENTF_LEFTUP]]
    assert user32.focus_attempts == []


@pytest.mark.parametrize("change", ["bounds", "pid", "closed"])
def test_bound_target_change_after_move_stops_before_click(runtime, change) -> None:
    user32, _target, _resolutions = runtime

    def change_target(api: FakeUser32) -> None:
        if change == "bounds":
            api.bounds["x"] += 10
        elif change == "pid":
            api.windows[100] = 999
        else:
            del api.windows[100]

    user32.after_send = change_target
    with pytest.raises(input_control.VisionInputPartiallyExecutedError) as error:
        execute(runtime, "pointer_click", POINT)
    assert error.value.cause == (
        "vision_control.capture_target_changed"
        if change == "bounds"
        else "vision_control.capture_target_unavailable"
    )
    assert error.value.sent_inputs == 1
    assert len(user32.batches) == 1
    assert user32.focus_attempts == []


def test_changed_geometry_before_input_returns_distinct_error(runtime, capsys) -> None:
    user32, target, _resolutions = runtime
    user32.bounds["x"] += 10
    code = input_control.main([
        "--target-kind", "window", "--target-id", target["target_id"],
        "--operation", "pointer_click", "--arguments-json", json.dumps(POINT),
        "--expected-target-json", json.dumps(snapshot_of(target)),
    ])
    assert code == 9
    assert json.loads(capsys.readouterr().out)["error"] == "vision_control.capture_target_changed"
    assert user32.batches == []
    assert user32.focus_attempts == []


@pytest.mark.parametrize("client", [True, False], ids=["client", "outer"])
@pytest.mark.parametrize("normalized", [True, False], ids=["normalized", "scaled-png"])
def test_window_pointer_uses_the_capture_backend_rectangle(runtime, monkeypatch, client, normalized) -> None:
    user32, target, _ = runtime
    sizes = {"frame_width": 1000, "frame_height": 1000} if normalized else {
        "frame_width": 100, "frame_height": 80,
    }
    arguments = {**sizes, "x": sizes["frame_width"] - 1, "y": sizes["frame_height"] - 1}
    snapshot = snapshot_of(target, user32.client_bounds if client else None)
    points = []
    move = input_control._move_pointer

    def record_move(api, point):
        points.append(point)
        move(api, point)

    monkeypatch.setattr(input_control, "_move_pointer", record_move)
    assert execute(runtime, "pointer_click", arguments, snapshot=snapshot)["ok"]
    assert points == ([(991, 791)] if client else [(999, 799)])
    assert len(user32.batches) == 2


@pytest.mark.parametrize("after_move", [True, False], ids=["partially-executed", "before-input"])
def test_client_frame_change_blocks_click_even_when_outer_window_is_unchanged(runtime, after_move) -> None:
    user32, target, _ = runtime
    snapshot = snapshot_of(target, user32.client_bounds)
    if after_move:
        def change_client(api):
            api.client_bounds["y"] += 10

        user32.after_send = change_client
        with pytest.raises(input_control.VisionInputPartiallyExecutedError) as error:
            execute(runtime, "pointer_click", POINT, snapshot=snapshot)
        assert error.value.cause == "vision_control.capture_target_changed"
        assert error.value.sent_inputs == 1
        assert len(user32.batches) == 1
    else:
        user32.foreground = 300
        user32.client_bounds["width"] -= 10
        with pytest.raises(input_control.VisionInputTargetChangedError):
            execute(runtime, "pointer_click", POINT, snapshot=snapshot)
        assert user32.batches == []
    assert user32.focus_attempts == []


@pytest.mark.parametrize("legacy", [True, False], ids=["legacy", "missing"])
def test_ambiguous_window_snapshot_cannot_map_a_pointer(runtime, legacy) -> None:
    user32, target, _ = runtime
    user32.foreground = 300
    with pytest.raises(input_control.VisionInputTargetChangedError):
        input_control.execute_input_control(
            "window", target["target_id"], "pointer_click", POINT,
            expected_target=deepcopy(target) if legacy else None,
        )
    assert user32.batches == []
    assert user32.focus_attempts == []


def test_scroll_rechecks_focus_after_pointer_move(runtime) -> None:
    user32, _target, _resolutions = runtime
    user32.after_send = lambda api: setattr(api, "foreground", 300)
    with pytest.raises(input_control.VisionInputPartiallyExecutedError):
        execute(runtime, "scroll", {**POINT, "delta": 1})
    assert len(user32.batches) == 1


def test_text_stops_between_characters_without_enumerating_windows(runtime) -> None:
    user32, _target, resolutions = runtime
    user32.after_send = lambda api: setattr(api, "foreground", 300)
    with pytest.raises(input_control.VisionInputPartiallyExecutedError) as error:
        execute(runtime, "text_input", {"text": "ab"})
    assert error.value.sent_inputs == 2
    assert len(user32.batches) == 1
    assert len(resolutions) == 1
    assert user32.focus_attempts == []


def test_non_bmp_character_is_not_split_between_focus_checks(runtime) -> None:
    user32, _target, resolutions = runtime
    assert execute(runtime, "text_input", {"text": "a\U0001f642b"})["ok"] is True
    assert [len(batch) for batch in user32.batches] == [2, 4, 2]
    assert len(resolutions) == 1


def test_hotkey_loss_releases_only_the_modifier_already_pressed(runtime) -> None:
    user32, _target, _resolutions = runtime
    user32.after_send = lambda api: setattr(api, "foreground", 300)
    with pytest.raises(input_control.VisionInputPartiallyExecutedError) as error:
        execute(runtime, "hotkey", {"keys": ["ctrl", "a"]})
    assert error.value.sent_inputs == 1
    assert [[(event["key"], event["flags"]) for event in batch] for batch in user32.batches] == [
        [(input_control.KEY_CODES["ctrl"], 0)],
        [(input_control.KEY_CODES["ctrl"], input_control.KEYEVENTF_KEYUP)],
    ]
    assert user32.focus_attempts == []


def test_partial_click_insertion_releases_only_pressed_button(runtime) -> None:
    user32, _target, _resolutions = runtime
    user32.send_counts[2] = 1
    with pytest.raises(input_control.VisionInputPartiallyExecutedError) as error:
        execute(runtime, "pointer_click", {**POINT, "clicks": 2})
    assert error.value.cause == "vision_control.input_execution_failed"
    assert error.value.sent_inputs == 2
    assert mouse_flags(user32)[1:] == [
        [input_control.MOUSEEVENTF_LEFTDOWN, input_control.MOUSEEVENTF_LEFTUP],
        [input_control.MOUSEEVENTF_LEFTUP],
    ]


def test_display_pointer_does_not_attempt_foreground(runtime, monkeypatch) -> None:
    user32, target, _resolutions = runtime
    target["kind"] = "display"
    target["target_id"] = "display:one"
    user32.foreground = 0
    monkeypatch.setattr(user32, "GetForegroundWindow", lambda: pytest.fail("display pointer must not inspect focus"))
    assert execute(runtime, "pointer_click", POINT)["ok"] is True
    assert user32.focus_attempts == []


def test_display_text_stops_on_same_display_foreground_change(runtime) -> None:
    user32, target, _resolutions = runtime
    target["kind"] = "display"
    target["target_id"] = "display:one"
    user32.after_send = lambda api: setattr(api, "foreground", 300)
    with pytest.raises(input_control.VisionInputPartiallyExecutedError) as error:
        execute(runtime, "text_input", {"text": "ab"})
    assert error.value.cause == "vision_control.target_not_focused"
    assert len(user32.batches) == 1
    assert user32.focus_attempts == []


def test_cli_returns_explicit_partial_status_without_input_content(runtime, capsys) -> None:
    user32, target, _resolutions = runtime
    user32.after_send = lambda api: setattr(api, "foreground", 300)
    code = input_control.main([
        "--target-kind", "window", "--target-id", target["target_id"],
        "--operation", "text_input", "--arguments-json", json.dumps({"text": "private text"}),
    ])
    assert code == 8
    assert json.loads(capsys.readouterr().out) == {
        "ok": False,
        "operation": "text_input",
        "target_kind": "window",
        "status": "partially_executed",
        "error": "vision_control.input_partially_executed",
        "cause": "vision_control.target_not_focused",
        "executed_input_events": 2,
    }


@pytest.mark.parametrize(("operation", "arguments"), [
    ("pointer_click", POINT), ("pointer_move", POINT),
    ("scroll", {**POINT, "delta": 1}),
    ("text_input", {"text": "a"}), ("hotkey", {"keys": ["ctrl", "a"]}),
])
@pytest.mark.parametrize("change", ["bounds", "process_id", "native_handle"])
def test_fresh_resolver_cannot_rebase_an_old_snapshot(runtime, operation, arguments, change) -> None:
    user32, current_target, resolutions = runtime
    snapshot = snapshot_of(current_target)
    if change == "bounds":
        current_target["bounds"]["x"] += 10
    else:
        current_target[change] += 1
    user32.foreground = 300
    with pytest.raises(input_control.VisionInputTargetChangedError):
        input_control.execute_input_control(
            current_target["kind"], current_target["target_id"], operation, arguments,
            expected_target=snapshot,
        )
    assert len(resolutions) == 1
    assert user32.batches == []
    assert user32.focus_attempts == []


def test_closed_session_before_entry_has_no_effect(runtime) -> None:
    user32, target, resolutions = runtime
    with pytest.raises(input_control.VisionInputSessionEndedError):
        input_control.execute_input_control(
            target["kind"], target["target_id"], "pointer_click", POINT,
            cancelled=lambda: True,
        )
    assert resolutions == []
    assert user32.batches == []
    assert user32.focus_attempts == []


def test_session_revocation_releases_held_modifier_without_retry(runtime) -> None:
    user32, target, _ = runtime
    with pytest.raises(input_control.VisionInputPartiallyExecutedError) as error:
        input_control.execute_input_control(
            target["kind"], target["target_id"], "hotkey", {"keys": ["ctrl", "a"]},
            cancelled=lambda: bool(user32.batches),
        )
    assert error.value.cause == "vision_control.session_ended"
    assert error.value.sent_inputs == 1
    assert [[(event["key"], event["flags"]) for event in batch] for batch in user32.batches] == [
        [(input_control.KEY_CODES["ctrl"], 0)],
        [(input_control.KEY_CODES["ctrl"], input_control.KEYEVENTF_KEYUP)],
    ]


def test_long_display_text_enumerates_target_once(runtime, monkeypatch) -> None:
    user32, target, resolutions = runtime
    target.update(kind="display", target_id="display:one")
    monitor_reads: list[int] = []
    def read_monitor(handle, _user32):
        monitor_reads.append(handle)
        return target
    monkeypatch.setattr(input_control, "read_display_target", read_monitor)
    result = execute(runtime, "text_input", {"text": "a" * 1024})
    assert len(resolutions) == 1
    assert len(monitor_reads) == 1025
    assert len(user32.batches) == 1024
    assert result["executed_input_events"] == 2048


def test_cli_parent_eof_ends_session_before_any_input(runtime, monkeypatch, capsys) -> None:
    class ImmediateWatcher:
        def __init__(self, *, target, daemon):
            assert daemon
            self.target = target

        def start(self):
            self.target()

    class InputPipe:
        def fileno(self):
            return 123

    user32, target, resolutions = runtime
    monkeypatch.setattr(input_control.threading, "Thread", ImmediateWatcher)
    monkeypatch.setattr(input_control.sys, "stdin", InputPipe())
    monkeypatch.setattr(input_control.os, "read", lambda _fd, _size: b"")
    code = input_control.main([
        "--target-kind", "window", "--target-id", target["target_id"],
        "--operation", "pointer_click", "--arguments-json", json.dumps(POINT),
        "--expected-target-json", json.dumps(snapshot_of(target)), "--session-guard-stdin",
    ])
    assert code == 10
    assert json.loads(capsys.readouterr().out)["error"] == "vision_control.session_ended"
    assert resolutions == []
    assert user32.batches == []
