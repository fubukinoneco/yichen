from __future__ import annotations

import ctypes
import importlib
import io
import json
import tempfile
from pathlib import Path

import pytest

TOOLS_ROOT = Path(__file__).resolve().parents[3] / "core" / "beichen_hub" / "tools"
MODULE_DIR = TOOLS_ROOT / "vision_control"
_MODULE_PARENT_DIR = MODULE_DIR.parent


def _load_module_paths() -> None:
    import sys

    for candidate in (str(_MODULE_PARENT_DIR), str(Path(__file__).resolve().parents[0])):
        if candidate not in sys.path:
            sys.path.insert(0, candidate)


_load_module_paths()

from vision_control.cache import cleanup_capture_cache  # noqa: E402
from vision_control import screen_capture  # noqa: E402
from vision_control.prompts import prepend_visual_prompt, render_conversation_prompt, render_module_prompt  # noqa: E402
from vision_control.settings import VisionControlSettings, VisionControlSettingsStore  # noqa: E402


def test_module_directory_is_independent() -> None:
    py_files = list(MODULE_DIR.rglob("*.py"))
    assert py_files, "module source files must exist"
    for file in py_files:
        assert ".runtime" not in file.parts


def test_settings_roundtrip() -> None:
    with tempfile.TemporaryDirectory(prefix="vision_control_test_") as tmp:
        store = VisionControlSettingsStore(path=Path(tmp) / "settings.json")
        assert store.load().enabled is False
        updated = store.update(
            {
                "enabled": True,
                "mode_name": "vision_only",
                "sentinel_enabled": True,
                "cache_max_files": 25,
                "cache_cleanup_count": 18,
            }
        )
        assert updated.enabled is True
        assert updated.sentinel_enabled is True
        assert updated.cache_max_files == 10
        assert updated.cache_cleanup_count == 10
        reloaded = store.load()
        assert reloaded.enabled is True
        assert reloaded.conversation_resolution == "720p"


def test_settings_migrate_the_legacy_default_active_prompt() -> None:
    legacy_prompt = (
        "【视觉主动巡检】这是模块按计划发起的一次自动巡检，不是用户发言。"
        "以下视觉快照是所选目标的当前画面；请自行判断是否需要处理，"
        "只有确有必要时才通知用户，无需通知时保持静默。若快照缺失请记录本次无法巡检。"
    )
    with tempfile.TemporaryDirectory(prefix="vision_control_test_") as tmp:
        path = Path(tmp) / "settings.json"
        path.write_text(
            json.dumps({"schema_version": 1, "settings": {"active_prompt": legacy_prompt}}),
            encoding="utf-8",
        )

        loaded = VisionControlSettingsStore(path=path).load()

    assert loaded.active_prompt == VisionControlSettings().active_prompt
    assert "主动轮询" in loaded.active_prompt


def test_disabled_module_renders_no_prompt() -> None:
    settings = VisionControlSettings(enabled=False)
    assert render_module_prompt(settings) == ""


def test_enabled_prompt_is_inserted_above_user_text() -> None:
    settings = VisionControlSettings(enabled=True)
    result = prepend_visual_prompt(
        "请描述当前画面",
        settings=settings,
        has_snapshot=True,
    )
    assert result.startswith("[视觉模块动态提示]")
    assert "当前已附视觉快照" in result
    assert result.index("当前已附视觉快照") < result.index("用户输入：请描述当前画面")
    assert "用户输入：请描述当前画面" in result


def test_missing_snapshot_is_stated_explicitly() -> None:
    settings = VisionControlSettings(enabled=True)
    result = prepend_visual_prompt("继续", settings=settings, has_snapshot=False)
    assert "本次未附带视觉快照" in result
    assert "已自动附带" not in result
    assert "yichen.vision_control.capture" not in result


def test_manifest_lists_selected_target_capture() -> None:
    manifest = json.loads((MODULE_DIR / "manifest.json").read_text(encoding="utf-8"))
    assert manifest["display_name"] == "视觉模块"
    assert "视觉+控制" not in manifest["summary"]
    scripts = {item["name"] for item in manifest["scripts"]}
    assert "capture-selected-target" in scripts
    assert "quick-screen-capture" not in scripts


