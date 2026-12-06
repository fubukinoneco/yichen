"""Bounded Windows input control for an active vision-control target.

The public YiChen tools never accept native handles, filesystem paths, or
global desktop coordinates. Pointer coordinates are relative to the captured
frame and are mapped to the selected target only after the target and focus
fences have been revalidated.
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import platform
import sys
import threading
from collections.abc import Callable
from ctypes import wintypes
from typing import Any, Sequence

from .targets import (
    VisionCaptureTargetUnavailableError,
    _user32 as _target_user32,
    physical_screen_coordinates,
    read_display_target,
    read_window_bounds,
    read_window_client_bounds,
    read_window_process_id,
    resolve_capture_target,
)


MAX_FRAME_DIMENSION = 16_384
MAX_TEXT_LENGTH = 2_048
MAX_HOTKEY_KEYS = 4


class VisionInputControlError(RuntimeError):
    """Stable, user-safe vision-control input failure."""


class VisionInputRequestError(VisionInputControlError):
    """Raised when bounded tool arguments are invalid."""


class VisionInputSessionEndedError(VisionInputControlError):
    """Raised when the desktop closes or replaces the authorized session."""


class VisionInputTargetNotFocusedError(VisionInputControlError):
    """Raised when the bound target cannot safely receive input."""


class VisionInputTargetChangedError(VisionInputControlError):
    """The bound target remains valid, but pointer geometry is stale."""


class VisionInputExecutionError(VisionInputControlError):
    """Raised when Windows rejects an input operation."""

    def __init__(self, message: str, *, sent_inputs: int = 0) -> None:
        super().__init__(message)
        self.sent_inputs = sent_inputs


class VisionInputPartiallyExecutedError(VisionInputControlError):
    """An action stopped after input was inserted; it must not be replayed."""

    def __init__(self, *, cause: str, sent_inputs: int) -> None:
        super().__init__("vision_control.input_partially_executed")
        self.cause = cause
        self.sent_inputs = sent_inputs


_ULONG_PTR = wintypes.WPARAM


class _MouseInput(ctypes.Structure):
    _fields_ = [
        ("dx", wintypes.LONG),
        ("dy", wintypes.LONG),
        ("mouseData", wintypes.DWORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", _ULONG_PTR),
    ]


class _KeyboardInput(ctypes.Structure):
    _fields_ = [
        ("wVk", wintypes.WORD),
        ("wScan", wintypes.WORD),
        ("dwFlags", wintypes.DWORD),
        ("time", wintypes.DWORD),
        ("dwExtraInfo", _ULONG_PTR),
    ]


class _InputUnion(ctypes.Union):
    _fields_ = [("mi", _MouseInput), ("ki", _KeyboardInput)]


class _Input(ctypes.Structure):
    _anonymous_ = ("payload",)
    _fields_ = [("type", wintypes.DWORD), ("payload", _InputUnion)]


INPUT_MOUSE = 0
INPUT_KEYBOARD = 1
MOUSEEVENTF_MOVE = 0x0001
MOUSEEVENTF_LEFTDOWN = 0x0002
MOUSEEVENTF_LEFTUP = 0x0004
MOUSEEVENTF_RIGHTDOWN = 0x0008
MOUSEEVENTF_RIGHTUP = 0x0010
MOUSEEVENTF_MIDDLEDOWN = 0x0020
MOUSEEVENTF_MIDDLEUP = 0x0040
MOUSEEVENTF_WHEEL = 0x0800
MOUSEEVENTF_VIRTUALDESK = 0x4000
MOUSEEVENTF_ABSOLUTE = 0x8000
KEYEVENTF_KEYUP = 0x0002
KEYEVENTF_UNICODE = 0x0004
WHEEL_DELTA = 120
SM_XVIRTUALSCREEN = 76
SM_YVIRTUALSCREEN = 77
SM_CXVIRTUALSCREEN = 78
SM_CYVIRTUALSCREEN = 79


BUTTON_FLAGS = {
    "left": (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
    "right": (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
    "middle": (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
}

KEY_CODES: dict[str, int] = {
    "backspace": 0x08,
    "tab": 0x09,
    "enter": 0x0D,
    "shift": 0x10,
    "ctrl": 0x11,
    "alt": 0x12,
    "escape": 0x1B,
    "space": 0x20,
    "page_up": 0x21,
    "page_down": 0x22,
    "end": 0x23,
    "home": 0x24,
    "arrow_left": 0x25,
    "arrow_up": 0x26,
    "arrow_right": 0x27,
    "arrow_down": 0x28,
    "delete": 0x2E,
    "win": 0x5B,
}
KEY_CODES.update({chr(code).lower(): code for code in range(ord("A"), ord("Z") + 1)})
KEY_CODES.update({chr(code): code for code in range(ord("0"), ord("9") + 1)})
KEY_CODES.update({f"f{index}": 0x6F + index for index in range(1, 13)})


def _user32() -> Any:
    if platform.system() != "Windows":
        raise VisionInputExecutionError("vision_control.input_platform_unsupported")
    user32 = _target_user32()
    user32.GetForegroundWindow.argtypes = []
    user32.GetForegroundWindow.restype = wintypes.HWND
    user32.SetForegroundWindow.argtypes = [wintypes.HWND]
    user32.SetForegroundWindow.restype = wintypes.BOOL
    user32.GetSystemMetrics.argtypes = [ctypes.c_int]
    user32.GetSystemMetrics.restype = ctypes.c_int
    user32.SendInput.argtypes = [wintypes.UINT, ctypes.POINTER(_Input), ctypes.c_int]
    user32.SendInput.restype = wintypes.UINT
    return user32


def _validate_object(arguments: Any, allowed: set[str], required: set[str]) -> dict[str, Any]:
    if not isinstance(arguments, dict) or set(arguments) - allowed or not required <= set(arguments):
        raise VisionInputRequestError("vision_control.input_request_invalid")
    return arguments


def _bounded_int(value: Any, minimum: int, maximum: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or not minimum <= value <= maximum:
        raise VisionInputRequestError("vision_control.input_request_invalid")
    return value


def _relative_point(arguments: dict[str, Any], bounds: dict[str, int]) -> tuple[int, int]:
    frame_width = _bounded_int(arguments.get("frame_width"), 1, MAX_FRAME_DIMENSION)
    frame_height = _bounded_int(arguments.get("frame_height"), 1, MAX_FRAME_DIMENSION)
    x = _bounded_int(arguments.get("x"), 0, MAX_FRAME_DIMENSION)
    y = _bounded_int(arguments.get("y"), 0, MAX_FRAME_DIMENSION)
    if x >= frame_width or y >= frame_height:
        raise VisionInputRequestError("vision_control.input_request_invalid")
    width = int(bounds["width"])
    height = int(bounds["height"])
    if width <= 0 or height <= 0:
        raise VisionCaptureTargetUnavailableError("vision_control.capture_target_unavailable")
    mapped_x = int(bounds["x"]) + (x * max(width - 1, 0) // max(frame_width - 1, 1))
    mapped_y = int(bounds["y"]) + (y * max(height - 1, 0) // max(frame_height - 1, 1))
    if not (
        int(bounds["x"]) <= mapped_x < int(bounds["x"]) + width
        and int(bounds["y"]) <= mapped_y < int(bounds["y"]) + height
    ):
        raise VisionInputRequestError("vision_control.input_request_invalid")
    return mapped_x, mapped_y


def _foreground_window(user32: Any) -> int:
    handle = int(user32.GetForegroundWindow() or 0)
    if handle == 0 or not user32.IsWindow(handle) or user32.IsIconic(handle):
        raise VisionInputTargetNotFocusedError("vision_control.target_not_focused")
    return handle


def _rect_for_window(user32: Any, handle: int) -> dict[str, int]:
    try:
        return read_window_bounds(handle, user32)
    except VisionCaptureTargetUnavailableError as error:
        raise VisionInputTargetNotFocusedError("vision_control.target_not_focused") from error


def _mostly_inside(inner: dict[str, int], outer: dict[str, int]) -> bool:
    inner_area = inner["width"] * inner["height"]
    if inner_area <= 0:
        return False
    left = max(inner["x"], outer["x"])
    top = max(inner["y"], outer["y"])
    right = min(inner["x"] + inner["width"], outer["x"] + outer["width"])
    bottom = min(inner["y"] + inner["height"], outer["y"] + outer["height"])
    intersection = max(0, right - left) * max(0, bottom - top)
    return intersection * 2 >= inner_area


def _validate_focus(target: dict[str, Any], user32: Any) -> int:
    foreground = _foreground_window(user32)
    if target["kind"] == "window":
        if foreground != int(target["native_handle"]):
            raise VisionInputTargetNotFocusedError("vision_control.target_not_focused")
    elif not _mostly_inside(_rect_for_window(user32, foreground), target["bounds"]):
        raise VisionInputTargetNotFocusedError("vision_control.target_not_focused")
    return foreground


def _validate_target(
    target: dict[str, Any], user32: Any, *, pointer: bool,
    client_bounds: dict[str, int] | None = None,
) -> None:
    if target["kind"] == "window":
        handle = int(target["native_handle"])
        if read_window_process_id(handle, user32) != int(target["process_id"]):
            raise VisionCaptureTargetUnavailableError("vision_control.capture_target_unavailable")
        if pointer or client_bounds is not None:
            if read_window_bounds(handle, user32) != target["bounds"]:
                raise VisionInputTargetChangedError("vision_control.capture_target_changed")
        if client_bounds is not None:
            try:
                current_client_bounds = read_window_client_bounds(handle, user32)
            except VisionCaptureTargetUnavailableError as error:
                raise VisionInputTargetChangedError(
                    "vision_control.capture_target_changed"
                ) from error
            if current_client_bounds != client_bounds:
                raise VisionInputTargetChangedError("vision_control.capture_target_changed")
    else:
        current = read_display_target(int(target["native_handle"]), user32)
        if current["target_id"] != target["target_id"]:
            raise VisionCaptureTargetUnavailableError("vision_control.capture_target_unavailable")
        if current["bounds"] != target["bounds"]:
            raise VisionInputTargetChangedError("vision_control.capture_target_changed")


def _prepare_entry_focus(target: dict[str, Any], user32: Any) -> None:
    if target["kind"] != "window":
        return
    try:
        _validate_focus(target, user32)
    except VisionInputTargetNotFocusedError:
        # Only the already-bound window may be raised, once at action entry.
        if not user32.SetForegroundWindow(int(target["native_handle"])):
            raise VisionInputTargetNotFocusedError("vision_control.target_not_focused")
        _validate_focus(target, user32)


def _send_inputs(user32: Any, inputs: Sequence[_Input]) -> None:
    if not inputs:
        return
    buffer = (_Input * len(inputs))(*inputs)
    sent = int(user32.SendInput(len(inputs), buffer, ctypes.sizeof(_Input)))
    if sent != len(inputs):
        raise VisionInputExecutionError(
            "vision_control.input_execution_failed",
            sent_inputs=max(0, min(sent, len(inputs))),
        )


def _mouse_input(flags: int, *, data: int = 0, dx: int = 0, dy: int = 0) -> _Input:
    return _Input(
        type=INPUT_MOUSE,
        payload=_InputUnion(
            mi=_MouseInput(
                dx=dx,
                dy=dy,
                mouseData=ctypes.c_ulong(data).value,
                dwFlags=flags,
                time=0,
                dwExtraInfo=0,
            )
        ),
    )


def _keyboard_input(key_code: int, *, key_up: bool = False) -> _Input:
    return _Input(
        type=INPUT_KEYBOARD,
        payload=_InputUnion(
            ki=_KeyboardInput(
                wVk=key_code,
                wScan=0,
                dwFlags=KEYEVENTF_KEYUP if key_up else 0,
                time=0,
                dwExtraInfo=0,
            )
        ),
    )


def _unicode_input(code_unit: int, *, key_up: bool = False) -> _Input:
    return _Input(
        type=INPUT_KEYBOARD,
        payload=_InputUnion(
            ki=_KeyboardInput(
                wVk=0,
                wScan=code_unit,
                dwFlags=KEYEVENTF_UNICODE | (KEYEVENTF_KEYUP if key_up else 0),
                time=0,
                dwExtraInfo=0,
            )
        ),
    )


def _absolute_point(user32: Any, point: tuple[int, int]) -> tuple[int, int]:
    origin_x = int(user32.GetSystemMetrics(SM_XVIRTUALSCREEN))
    origin_y = int(user32.GetSystemMetrics(SM_YVIRTUALSCREEN))
    width = int(user32.GetSystemMetrics(SM_CXVIRTUALSCREEN))
    height = int(user32.GetSystemMetrics(SM_CYVIRTUALSCREEN))
    if width <= 1 or height <= 1:
        raise VisionInputExecutionError("vision_control.input_execution_failed")
    x, y = point
    if not (origin_x <= x < origin_x + width and origin_y <= y < origin_y + height):
        raise VisionInputRequestError("vision_control.input_request_invalid")
    return (
        (x - origin_x) * 65_535 // (width - 1),
        (y - origin_y) * 65_535 // (height - 1),
    )


def _move_pointer(user32: Any, point: tuple[int, int]) -> None:
    absolute_x, absolute_y = _absolute_point(user32, point)
    _send_inputs(
        user32,
        [
            _mouse_input(
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                dx=absolute_x,
                dy=absolute_y,
            )
        ],
    )


@physical_screen_coordinates()
def execute_input_control(
    target_kind: str,
    target_id: str,
    operation: str,
    arguments: Any,
    *,
    expected_target: dict[str, Any] | None = None,
    cancelled: Callable[[], bool] | None = None,
) -> dict[str, Any]:
    """Revalidate the selected target and execute one bounded operation."""

    if (
        target_kind not in {"display", "window"}
        or not isinstance(target_id, str)
        or not target_id
        or operation not in {"pointer_click", "pointer_move", "scroll", "text_input", "hotkey"}
    ):
        raise VisionInputRequestError("vision_control.input_request_invalid")

    pointer = operation in {"pointer_click", "pointer_move", "scroll"}
    click_batches: list[list[_Input]] = []
    text_batches: list[list[_Input]] = []
    codes: list[int] = []
    cleanup_inputs: list[_Input] = []
    if operation in {"pointer_click", "pointer_move", "scroll"}:
        required = {"x", "y", "frame_width", "frame_height"}
        allowed = set(required)
        if operation == "pointer_click":
            allowed |= {"button", "clicks"}
        elif operation == "scroll":
            allowed.add("delta")
        parsed = _validate_object(arguments, allowed, required)
        if operation == "pointer_click":
            button = parsed.get("button", "left")
            clicks = _bounded_int(parsed.get("clicks", 1), 1, 2)
            if not isinstance(button, str) or button not in BUTTON_FLAGS:
                raise VisionInputRequestError("vision_control.input_request_invalid")
            down, up = BUTTON_FLAGS[button]
            click_batches = [[_mouse_input(down), _mouse_input(up)] for _ in range(clicks)]
        elif operation == "scroll":
            delta = _bounded_int(parsed.get("delta"), -20, 20)
            if delta == 0:
                raise VisionInputRequestError("vision_control.input_request_invalid")
    elif operation == "text_input":
        parsed = _validate_object(arguments, {"text"}, {"text"})
        text = parsed["text"]
        if (
            not isinstance(text, str)
            or not text
            or len(text) > MAX_TEXT_LENGTH
            or any(character in "\x00\r\n" for character in text)
        ):
            raise VisionInputRequestError("vision_control.input_request_invalid")
        try:
            text.encode("utf-16-le", errors="strict")
        except UnicodeEncodeError as error:
            raise VisionInputRequestError(
                "vision_control.input_request_invalid"
            ) from error
        for character in text:
            encoded_character = character.encode("utf-16-le")
            code_units = [
                int.from_bytes(encoded_character[index : index + 2], "little")
                for index in range(0, len(encoded_character), 2)
            ]
            text_batches.append([
                entry
                for code_unit in code_units
                for entry in (_unicode_input(code_unit), _unicode_input(code_unit, key_up=True))
            ])
    elif operation == "hotkey":
        parsed = _validate_object(arguments, {"keys"}, {"keys"})
        keys = parsed["keys"]
        if (
            not isinstance(keys, list)
            or not 1 <= len(keys) <= MAX_HOTKEY_KEYS
            or not all(isinstance(key, str) and key in KEY_CODES for key in keys)
            or len(set(keys)) != len(keys)
        ):
            raise VisionInputRequestError("vision_control.input_request_invalid")
        codes = [KEY_CODES[key] for key in keys]

    def check_session() -> None:
        if cancelled is not None and cancelled():
            raise VisionInputSessionEndedError("vision_control.session_ended")

    check_session()
    target = resolve_capture_target(target_kind, target_id)
    client_bounds = None
    if expected_target is not None:
        if not isinstance(expected_target, dict):
            raise VisionInputRequestError("vision_control.input_request_invalid")
        for key in ("kind", "target_id", "native_handle", "bounds"):
            if key not in expected_target or expected_target[key] != target.get(key):
                raise VisionInputTargetChangedError("vision_control.capture_target_changed")
        if target_kind == "window" and expected_target.get("process_id") != target.get("process_id"):
            raise VisionInputTargetChangedError("vision_control.capture_target_changed")
        geometry = expected_target.get("frame_geometry")
        if (
            target_kind == "window"
            and isinstance(geometry, dict)
            and geometry.get("kind") == "client"
            and set(geometry) == {"kind", "bounds"}
            and isinstance(geometry["bounds"], dict)
            and set(geometry["bounds"]) == {"x", "y", "width", "height"}
            and all(type(value) is int for value in geometry["bounds"].values())
        ):
            client_bounds = geometry["bounds"]
        elif geometry != {"kind": "bounds"}:
            raise VisionInputTargetChangedError("vision_control.capture_target_changed")
    elif pointer and target_kind == "window":
        # A window alone cannot identify whether a point was chosen on a client or outer frame.
        raise VisionInputTargetChangedError("vision_control.capture_target_changed")
    if pointer:
        point = _relative_point(parsed, client_bounds if client_bounds is not None else target["bounds"])
    user32 = _user32()
    _validate_target(target, user32, pointer=pointer, client_bounds=client_bounds)
    if pointer:
        _absolute_point(user32, point)
    check_session()
    _prepare_entry_focus(target, user32)
    sent_inputs = 0
    keyboard_foreground: int | None = None

    def fence() -> None:
        nonlocal keyboard_foreground
        check_session()
        _validate_target(
            target, user32, pointer=pointer, client_bounds=client_bounds if pointer else None,
        )
        if target["kind"] == "window" or not pointer:
            foreground = _validate_focus(target, user32)
            if target["kind"] == "display" and not pointer:
                if keyboard_foreground is not None and foreground != keyboard_foreground:
                    raise VisionInputTargetNotFocusedError("vision_control.target_not_focused")
                keyboard_foreground = foreground

    def send(batch: Sequence[_Input]) -> None:
        nonlocal sent_inputs
        try:
            _send_inputs(user32, batch)
        except VisionInputExecutionError as error:
            sent_inputs += error.sent_inputs
            raise
        sent_inputs += len(batch)

    try:
        if pointer:
            fence()
            try:
                _move_pointer(user32, point)
            except VisionInputExecutionError as error:
                sent_inputs += error.sent_inputs
                raise
            sent_inputs += 1
            for batch in click_batches:
                fence()
                try:
                    send(batch)
                except VisionInputExecutionError as error:
                    if error.sent_inputs == 1:
                        cleanup_inputs = [batch[1]]
                    raise
            if operation == "scroll":
                fence()
                send([_mouse_input(MOUSEEVENTF_WHEEL, data=delta * WHEEL_DELTA)])
        elif operation == "text_input":
            for batch in text_batches:
                fence()
                try:
                    send(batch)
                except VisionInputExecutionError as error:
                    if error.sent_inputs % 2:
                        cleanup_inputs = [batch[error.sent_inputs]]
                    raise
        else:
            for code in codes:
                fence()
                send([_keyboard_input(code)])
                cleanup_inputs.insert(0, _keyboard_input(code, key_up=True))
            fence()
            try:
                send(cleanup_inputs)
            except VisionInputExecutionError as error:
                cleanup_inputs = cleanup_inputs[error.sent_inputs:]
                raise
            cleanup_inputs = []
    except (VisionInputControlError, VisionCaptureTargetUnavailableError) as error:
        # Release only inputs this action actually pressed; never replay or refocus.
        if cleanup_inputs:
            try:
                _send_inputs(user32, cleanup_inputs)
            except VisionInputExecutionError:
                pass
        if sent_inputs:
            raise VisionInputPartiallyExecutedError(
                cause=str(error), sent_inputs=sent_inputs
            ) from error
        raise

    return {
        "ok": True,
        "operation": operation,
        "target_kind": target_kind,
        "executed_input_events": sent_inputs,
    }


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="bounded vision-control input")
    parser.add_argument("--target-kind", required=True, choices=("display", "window"))
    parser.add_argument("--target-id", required=True)
    parser.add_argument(
        "--operation",
        required=True,
        choices=("pointer_click", "pointer_move", "scroll", "text_input", "hotkey"),
    )
    parser.add_argument("--arguments-json", required=True)
    parser.add_argument("--expected-target-json")
    parser.add_argument("--session-guard-stdin", action="store_true")
    args = parser.parse_args(argv)
    try:
        arguments = json.loads(args.arguments_json)
        expected_target = (
            json.loads(args.expected_target_json)
            if args.expected_target_json is not None
            else None
        )
        if args.expected_target_json is not None and not isinstance(expected_target, dict):
            raise VisionInputRequestError("vision_control.input_request_invalid")
        cancelled = threading.Event()
        if args.session_guard_stdin:
            def watch_session() -> None:
                try:
                    # Use the raw descriptor, so shutdown never waits for a
                    # daemon thread holding Python's buffered stdin lock.
                    os.read(sys.stdin.fileno(), 1)
                except (OSError, ValueError, AttributeError):
                    pass
                finally:
                    cancelled.set()

            threading.Thread(target=watch_session, daemon=True).start()
        result = execute_input_control(
            args.target_kind, args.target_id, args.operation, arguments,
            **({"expected_target": expected_target} if expected_target is not None else {}),
            **({"cancelled": cancelled.is_set} if args.session_guard_stdin else {}),
        )
    except json.JSONDecodeError:
        print(json.dumps({"ok": False, "error": "vision_control.input_request_invalid"}))
        return 4
    except VisionInputPartiallyExecutedError as error:
        print(json.dumps({
            "ok": False,
            "operation": args.operation,
            "target_kind": args.target_kind,
            "status": "partially_executed",
            "error": str(error),
            "cause": error.cause,
            "executed_input_events": error.sent_inputs,
        }))
        return 8
    except VisionCaptureTargetUnavailableError as error:
        print(json.dumps({"ok": False, "error": str(error)}))
        return 5
    except VisionInputTargetNotFocusedError as error:
        print(json.dumps({"ok": False, "error": str(error)}))
        return 6
    except VisionInputTargetChangedError as error:
        print(json.dumps({"ok": False, "error": str(error)}))
        return 9
    except VisionInputSessionEndedError as error:
        print(json.dumps({"ok": False, "error": str(error)}))
        return 10
    except VisionInputRequestError as error:
        print(json.dumps({"ok": False, "error": str(error)}))
        return 4
    except VisionInputControlError as error:
        print(json.dumps({"ok": False, "error": str(error)}))
        return 7
    print(json.dumps(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())
