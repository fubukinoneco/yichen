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
    enumerate_capture_targets,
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
FIREFOX_WINDOW_CLASS = "MozillaWindowClass"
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


def _resize_scale(image: Any, target: tuple[int, int]) -> Any:
    tw, th = target
    ow, oh = image.size
    if ow <= 0 or oh <= 0:
        return image
    scale = min(tw / ow, th / oh, 1.0)
    if scale >= 1.0:
        return image
    return image.resize((max(1, round(ow * scale)), max(1, round(oh * scale))), Image.LANCZOS)


def _resolve_target(resolution: str) -> tuple[int, int]:
    if resolution not in RESOLUTION_TARGETS:
        return DEFAULT_PNG_TARGET
    return RESOLUTION_TARGETS[resolution]


def _is_pathological_black_frame(image: Any) -> bool:
    """Detect the near-zero native-window frames returned by broken backends."""
    if image.size[0] <= 0 or image.size[1] <= 0:
        return False
    sample = image.convert("L")
    try:
        sample.thumbnail(BLACK_FRAME_SAMPLE_SIZE, Image.BILINEAR)
        histogram = sample.histogram()
        total = sum(histogram)
        if total <= 0:
            return False
        dark = sum(histogram[: BLACK_FRAME_PIXEL_MAX + 1])
        mean = sum(value * count for value, count in enumerate(histogram)) / total
        return dark / total >= BLACK_FRAME_DARK_RATIO and mean <= BLACK_FRAME_MEAN_MAX
    finally:
        sample.close()


def _window_class_name(native_handle: int) -> str | None:
    if MODULE_PLATFORM != "Windows":
        return None
    try:
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        get_class_name = user32.GetClassNameW
        get_class_name.argtypes = [ctypes.c_void_p, wintypes.LPWSTR, ctypes.c_int]
        get_class_name.restype = ctypes.c_int
        buffer = ctypes.create_unicode_buffer(256)
        if get_class_name(ctypes.c_void_p(native_handle), buffer, len(buffer)) <= 0:
            return None
        return buffer.value or None
    except (AttributeError, OSError, TypeError, ValueError):
        return None


def _load_windows_capture_apis() -> tuple[Any, Any]:
    return (
        ctypes.WinDLL("user32", use_last_error=True),
        ctypes.WinDLL("gdi32", use_last_error=True),
    )


def _configure_windows_capture_apis(user32: Any, gdi32: Any) -> None:
    handle = ctypes.c_void_p
    user32.GetDC.argtypes = [handle]
    user32.GetDC.restype = handle
    user32.ReleaseDC.argtypes = [handle, handle]
    user32.ReleaseDC.restype = ctypes.c_int
    user32.PrintWindow.argtypes = [handle, handle, wintypes.UINT]
    user32.PrintWindow.restype = wintypes.BOOL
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
    gdi32.DeleteObject.argtypes = [handle]
    gdi32.DeleteObject.restype = wintypes.BOOL
    gdi32.DeleteDC.argtypes = [handle]
    gdi32.DeleteDC.restype = wintypes.BOOL


def _handle_value(value: Any) -> int:
    return int(getattr(value, "value", value) or 0)


def _capture_window_with_print_window(window_target: dict[str, Any]) -> Any | None:
    """Capture Firefox's composited surface without changing its window state."""
    if MODULE_PLATFORM != "Windows" or Image is None:
        return None
    try:
        bounds = window_target["bounds"]
        native_handle = int(window_target["native_handle"])
        width = int(bounds["width"])
        height = int(bounds["height"])
    except (KeyError, TypeError, ValueError):
        return None
    if native_handle <= 0 or width <= 0 or height <= 0:
        return None

    screen_dc: Any = None
    memory_dc: Any = None
    bitmap: Any = None
    previous_bitmap: Any = None
    selected = False
    try:
        user32, gdi32 = _load_windows_capture_apis()
        _configure_windows_capture_apis(user32, gdi32)
        screen_dc = user32.GetDC(None)
        if _handle_value(screen_dc) == 0:
            return None
        memory_dc = gdi32.CreateCompatibleDC(screen_dc)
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
        if not user32.PrintWindow(
            ctypes.c_void_p(native_handle), memory_dc, PW_RENDERFULLCONTENT
        ):
            return None
        raw = ctypes.string_at(bits, width * height * 4)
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
        if _handle_value(screen_dc):
            try:
                user32.ReleaseDC(None, screen_dc)
            except (AttributeError, OSError, TypeError, ValueError):
                pass


def _validated_window_target(
    original: dict[str, Any],
    target_id: str | None,
) -> dict[str, Any]:
    try:
        current = resolve_capture_target("window", target_id)
    except Exception as exc:
        raise VisionCaptureUnavailableError("vision_control.capture_target_changed") from exc
    if (
        current.get("target_id") != original.get("target_id")
        or current.get("native_handle") != original.get("native_handle")
        or current.get("process_id") != original.get("process_id")
    ):
        raise VisionCaptureUnavailableError("vision_control.capture_target_changed")
    return current