def test_import_contract() -> None:
    module = importlib.import_module("vision_control")
    assert hasattr(module, "capture_target_png")
    assert not hasattr(module, "quick_capture_main_screen")
    assert hasattr(module, "prepend_visual_prompt")


def test_cache_cleanup_keeps_user_configured_redundancy() -> None:
    with tempfile.TemporaryDirectory(prefix="vision_control_cache_") as tmp:
        cache_dir = Path(tmp)
        for index in range(15):
            (cache_dir / f"sentinel-{index:03d}.png").write_bytes(b"\x89PNG\r\n\x1a\n" + bytes(index))
        result = cleanup_capture_cache(
            cache_dir=cache_dir,
            max_files=10,
            cleanup_count=5,
        )
        assert result["removed"] == 5
        remaining = sorted(path.name for path in cache_dir.iterdir() if path.suffix == ".png")
        assert len(remaining) == 10


def test_cache_cleanup_does_not_run_until_above_cap() -> None:
    import tempfile

    with tempfile.TemporaryDirectory(prefix="vision_control_cache_") as tmp:
        cache_dir = Path(tmp)
        for index in range(10):
            (cache_dir / f"quick-{index:03d}.png").write_bytes(b"\x89PNG\r\n\x1a\n")
        result = cleanup_capture_cache(
            cache_dir=cache_dir,
            max_files=10,
            cleanup_count=5,
        )
        assert result == {"removed": 0, "remaining": 10}


def test_conversation_prompt_always_uses_passive_prompt() -> None:
    settings = VisionControlSettings(
        enabled=True,
        passive_prompt="被动专用提示",
        active_prompt="主动专用提示",
    )
    result = render_conversation_prompt(settings, has_snapshot=True)
    assert "被动专用提示" in result
    assert "主动专用提示" not in result


def test_legacy_observation_mode_never_grants_input_in_prompt() -> None:
    settings = VisionControlSettings(enabled=True, mode_name="full_control")
    result = render_module_prompt(settings, active=True)
    assert "不是用户发言" in result
    assert "仅在确有必要时通知用户" in result
    assert "yichen.vision_control.capture" not in result
    assert "pointer_click" not in result
    assert "无需逐次确认" not in result




def _capture_window_target(
    *,
    x: int = 10,
    y: int = 20,
    width: int = 100,
    height: int = 80,
) -> dict[str, object]:
    return {
        "kind": "window",
        "target_id": "window:0000000000000064:200",
        "label": "Test window",
        "process_id": 200,
        "native_handle": 100,
        "bounds": {"x": x, "y": y, "width": width, "height": height},
    }


def _png_image(data: bytes):
    return screen_capture.Image.open(io.BytesIO(data))


def _mock_bound_window(monkeypatch, selected):
    class User32:
        valid = visible = True
        iconic = False
        pid = selected["process_id"]
        monitor = 17
        cloak = 0
        affinity = 0
        class_name = "OtherWindowClass"

        def IsWindow(self, _handle):
            return self.valid

        def IsWindowVisible(self, _handle):
            return self.visible

        def IsIconic(self, _handle):
            return self.iconic

        def GetWindowThreadProcessId(self, handle, output):
            assert handle == selected["native_handle"]
            ctypes.cast(output, ctypes.POINTER(screen_capture.wintypes.DWORD))[0] = self.pid
            return 1

        def GetClassNameW(self, handle, output, _length):
            assert handle == selected["native_handle"]
            output.value = self.class_name
            return len(self.class_name)

        def MonitorFromWindow(self, handle, flags):
            assert handle == selected["native_handle"]
            assert flags == screen_capture.MONITOR_DEFAULTTONULL
            return self.monitor

        def GetWindowDisplayAffinity(self, handle, output):
            assert handle == selected["native_handle"]
            if self.affinity is None:
                return False
            ctypes.cast(output, ctypes.POINTER(screen_capture.wintypes.DWORD))[0] = self.affinity
            return True

    user32 = User32()
    user32.bounds = dict(selected["bounds"])
    user32.client = dict(selected["bounds"])
    user32.resolutions = []

    def resolve(kind, target_id):
        user32.resolutions.append((kind, target_id))
        return selected

    def dwm_attribute(handle, attribute, output, length):
        assert handle == selected["native_handle"]
        assert attribute == screen_capture.DWMWA_CLOAKED
        assert length == ctypes.sizeof(screen_capture.wintypes.DWORD)
        if user32.cloak is None:
            return -1
        ctypes.cast(output, ctypes.POINTER(screen_capture.wintypes.DWORD))[0] = user32.cloak
        return 0

    def client_bounds(*_args):
        if user32.client is None:
            raise screen_capture.VisionCaptureTargetUnavailableError("client unavailable")
        return dict(user32.client)

    monkeypatch.setattr(screen_capture, "available", lambda: True)
    monkeypatch.setattr(screen_capture, "resolve_capture_target", resolve)
    monkeypatch.setattr(screen_capture, "_target_user32", lambda: user32)
    monkeypatch.setattr(screen_capture, "_configure_window_capture_user32", lambda _user32: None)
    monkeypatch.setattr(screen_capture, "_load_dwm_window_attribute", lambda: dwm_attribute)
    monkeypatch.setattr(screen_capture, "read_window_bounds", lambda *_: dict(user32.bounds))
    monkeypatch.setattr(screen_capture, "read_window_client_bounds", client_bounds)
    monkeypatch.setattr(screen_capture.ImageGrab, "grab", lambda **_: pytest.fail("window must not read desktop pixels"))
    return user32


