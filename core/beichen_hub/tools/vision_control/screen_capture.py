"""Capture the desktop-selected display or window as a bounded PNG."""

from __future__ import annotations

import ctypes
import io
import platform
import time
from ctypes import wintypes
from typing import Any

from .targets import (
    VisionCaptureTargetUnavailableError,
    _user32 as _target_user32,
    physical_screen_coordinates,
    read_window_bounds,
    read_window_client_bounds,
    read_window_process_id,
    resolve_capture_target,
)

MODULE_PLATFORM = platform.system()
SUPPORTED = MODULE_PLATFORM == "Windows"

DEFAULT_PNG_TARGET = (1280, 720)
RESOLUTION_TARGETS = {
    "720p": (1280, 720),
    "1080p": (1920, 1080),
    "2k": (2560, 1440),
    "4k": (3840, 2160),
}
DEFAULT_RESOLUTION = "720p"
BLACK_FRAME_SAMPLE_SIZE = (128, 128)
BLACK_FRAME_PIXEL_MAX = 8
BLACK_FRAME_DARK_RATIO = 0.995
BLACK_FRAME_MEAN_MAX = 3.0
MAX_WINDOW_CAPTURE_PIXELS = 32 * 1024 * 1024
FIREFOX_WINDOW_CLASS = "MozillaWindowClass"
MONITOR_DEFAULTTONULL = 0
DWMWA_CLOAKED = 14
WDA_NONE = 0
PW_RENDERFULLCONTENT = 0x00000002
DIB_RGB_COLORS = 0
BI_RGB = 0
HGDI_ERROR = ctypes.c_void_p(-1).value

try:
    from PIL import Image, ImageGrab  # type: ignore
except Exception:  # pragma: no cover - optional runtime dependency
    Image = None  # type: ignore
    ImageGrab = None  # type: ignore


class VisionCaptureUnavailableError(RuntimeError):
    """Raised when the module cannot take a screenshot on this host."""


class _BitmapInfoHeader(ctypes.Structure):
    _fields_ = [
        ("biSize", wintypes.DWORD),
        ("biWidth", wintypes.LONG),
        ("biHeight", wintypes.LONG),
        ("biPlanes", wintypes.WORD),
        ("biBitCount", wintypes.WORD),
        ("biCompression", wintypes.DWORD),
        ("biSizeImage", wintypes.DWORD),
        ("biXPelsPerMeter", wintypes.LONG),
        ("biYPelsPerMeter", wintypes.LONG),
        ("biClrUsed", wintypes.DWORD),
        ("biClrImportant", wintypes.DWORD),
    ]


class _BitmapInfo(ctypes.Structure):
    _fields_ = [
        ("bmiHeader", _BitmapInfoHeader),
        ("bmiColors", wintypes.DWORD * 3),
    ]


def available() -> bool:
    return SUPPORTED and Image is not None and ImageGrab is not None


def _fit_size(size: tuple[int, int], target: tuple[int, int]) -> tuple[int, int]:
    tw, th = target
    ow, oh = size
    if ow <= 0 or oh <= 0:
        return size
    scale = min(tw / ow, th / oh, 1.0)
    if scale >= 1.0:
        return size
    return (max(1, round(ow * scale)), max(1, round(oh * scale)))


def _resize_scale(image: Any, target: tuple[int, int]) -> Any:
    size = _fit_size(image.size, target)
    return image if size == image.size else image.resize(size, Image.LANCZOS)


def _resolve_target(resolution: str) -> tuple[int, int]:
    if resolution not in RESOLUTION_TARGETS:
        return DEFAULT_PNG_TARGET
    return RESOLUTION_TARGETS[resolution]


def _is_pathological_black_frame(image: Any) -> bool:
    """Detect the near-zero native-window frames returned by broken backends."""
    size = _fit_size(image.size, BLACK_FRAME_SAMPLE_SIZE)
    sample = image if size == image.size else image.resize(size, Image.BILINEAR, reducing_gap=2.0)
    try:
        with sample.convert("L") as luminance:
            histogram = luminance.histogram()
        total = sum(histogram)
        if total <= 0:
            return False
        dark = sum(histogram[: BLACK_FRAME_PIXEL_MAX + 1])
        mean = sum(value * count for value, count in enumerate(histogram)) / total
        return dark / total >= BLACK_FRAME_DARK_RATIO and mean <= BLACK_FRAME_MEAN_MAX
    finally:
        if sample is not image:
            sample.close()