def _virtual_display_bounds() -> dict[str, int]:
    displays = enumerate_capture_targets(include_windows=False).get("displays", [])
    valid = [
        item["bounds"]
        for item in displays
        if isinstance(item.get("bounds"), dict)
        and int(item["bounds"].get("width", 0)) > 0
        and int(item["bounds"].get("height", 0)) > 0
    ]
    if not valid:
        raise VisionCaptureUnavailableError("vision_control.capture_displays_unavailable")
    left = min(int(bounds["x"]) for bounds in valid)
    top = min(int(bounds["y"]) for bounds in valid)
    right = max(int(bounds["x"]) + int(bounds["width"]) for bounds in valid)
    bottom = max(int(bounds["y"]) + int(bounds["height"]) for bounds in valid)
    return {"x": left, "y": top, "width": right - left, "height": bottom - top}


def _intersection(
    first: dict[str, int],
    second: dict[str, int],
) -> dict[str, int] | None:
    left = max(int(first["x"]), int(second["x"]))
    top = max(int(first["y"]), int(second["y"]))
    right = min(
        int(first["x"]) + int(first["width"]),
        int(second["x"]) + int(second["width"]),
    )
    bottom = min(
        int(first["y"]) + int(first["height"]),
        int(second["y"]) + int(second["height"]),
    )
    if right <= left or bottom <= top:
        return None
    return {"x": left, "y": top, "width": right - left, "height": bottom - top}


def _checked_window_geometry(
    target: dict[str, Any], user32: Any, client_bounds: dict[str, int] | None = None,
) -> None:
    handle = target["native_handle"]
    try:
        unchanged = (
            read_window_process_id(handle, user32) == target["process_id"]
            and read_window_bounds(handle, user32) == target["bounds"]
            and (
                client_bounds is None
                or read_window_client_bounds(handle, user32) == client_bounds
            )
        )
    except VisionCaptureTargetUnavailableError:
        unchanged = False
    if not unchanged:
        raise VisionCaptureUnavailableError("vision_control.capture_target_changed")


def _client_capture_bounds(target: dict[str, Any], user32: Any) -> dict[str, int] | None:
    try:
        bounds = read_window_client_bounds(target["native_handle"], user32)
    except VisionCaptureTargetUnavailableError:
        return None
    return bounds if _intersection(bounds, target["bounds"]) == bounds else None


def _capture_window_bounds_fallback(window_target: dict[str, Any]) -> Any:
    bounds = window_target["bounds"]
    visible = _intersection(bounds, _virtual_display_bounds())
    if visible is None:
        raise VisionCaptureUnavailableError("vision_control.capture_window_not_visible")
    visible_grab = ImageGrab.grab(
        bbox=(
            visible["x"],
            visible["y"],
            visible["x"] + visible["width"],
            visible["y"] + visible["height"],
        ),
        all_screens=True,
    )
    try:
        frame = Image.new("RGB", (int(bounds["width"]), int(bounds["height"])), (0, 0, 0))
        try:
            visible_rgb = visible_grab.convert("RGB")
            try:
                if visible_rgb.size != (visible["width"], visible["height"]):
                    raise VisionCaptureUnavailableError("vision_control.capture_bounds_mismatch")
                frame.paste(
                    visible_rgb,
                    (visible["x"] - int(bounds["x"]), visible["y"] - int(bounds["y"])),
                )
                return frame
            finally:
                visible_rgb.close()
        except Exception:
            frame.close()
            raise
    finally:
        visible_grab.close()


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
    effective_target = capture_target
    grab = None
    scaled = None
    client_bounds = None
    try:
        if target_kind == "window":
            user32 = _target_user32()
            is_firefox = _window_class_name(capture_target["native_handle"]) == FIREFOX_WINDOW_CLASS
            if is_firefox:
                effective_target = _validated_window_target(capture_target, target_id)
                grab = _capture_window_with_print_window(effective_target)
            else:
                _checked_window_geometry(capture_target, user32)
                client_bounds = _client_capture_bounds(capture_target, user32)
                if client_bounds is not None:
                    grab = ImageGrab.grab(window=capture_target["native_handle"])
                    # Pillow can size this grab in the target's own DPI context.
                    # Do not assume a size mismatch is a uniform scale rather than a crop.
                    if grab.size != (client_bounds["width"], client_bounds["height"]):
                        grab.close()
                        grab = None
            if grab is None or _is_pathological_black_frame(grab):
                if grab is not None:
                    grab.close()
                    grab = None
                if not is_firefox:
                    effective_target = _validated_window_target(capture_target, target_id)
                client_bounds = None
                grab = _capture_window_bounds_fallback(effective_target)
            _checked_window_geometry(effective_target, user32, client_bounds)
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
        frame_bounds = client_bounds if client_bounds is not None else effective_target["bounds"]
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
                key: effective_target[key]
                for key in ("kind", "target_id", "native_handle", "process_id")
                if key in effective_target
            }
            snapshot_target["bounds"] = dict(effective_target["bounds"])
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