def test_normal_window_encodes_only_bound_client_without_requiring_focus(monkeypatch) -> None:
    selected = _capture_window_target(x=-90, y=-70, width=130, height=120)
    user32 = _mock_bound_window(monkeypatch, selected)
    client = user32.client = {"x": -80, "y": -40, "width": 100, "height": 80}
    captures = []
    encoded = []

    def print_window(target, native_api):
        assert native_api is user32
        captures.append(target)
        frame = screen_capture.Image.new("RGB", (130, 120), (120, 20, 20))
        frame.paste((40, 80, 120), (10, 30, 110, 110))
        return frame

    original_save = screen_capture.Image.Image.save

    def save(image, *args, **kwargs):
        encoded.append(image.size)
        return original_save(image, *args, **kwargs)

    monkeypatch.setattr(screen_capture, "_capture_window_with_print_window", print_window)
    monkeypatch.setattr(screen_capture.Image.Image, "save", save)

    metadata = {}
    data = screen_capture.capture_target_png(
        target_kind="window", target_id=str(selected["target_id"]), target=(50, 40), metadata=metadata,
    )

    assert captures == [selected]
    assert user32.resolutions == [("window", selected["target_id"])]
    assert encoded == [(50, 40)]
    assert metadata["target"] == {
        **{key: value for key, value in selected.items() if key != "label"},
        "frame_geometry": {"kind": "client", "bounds": client},
    }
    assert (metadata["frame_width"], metadata["frame_height"]) == (50, 40)
    with _png_image(data) as image:
        assert image.size == (50, 40)
        assert image.getpixel((0, 0)) == image.getpixel((49, 39)) == (40, 80, 120)


@pytest.mark.parametrize("firefox", [True, False], ids=["firefox", "client-unavailable"])
def test_bound_full_window_keeps_outer_geometry(monkeypatch, firefox) -> None:
    selected = _capture_window_target()
    user32 = _mock_bound_window(monkeypatch, selected)
    if firefox:
        user32.class_name = screen_capture.FIREFOX_WINDOW_CLASS
        user32.client = {"x": 15, "y": 35, "width": 90, "height": 60}
    else:
        user32.client = None
    printed: list[dict[str, object]] = []

    def print_window(target, native_api):
        assert native_api is user32
        printed.append(target)
        return screen_capture.Image.new("RGB", (100, 80), (20, 160, 70))

    monkeypatch.setattr(screen_capture, "_capture_window_with_print_window", print_window)

    metadata = {}
    data = screen_capture.capture_target_png(
        target_kind="window", target_id=str(selected["target_id"]), metadata=metadata,
    )

    assert printed == [selected]
    assert user32.resolutions == [("window", selected["target_id"])]
    assert metadata["target"]["bounds"] == selected["bounds"]
    assert metadata["target"]["frame_geometry"] == {"kind": "bounds"}
    with _png_image(data) as image:
        assert image.size == (100, 80)
        assert image.getpixel((50, 40)) == (20, 160, 70)