def _window_class_name(native_handle: int, user32: Any) -> str | None:
    try:
        get_class_name = user32.GetClassNameW
        buffer = ctypes.create_unicode_buffer(256)
        if get_class_name(native_handle, buffer, len(buffer)) <= 0:
            return None
        return buffer.value or None
    except (AttributeError, OSError, TypeError, ValueError):
        return None


def _load_dwm_window_attribute() -> Any:
    read_attribute = ctypes.WinDLL("dwmapi").DwmGetWindowAttribute
    read_attribute.argtypes = [wintypes.HWND, wintypes.DWORD, ctypes.c_void_p, wintypes.DWORD]
    read_attribute.restype = ctypes.c_long
    return read_attribute


def _configure_window_capture_user32(user32: Any) -> None:
    user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
    user32.GetClassNameW.restype = ctypes.c_int
    user32.MonitorFromWindow.argtypes = [wintypes.HWND, wintypes.DWORD]
    user32.MonitorFromWindow.restype = wintypes.HMONITOR
    user32.GetWindowDisplayAffinity.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    user32.GetWindowDisplayAffinity.restype = wintypes.BOOL
    user32.PrintWindow.argtypes = [wintypes.HWND, wintypes.HDC, wintypes.UINT]
    user32.PrintWindow.restype = wintypes.BOOL


def _load_window_capture_gdi32() -> Any:
    gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
    handle = ctypes.c_void_p
    gdi32.CreateCompatibleDC.argtypes = [handle]
    gdi32.CreateCompatibleDC.restype = handle
    gdi32.CreateDIBSection.argtypes = [
        handle,
        ctypes.POINTER(_BitmapInfo),
        wintypes.UINT,
        ctypes.POINTER(handle),
        handle,
        wintypes.DWORD,
    ]
    gdi32.CreateDIBSection.restype = handle
    gdi32.SelectObject.argtypes = [handle, handle]
    gdi32.SelectObject.restype = handle
    gdi32.GdiFlush.argtypes = []
    gdi32.GdiFlush.restype = wintypes.BOOL
    gdi32.DeleteObject.argtypes = [handle]
    gdi32.DeleteObject.restype = wintypes.BOOL
    gdi32.DeleteDC.argtypes = [handle]
    gdi32.DeleteDC.restype = wintypes.BOOL
    return gdi32


def _handle_value(value: Any) -> int:
    return int(getattr(value, "value", value) or 0)


def _capture_window_with_print_window(window_target: dict[str, Any], user32: Any) -> Any | None:
    """Render the selected HWND into a private bitmap, not a screen DC."""
    if MODULE_PLATFORM != "Windows" or Image is None:
        return None
    try:
        bounds = window_target["bounds"]
        native_handle = int(window_target["native_handle"])
        width = int(bounds["width"])
        height = int(bounds["height"])
    except (KeyError, TypeError, ValueError):
        return None
    if native_handle <= 0 or width <= 0 or height <= 0 or width * height > MAX_WINDOW_CAPTURE_PIXELS:
        return None

    memory_dc: Any = None
    bitmap: Any = None
    previous_bitmap: Any = None
    selected = False
    try:
        gdi32 = _load_window_capture_gdi32()
        memory_dc = gdi32.CreateCompatibleDC(None)
        if _handle_value(memory_dc) == 0:
            return None

        info = _BitmapInfo()
        info.bmiHeader.biSize = ctypes.sizeof(_BitmapInfoHeader)
        info.bmiHeader.biWidth = width
        info.bmiHeader.biHeight = -height
        info.bmiHeader.biPlanes = 1
        info.bmiHeader.biBitCount = 32
        info.bmiHeader.biCompression = BI_RGB
        bits = ctypes.c_void_p()
        bitmap = gdi32.CreateDIBSection(
            memory_dc,
            ctypes.byref(info),
            DIB_RGB_COLORS,
            ctypes.byref(bits),
            None,
            0,
        )
        if _handle_value(bitmap) == 0 or _handle_value(bits) == 0:
            return None
        previous_bitmap = gdi32.SelectObject(memory_dc, bitmap)
        if _handle_value(previous_bitmap) in (0, HGDI_ERROR):
            return None
        selected = True
        raw_size = width * height * 4
        ctypes.memset(bits, 0, raw_size)
        if not user32.PrintWindow(native_handle, memory_dc, PW_RENDERFULLCONTENT) or not gdi32.GdiFlush():
            return None
        raw = ctypes.string_at(bits, raw_size)
        return Image.frombytes(
            "RGB", (width, height), raw, "raw", "BGRX", width * 4, 1
        )
    except (AttributeError, OSError, TypeError, ValueError):
        return None
    finally:
        if selected and _handle_value(memory_dc) and _handle_value(previous_bitmap):
            try:
                gdi32.SelectObject(memory_dc, previous_bitmap)
            except (AttributeError, OSError, TypeError, ValueError):
                pass
        if _handle_value(bitmap):
            try:
                gdi32.DeleteObject(bitmap)
            except (AttributeError, OSError, TypeError, ValueError):
                pass
        if _handle_value(memory_dc):
            try:
                gdi32.DeleteDC(memory_dc)
            except (AttributeError, OSError, TypeError, ValueError):
                pass


