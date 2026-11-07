"""Windows capture target enumeration for the vision-control module."""

from __future__ import annotations

import ctypes
import os
import platform
from ctypes import wintypes
from typing import Any


MAX_CAPTURE_WINDOWS = 256
MAX_WINDOW_TITLE_LENGTH = 512
MONITORINFOF_PRIMARY = 0x00000001


class VisionCaptureTargetUnavailableError(RuntimeError):
    """Raised when a selected display or window no longer exists."""


class _MonitorInfoExW(ctypes.Structure):
    _fields_ = [
        ("cbSize", wintypes.DWORD),
        ("rcMonitor", wintypes.RECT),
        ("rcWork", wintypes.RECT),
        ("dwFlags", wintypes.DWORD),
        ("szDevice", wintypes.WCHAR * 32),
    ]


def _user32() -> Any:
    if platform.system() != "Windows":
        raise VisionCaptureTargetUnavailableError(
            "vision_control.capture_platform_unsupported"
        )
    return ctypes.WinDLL("user32", use_last_error=True)


def _rect_payload(rect: wintypes.RECT) -> dict[str, int]:
    return {
        "x": int(rect.left),
        "y": int(rect.top),
        "width": int(rect.right - rect.left),
        "height": int(rect.bottom - rect.top),
    }


def read_display_target(native_handle: int, user32: Any) -> dict[str, Any]:
    """Revalidate one bound monitor without enumerating windows or monitors."""
    info = _MonitorInfoExW()
    info.cbSize = ctypes.sizeof(_MonitorInfoExW)
    if not user32.GetMonitorInfoW(wintypes.HMONITOR(native_handle), ctypes.byref(info)):
        raise VisionCaptureTargetUnavailableError("vision_control.capture_target_unavailable")
    bounds = _rect_payload(info.rcMonitor)
    if bounds["width"] <= 0 or bounds["height"] <= 0:
        raise VisionCaptureTargetUnavailableError("vision_control.capture_target_unavailable")
    return {
        "target_id": f"display:{str(info.szDevice).rstrip(chr(0))}",
        "native_handle": native_handle,
        "bounds": bounds,
    }


def _display_targets() -> list[dict[str, Any]]:
    if platform.system() != "Windows":
        return []
    user32 = _user32()
    targets: list[dict[str, Any]] = []
    monitor_callback = ctypes.WINFUNCTYPE(
        wintypes.BOOL,
        wintypes.HMONITOR,
        wintypes.HDC,
        ctypes.POINTER(wintypes.RECT),
        wintypes.LPARAM,
    )

    def collect(
        monitor: wintypes.HMONITOR,
        _device_context: wintypes.HDC,
        _rect: ctypes.POINTER(wintypes.RECT),
        _data: wintypes.LPARAM,
    ) -> bool:
        info = _MonitorInfoExW()
        info.cbSize = ctypes.sizeof(_MonitorInfoExW)
        if not user32.GetMonitorInfoW(monitor, ctypes.byref(info)):
            return True
        bounds = _rect_payload(info.rcMonitor)
        if bounds["width"] <= 0 or bounds["height"] <= 0:
            return True
        device_name = str(info.szDevice).rstrip("\x00")
        targets.append(
            {
                "kind": "display",
                "target_id": f"display:{device_name}",
                "label": device_name,
                "primary": bool(info.dwFlags & MONITORINFOF_PRIMARY),
                "bounds": bounds,
                "native_handle": int(monitor),
            }
        )
        return True

    callback = monitor_callback(collect)
    user32.EnumDisplayMonitors(None, None, callback, 0)
    targets.sort(
        key=lambda item: (
            not item["primary"],
            item["bounds"]["x"],
            item["bounds"]["y"],
        )
    )
    return targets


def _window_targets() -> list[dict[str, Any]]:
    if platform.system() != "Windows":
        return []
    user32 = _user32()
    targets: list[dict[str, Any]] = []
    current_pid = os.getpid()
    window_callback = ctypes.WINFUNCTYPE(
        wintypes.BOOL,
        wintypes.HWND,
        wintypes.LPARAM,
    )

    def collect(window: wintypes.HWND, _data: wintypes.LPARAM) -> bool:
        if len(targets) >= MAX_CAPTURE_WINDOWS:
            return False
        if not user32.IsWindowVisible(window) or user32.IsIconic(window):
            return True
        title_length = int(user32.GetWindowTextLengthW(window))
        if title_length <= 0:
            return True
        buffer_length = min(title_length + 1, MAX_WINDOW_TITLE_LENGTH + 1)
        buffer = ctypes.create_unicode_buffer(buffer_length)
        if user32.GetWindowTextW(window, buffer, buffer_length) <= 0:
            return True
        title = buffer.value.strip()
        if not title:
            return True
        rect = wintypes.RECT()
        if not user32.GetWindowRect(window, ctypes.byref(rect)):
            return True
        bounds = _rect_payload(rect)
        if bounds["width"] < 96 or bounds["height"] < 64:
            return True
        process_id = wintypes.DWORD()
        if user32.GetWindowThreadProcessId(window, ctypes.byref(process_id)) == 0:
            return True
        pid = int(process_id.value)
        if pid <= 0 or pid == current_pid:
            return True
        handle = int(window)
        targets.append(
            {
                "kind": "window",
                "target_id": f"window:{handle:016x}:{pid}",
                "label": title,
                "process_id": pid,
                "bounds": bounds,
                "native_handle": handle,
            }
        )
        return True

    callback = window_callback(collect)
    user32.EnumWindows(callback, 0)
    targets.sort(key=lambda item: item["label"].casefold())
    return targets


def enumerate_capture_targets(*, include_windows: bool = True) -> dict[str, list[dict[str, Any]]]:
    """Return bounded, serializable display and application-window targets."""

    def public(item: dict[str, Any]) -> dict[str, Any]:
        return {key: value for key, value in item.items() if key != "native_handle"}

    return {
        "displays": [public(item) for item in _display_targets()],
        "windows": [public(item) for item in _window_targets()] if include_windows else [],
    }


def resolve_capture_target(
    target_kind: str,
    target_id: str | None,
) -> dict[str, Any]:
    if target_kind == "display":
        targets = _display_targets()
        if target_id is None:
            target = next(
                (item for item in targets if item.get("primary") is True),
                targets[0] if targets else None,
            )
        else:
            target = next(
                (item for item in targets if item["target_id"] == target_id),
                None,
            )
    elif target_kind == "window" and target_id:
        target = next(
            (item for item in _window_targets() if item["target_id"] == target_id),
            None,
        )
    else:
        target = None
    if target is None:
        raise VisionCaptureTargetUnavailableError(
            "vision_control.capture_target_unavailable"
        )
    return target


def capture_target_available(target_kind: str, target_id: str | None) -> bool:
    try:
        resolve_capture_target(target_kind, target_id)
    except VisionCaptureTargetUnavailableError:
        return False
    return True