@pytest.mark.parametrize(
    ("failure", "reason"),
    [
        ("no-frame", "capture_window_unavailable"),
        ("black-full-frame", "capture_window_unavailable"),
        ("black-client-with-colored-border", "capture_window_unavailable"),
        ("wrong-native-size", "capture_bounds_mismatch"),
    ],
)
def test_invalid_window_frame_never_reads_or_encodes_the_desktop(monkeypatch, failure, reason) -> None:
    selected = _capture_window_target()
    user32 = _mock_bound_window(monkeypatch, selected)
    captures = []
    if failure == "black-full-frame":
        user32.class_name = screen_capture.FIREFOX_WINDOW_CLASS

    def print_window(target, _user32):
        captures.append(target)
        if failure == "no-frame":
            return None
        if failure == "wrong-native-size":
            return screen_capture.Image.new("RGB", (80, 64), (40, 80, 120))
        if failure == "black-full-frame":
            return screen_capture.Image.new("RGB", (100, 80), (0, 0, 0))
        frame = screen_capture.Image.new("RGB", (100, 80), (20, 160, 70))
        frame.paste((0, 0, 0), (5, 15, 95, 75))
        return frame

    if failure == "black-client-with-colored-border":
        user32.client = {"x": 15, "y": 35, "width": 90, "height": 60}
    monkeypatch.setattr(screen_capture, "_capture_window_with_print_window", print_window)
    monkeypatch.setattr(screen_capture.Image.Image, "save", lambda *_, **__: pytest.fail("invalid frame encoded"))
    metadata = {}
    with pytest.raises(screen_capture.VisionCaptureUnavailableError, match=reason):
        screen_capture.capture_target_png(
            target_kind="window", target_id=str(selected["target_id"]), metadata=metadata,
        )
    assert captures == [selected]
    assert metadata == {}


@pytest.mark.parametrize(
    ("print_result", "flush_result"),
    [(0, 1), (OSError("print window failed"), 1), (1, 0), (1, 1)],
    ids=["false", "exception", "flush-failed", "success"],
)
def test_print_window_renders_into_private_memory_and_releases_resources(monkeypatch, print_result, flush_result) -> None:
    selected = _capture_window_target()
    selected["native_handle"] = 0x100000001
    calls: list[tuple[str, tuple[object, ...]]] = []
    backing = ctypes.create_string_buffer(100 * 80 * 4)
    ctypes.memset(backing, 0xFF, len(backing))

    class FakeFunction:
        def __init__(self, name, callback):
            self.name = name
            self.callback = callback

        def __call__(self, *args):
            calls.append((self.name, args))
            return self.callback(*args)

    def print_window(*_args):
        assert backing.raw == bytes(len(backing))
        if isinstance(print_result, OSError):
            raise print_result
        return print_result

    def flush():
        if flush_result:
            ctypes.memmove(ctypes.addressof(backing), b"\x78\x50\x28\x00", 4)
        return flush_result

    class FakeUser32:
        PrintWindow = FakeFunction("PrintWindow", print_window)

    class FakeGdi32:
        CreateCompatibleDC = FakeFunction("CreateCompatibleDC", lambda *_args: 200)

        @staticmethod
        def _create_dib_section(*args):
            info = ctypes.cast(args[1], ctypes.POINTER(screen_capture._BitmapInfo)).contents
            assert (info.bmiHeader.biWidth, info.bmiHeader.biHeight) == (100, -80)
            bits = ctypes.cast(args[3], ctypes.POINTER(ctypes.c_void_p))
            bits[0] = ctypes.c_void_p(ctypes.addressof(backing))
            return 300

        CreateDIBSection = FakeFunction("CreateDIBSection", _create_dib_section)
        SelectObject = FakeFunction("SelectObject", lambda *_args: 400)
        GdiFlush = FakeFunction("GdiFlush", flush)
        DeleteObject = FakeFunction("DeleteObject", lambda *_args: 1)
        DeleteDC = FakeFunction("DeleteDC", lambda *_args: 1)

    monkeypatch.setattr(screen_capture, "MODULE_PLATFORM", "Windows")
    monkeypatch.setattr(screen_capture, "_load_window_capture_gdi32", FakeGdi32)

    frame = screen_capture._capture_window_with_print_window(selected, FakeUser32())
    if print_result == flush_result == 1:
        with frame:
            assert frame.size == (100, 80)
            assert frame.getpixel((0, 0)) == (40, 80, 120)
            assert frame.getpixel((0, 79)) == (0, 0, 0)
    else:
        assert frame is None
    assert [name for name, _args in calls] == [
        "CreateCompatibleDC",
        "CreateDIBSection",
        "SelectObject",
        "PrintWindow",
        *(["GdiFlush"] if print_result == 1 else []),
        "SelectObject",
        "DeleteObject",
        "DeleteDC",
    ]
    assert calls[0] == ("CreateCompatibleDC", (None,))
    print_call = next(args for name, args in calls if name == "PrintWindow")
    assert print_call == (0x100000001, 200, screen_capture.PW_RENDERFULLCONTENT)