def _checked_window_geometry(target: dict[str, Any], user32: Any) -> None:
    handle = target["native_handle"]
    try:
        unchanged = (
            read_window_process_id(handle, user32) == target["process_id"]
            and read_window_bounds(handle, user32) == target["bounds"]
        )
    except VisionCaptureTargetUnavailableError:
        unchanged = False
    if not unchanged:
        raise VisionCaptureUnavailableError("vision_control.capture_target_changed")


def _check_window_capture_access(handle: int, user32: Any, read_attribute: Any) -> None:
    if not user32.MonitorFromWindow(handle, MONITOR_DEFAULTTONULL):
        raise VisionCaptureUnavailableError("vision_control.capture_window_not_visible")
    cloaked = wintypes.DWORD(0xFFFFFFFF)
    if read_attribute(handle, DWMWA_CLOAKED, ctypes.byref(cloaked), ctypes.sizeof(cloaked)) != 0:
        raise VisionCaptureUnavailableError("vision_control.capture_window_unavailable")
    if cloaked.value:
        raise VisionCaptureUnavailableError("vision_control.capture_window_not_visible")
    # Unknown affinity is not permission to collect pixels via a different capture path.
    affinity = wintypes.DWORD(0xFFFFFFFF)
    if not user32.GetWindowDisplayAffinity(handle, ctypes.byref(affinity)):
        raise VisionCaptureUnavailableError("vision_control.capture_window_unavailable")
    if affinity.value != WDA_NONE:
        raise VisionCaptureUnavailableError("vision_control.capture_window_protected")


def _window_client_bounds(target: dict[str, Any], user32: Any) -> dict[str, int] | None:
    try:
        return read_window_client_bounds(target["native_handle"], user32)
    except VisionCaptureTargetUnavailableError:
        return None