@pytest.mark.parametrize(
    ("changes", "reason"),
    [
        ({"valid": False}, "capture_target_changed"),
        ({"visible": False}, "capture_target_changed"),
        ({"iconic": True}, "capture_target_changed"),
        ({"pid": 201}, "capture_target_changed"),
        ({"monitor": 0}, "capture_window_not_visible"),
        ({"cloak": 2}, "capture_window_not_visible"),
        ({"cloak": None}, "capture_window_unavailable"),
        ({"affinity": 0x11}, "capture_window_protected"),
        ({"affinity": None}, "capture_window_unavailable"),
        ({"client": {"x": 5, "y": 20, "width": 100, "height": 80}}, "capture_bounds_mismatch"),
    ],
)
def test_invalid_window_binding_does_not_render(monkeypatch, changes, reason) -> None:
    selected = _capture_window_target()
    user32 = _mock_bound_window(monkeypatch, selected)
    for attribute, value in changes.items():
        setattr(user32, attribute, value)
    monkeypatch.setattr(
        screen_capture, "_capture_window_with_print_window", lambda *_: pytest.fail("unusable window rendered"),
    )
    with pytest.raises(screen_capture.VisionCaptureUnavailableError, match=reason):
        screen_capture.capture_target_png(target_kind="window", target_id=str(selected["target_id"]))


@pytest.mark.parametrize(
    ("attribute", "value", "reason"),
    [
        ("valid", False, "capture_target_changed"),
        ("bounds", {"x": 20, "y": 20, "width": 100, "height": 80}, "capture_target_changed"),
        ("client", {"x": 10, "y": 23, "width": 100, "height": 75}, "capture_target_changed"),
        ("affinity", 1, "capture_window_protected"),
    ],
)
def test_window_change_during_render_discards_the_frame(monkeypatch, attribute, value, reason) -> None:
    selected = _capture_window_target()
    user32 = _mock_bound_window(monkeypatch, selected)
    frame = screen_capture.Image.new("RGB", (100, 80), (40, 80, 120))

    def print_window(*_args):
        setattr(user32, attribute, value)
        return frame

    monkeypatch.setattr(screen_capture, "_capture_window_with_print_window", print_window)
    metadata = {}
    with pytest.raises(screen_capture.VisionCaptureUnavailableError, match=reason):
        screen_capture.capture_target_png(
            target_kind="window", target_id=str(selected["target_id"]), metadata=metadata,
        )
    assert metadata == {}
    with pytest.raises(ValueError, match="closed image"):
        frame.getpixel((0, 0))


def test_black_display_capture_uses_the_selected_display_unchanged(monkeypatch) -> None:
    selected = {
        "kind": "display",
        "target_id": "display:one",
        "native_handle": 1,
        "bounds": {"x": -100, "y": 0, "width": 200, "height": 100},
    }
    calls: list[dict[str, object]] = []

    class FakeImageGrab:
        @staticmethod
        def grab(**kwargs):
            calls.append(kwargs)
            return screen_capture.Image.new("RGB", (200, 100), (0, 0, 0))

    monkeypatch.setattr(screen_capture, "available", lambda: True)
    monkeypatch.setattr(screen_capture, "resolve_capture_target", lambda *_args: selected)
    monkeypatch.setattr(screen_capture, "ImageGrab", FakeImageGrab)
    monkeypatch.setattr(
        screen_capture,
        "_target_user32",
        lambda: pytest.fail("display capture must not probe window status"),
    )

    data = screen_capture.capture_target_png(
        target_kind="display", target_id="display:one"
    )

    assert calls == [{"bbox": (-100, 0, 100, 100), "all_screens": True}]
    with _png_image(data) as image:
        assert image.size == (200, 100)