def _capture_bound_window(target: dict[str, Any]) -> tuple[Any, dict[str, int] | None]:
    user32 = _target_user32()
    _configure_window_capture_user32(user32)
    read_attribute = _load_dwm_window_attribute()
    handle = target["native_handle"]
    bounds = target["bounds"]
    _checked_window_geometry(target, user32)
    _check_window_capture_access(handle, user32, read_attribute)
    prefer_client = _window_class_name(handle, user32) != FIREFOX_WINDOW_CLASS
    client = _window_client_bounds(target, user32) if prefer_client else None
    crop_box = None
    if client is not None:
        left = client["x"] - bounds["x"]
        top = client["y"] - bounds["y"]
        right = left + client["width"]
        bottom = top + client["height"]
        if not (0 <= left < right <= bounds["width"] and 0 <= top < bottom <= bounds["height"]):
            raise VisionCaptureUnavailableError("vision_control.capture_bounds_mismatch")
        if client != bounds:
            crop_box = (left, top, right, bottom)

    # Pillow's HWND grab uses GetDC/BitBlt; only PrintWindow renders into this private bitmap.
    grab = _capture_window_with_print_window(target, user32)
    if grab is None:
        raise VisionCaptureUnavailableError("vision_control.capture_window_unavailable")
    try:
        _checked_window_geometry(target, user32)
        if prefer_client and _window_client_bounds(target, user32) != client:
            raise VisionCaptureUnavailableError("vision_control.capture_target_changed")
        _check_window_capture_access(handle, user32, read_attribute)
        if grab.size != (bounds["width"], bounds["height"]):
            raise VisionCaptureUnavailableError("vision_control.capture_bounds_mismatch")
        if crop_box is not None:
            cropped = grab.crop(crop_box)
            grab.close()
            grab = cropped
        if _is_pathological_black_frame(grab):
            raise VisionCaptureUnavailableError("vision_control.capture_window_unavailable")
        frame, grab = grab, None
        return frame, client
    finally:
        if grab is not None:
            grab.close()


@physical_screen_coordinates()
def capture_target_png(
    *,
    target_kind: str,
    target_id: str | None,
    target: tuple[int, int] = DEFAULT_PNG_TARGET,
    resolution: str | None = None,
    timings: dict[str, float] | None = None,
    metadata: dict[str, Any] | None = None,
) -> bytes:
    if not available():
        raise VisionCaptureUnavailableError(
            f"vision_control.quick_screen_capture requires Windows + Pillow; platform={MODULE_PLATFORM}"
        )
    target = _resolve_target(resolution) if resolution is not None else target
    capture_started = time.perf_counter() if timings is not None else None
    capture_target = resolve_capture_target(target_kind, target_id)
    grab = None
    scaled = None
    client_bounds = None
    try:
        if target_kind == "window":
            grab, client_bounds = _capture_bound_window(capture_target)
        else:
            bounds = capture_target["bounds"]
            grab = ImageGrab.grab(
                bbox=(
                    bounds["x"],
                    bounds["y"],
                    bounds["x"] + bounds["width"],
                    bounds["y"] + bounds["height"],
                ),
                all_screens=True,
            )
        frame_bounds = client_bounds if client_bounds is not None else capture_target["bounds"]
        if grab.size != (frame_bounds["width"], frame_bounds["height"]):
            raise VisionCaptureUnavailableError("vision_control.capture_bounds_mismatch")
        encoding_started = time.perf_counter() if timings is not None else None
        if timings is not None and capture_started is not None and encoding_started is not None:
            timings["capture_ms"] = (encoding_started - capture_started) * 1000
        scaled = _resize_scale(grab, target)
        buffer = io.BytesIO()
        scaled.save(buffer, format="PNG")
        data = buffer.getvalue()
        if metadata is not None:
            # Preserve the target used for these pixels, not a later enumeration.
            snapshot_target = {
                key: capture_target[key]
                for key in ("kind", "target_id", "native_handle", "process_id")
                if key in capture_target
            }
            snapshot_target["bounds"] = dict(capture_target["bounds"])
            snapshot_target["frame_geometry"] = (
                {"kind": "client", "bounds": client_bounds}
                if client_bounds is not None else {"kind": "bounds"}
            )
            metadata.update({
                "ok": True,
                "target": snapshot_target,
                "frame_width": scaled.width,
                "frame_height": scaled.height,
            })
        if timings is not None and encoding_started is not None:
            timings["encoding_ms"] = (time.perf_counter() - encoding_started) * 1000
        return data
    except VisionCaptureUnavailableError:
        raise
    except Exception as exc:  # pragma: no cover - OS/backend dependent
        raise VisionCaptureUnavailableError("vision_control.capture_failed") from exc
    finally:
        if scaled is not None and scaled is not grab:
            scaled.close()
        if grab is not None:
            grab.close()


def png_pixel_size(data: bytes) -> tuple[int, int]:
    if data[:8] != b"\x89PNG\r\n\x1a\n" or len(data) < 24:
        return (0, 0)
    return (int.from_bytes(data[16:20], "big"), int.from_bytes(data[20:24], "big"))


