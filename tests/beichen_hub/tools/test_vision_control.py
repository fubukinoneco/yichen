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
from vision_control import input_control  # noqa: E402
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
    assert "按需调用 yichen.vision_control.capture" in result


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


def test_active_prompt_is_not_user_speech_and_full_control_appends_shortcuts() -> None:
    settings = VisionControlSettings(enabled=True, mode_name="full_control")
    result = render_module_prompt(settings, active=True)
    assert "不是用户发言" in result
    assert "仅在确有必要时通知用户" in result
    assert "yichen.vision_control.pointer_click" in result
    assert "【控制模式快捷指令】" in result
    assert "全控模式" not in result
    assert "全局坐标" in result


def test_pointer_coordinates_are_mapped_from_captured_frame_to_target() -> None:
    point = input_control._relative_point(  # noqa: SLF001
        {"x": 50, "y": 25, "frame_width": 100, "frame_height": 50},
        {"x": -100, "y": 200, "width": 200, "height": 100},
    )
    assert point == (0, 250)


def test_window_input_refuses_to_focus_a_different_window() -> None:
    class FakeUser32:
        @staticmethod
        def GetForegroundWindow() -> int:
            return 200

        @staticmethod
        def IsWindow(_handle: int) -> bool:
            return True

        @staticmethod
        def IsIconic(_handle: int) -> bool:
            return False

    target = {"kind": "window", "native_handle": 100, "bounds": {}}
    try:
        input_control._validate_focus(target, FakeUser32())  # noqa: SLF001
    except input_control.VisionInputTargetNotFocusedError as error:
        assert str(error) == "vision_control.target_not_focused"
    else:
        raise AssertionError("mismatched foreground window must be rejected")


def test_display_keyboard_requires_foreground_window_mostly_on_target(monkeypatch) -> None:
    class FakeUser32:
        @staticmethod
        def GetForegroundWindow() -> int:
            return 200

        @staticmethod
        def IsWindow(_handle: int) -> bool:
            return True

        @staticmethod
        def IsIconic(_handle: int) -> bool:
            return False

    monkeypatch.setattr(
        input_control,
        "_rect_for_window",
        lambda _user32, _handle: {"x": 900, "y": 0, "width": 400, "height": 400},
    )
    target = {
        "kind": "display",
        "bounds": {"x": 0, "y": 0, "width": 1000, "height": 800},
    }
    try:
        input_control._validate_focus(target, FakeUser32())  # noqa: SLF001
    except input_control.VisionInputTargetNotFocusedError:
        pass
    else:
        raise AssertionError("foreground window mostly outside the display must be rejected")


def test_display_text_input_executes_only_after_focus_fence(monkeypatch) -> None:
    target = {
        "kind": "display",
        "target_id": "display:one",
        "native_handle": 1,
        "bounds": {"x": 0, "y": 0, "width": 1000, "height": 800},
    }
    events: list[str] = []
    monkeypatch.setattr(input_control, "resolve_capture_target", lambda *_args: target)
    monkeypatch.setattr(input_control, "read_display_target", lambda *_args: target)
    monkeypatch.setattr(input_control, "_user32", lambda: object())
    monkeypatch.setattr(input_control, "_validate_focus", lambda *_args: events.append("focus"))
    monkeypatch.setattr(input_control, "_send_inputs", lambda _user32, _inputs: events.append("send"))
    result = input_control.execute_input_control(
        "display", "display:one", "text_input", {"text": "hello"}
    )
    assert result == {"ok": True, "operation": "text_input", "target_kind": "display", "executed_input_events": 10}
    assert events == ["focus", "send"] * 5


def test_display_pointer_is_bounded_without_requiring_foreground_window(monkeypatch) -> None:
    target = {
        "kind": "display",
        "target_id": "display:one",
        "native_handle": 1,
        "bounds": {"x": 0, "y": 0, "width": 1000, "height": 800},
    }
    events: list[str] = []
    monkeypatch.setattr(input_control, "resolve_capture_target", lambda *_args: target)
    monkeypatch.setattr(input_control, "read_display_target", lambda *_args: target)
    monkeypatch.setattr(input_control, "_user32", lambda: object())
    monkeypatch.setattr(
        input_control,
        "_validate_focus",
        lambda *_args: (_ for _ in ()).throw(AssertionError("display pointer must not need focus")),
    )
    monkeypatch.setattr(input_control, "_move_pointer", lambda _user32, _point: events.append("move"))
    monkeypatch.setattr(input_control, "_absolute_point", lambda _user32, _point: (0, 0))
    result = input_control.execute_input_control(
        "display",
        "display:one",
        "pointer_move",
        {"x": 10, "y": 20, "frame_width": 100, "frame_height": 80},
    )
    assert result["ok"] is True
    assert events == ["move"]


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


def _mock_window_geometry(monkeypatch, selected, client_bounds=None) -> None:
    monkeypatch.setattr(screen_capture, "_target_user32", lambda: object())
    monkeypatch.setattr(screen_capture, "read_window_bounds", lambda *_: dict(selected["bounds"]))
    monkeypatch.setattr(screen_capture, "read_window_process_id", lambda *_: selected["process_id"])
    monkeypatch.setattr(
        screen_capture, "read_window_client_bounds", lambda *_: dict(client_bounds or selected["bounds"]),
    )


def test_normal_window_native_capture_does_not_fallback(monkeypatch) -> None:
    selected = _capture_window_target(x=-90, y=70, width=130, height=120)
    client = {"x": -80, "y": 100, "width": 100, "height": 80}
    _mock_window_geometry(monkeypatch, selected, client)
    calls: list[dict[str, object]] = []

    class FakeImageGrab:
        @staticmethod
        def grab(**kwargs):
            calls.append(kwargs)
            return screen_capture.Image.new("RGB", (100, 80), (40, 80, 120))

    monkeypatch.setattr(screen_capture, "available", lambda: True)
    monkeypatch.setattr(screen_capture, "resolve_capture_target", lambda *_args: selected)
    monkeypatch.setattr(screen_capture, "ImageGrab", FakeImageGrab)
    monkeypatch.setattr(screen_capture, "_window_class_name", lambda _handle: "OtherWindowClass")
    monkeypatch.setattr(
        screen_capture,
        "_capture_window_with_print_window",
        lambda _target: (_ for _ in ()).throw(AssertionError("non-Firefox must use Pillow")),
    )
    monkeypatch.setattr(
        screen_capture,
        "enumerate_capture_targets",
        lambda **_kwargs: (_ for _ in ()).throw(AssertionError("normal window must not enumerate displays")),
    )

    metadata = {}
    data = screen_capture.capture_target_png(
        target_kind="window", target_id=str(selected["target_id"]), target=(50, 40), metadata=metadata,
    )

    assert calls == [{"window": 100}]
    assert metadata["target"]["bounds"] == selected["bounds"]
    assert metadata["target"]["frame_geometry"] == {"kind": "client", "bounds": client}
    assert (metadata["frame_width"], metadata["frame_height"]) == (50, 40)
    with _png_image(data) as image:
        assert image.size == (50, 40)
        assert image.getpixel((25, 20)) == (40, 80, 120)


def test_firefox_window_uses_print_window_capture(monkeypatch) -> None:
    selected = _capture_window_target()
    _mock_window_geometry(monkeypatch, selected)
    printed: list[dict[str, object]] = []

    class FakeImageGrab:
        @staticmethod
        def grab(**_kwargs):
            raise AssertionError("Firefox must not use Pillow's window GDI capture")

    def print_window(target):
        printed.append(target)
        return screen_capture.Image.new("RGB", (100, 80), (20, 160, 70))

    monkeypatch.setattr(screen_capture, "available", lambda: True)
    monkeypatch.setattr(screen_capture, "resolve_capture_target", lambda *_args: dict(selected))
    monkeypatch.setattr(screen_capture, "ImageGrab", FakeImageGrab)
    monkeypatch.setattr(
        screen_capture,
        "_window_class_name",
        lambda _handle: screen_capture.FIREFOX_WINDOW_CLASS,
    )
    monkeypatch.setattr(screen_capture, "_capture_window_with_print_window", print_window)

    metadata = {}
    data = screen_capture.capture_target_png(
        target_kind="window", target_id=str(selected["target_id"]), metadata=metadata,
    )

    assert printed == [selected]
    assert metadata["target"]["frame_geometry"] == {"kind": "bounds"}
    with _png_image(data) as image:
        assert image.size == (100, 80)
        assert image.getpixel((50, 40)) == (20, 160, 70)


def test_firefox_print_window_failure_uses_visible_bounds_fallback(monkeypatch) -> None:
    selected = _capture_window_target()
    _mock_window_geometry(monkeypatch, selected)
    calls: list[dict[str, object]] = []

    class FakeImageGrab:
        @staticmethod
        def grab(**kwargs):
            calls.append(kwargs)
            if "window" in kwargs:
                raise AssertionError("Firefox must not retry Pillow's window GDI capture")
            return screen_capture.Image.new("RGB", (100, 80), (30, 120, 210))

    monkeypatch.setattr(screen_capture, "available", lambda: True)
    monkeypatch.setattr(screen_capture, "resolve_capture_target", lambda *_args: dict(selected))
    monkeypatch.setattr(screen_capture, "ImageGrab", FakeImageGrab)
    monkeypatch.setattr(
        screen_capture,
        "_window_class_name",
        lambda _handle: screen_capture.FIREFOX_WINDOW_CLASS,
    )
    monkeypatch.setattr(screen_capture, "_capture_window_with_print_window", lambda _target: None)
    monkeypatch.setattr(
        screen_capture,
        "enumerate_capture_targets",
        lambda **_kwargs: {
            "displays": [{"bounds": {"x": 0, "y": 0, "width": 1920, "height": 1080}}]
        },
    )

    data = screen_capture.capture_target_png(
        target_kind="window", target_id=str(selected["target_id"])
    )

    assert calls == [{"bbox": (10, 20, 110, 100), "all_screens": True}]
    with _png_image(data) as image:
        assert image.getpixel((50, 40)) == (30, 120, 210)


def test_firefox_black_print_window_capture_uses_visible_bounds_fallback(monkeypatch) -> None:
    selected = _capture_window_target()
    _mock_window_geometry(monkeypatch, selected)
    calls: list[dict[str, object]] = []

    class FakeImageGrab:
        @staticmethod
        def grab(**kwargs):
            calls.append(kwargs)
            return screen_capture.Image.new("RGB", (100, 80), (90, 180, 30))

    monkeypatch.setattr(screen_capture, "available", lambda: True)
    monkeypatch.setattr(screen_capture, "resolve_capture_target", lambda *_args: dict(selected))
    monkeypatch.setattr(screen_capture, "ImageGrab", FakeImageGrab)
    monkeypatch.setattr(
        screen_capture,
        "_window_class_name",
        lambda _handle: screen_capture.FIREFOX_WINDOW_CLASS,
    )
    monkeypatch.setattr(
        screen_capture,
        "_capture_window_with_print_window",
        lambda _target: screen_capture.Image.new("RGB", (100, 80), (0, 0, 0)),
    )
    monkeypatch.setattr(
        screen_capture,
        "enumerate_capture_targets",
        lambda **_kwargs: {
            "displays": [{"bounds": {"x": 0, "y": 0, "width": 1920, "height": 1080}}]
        },
    )

    data = screen_capture.capture_target_png(
        target_kind="window", target_id=str(selected["target_id"])
    )

    assert calls == [{"bbox": (10, 20, 110, 100), "all_screens": True}]
    with _png_image(data) as image:
        assert image.getpixel((50, 40)) == (90, 180, 30)


@pytest.mark.parametrize(
    "print_window_failure",
    [0, OSError("print window failed")],
    ids=["false", "exception"],
)
def test_print_window_failure_releases_native_resources(
    monkeypatch, print_window_failure
) -> None:
    selected = _capture_window_target()
    calls: list[tuple[str, tuple[object, ...]]] = []
    backing = ctypes.create_string_buffer(100 * 80 * 4)

    class FakeFunction:
        def __init__(self, name, callback):
            self.name = name
            self.callback = callback

        def __call__(self, *args):
            calls.append((self.name, args))
            return self.callback(*args)

    def print_window(*_args):
        if isinstance(print_window_failure, BaseException):
            raise print_window_failure
        return print_window_failure

    class FakeUser32:
        GetDC = FakeFunction("GetDC", lambda *_args: 100)
        ReleaseDC = FakeFunction("ReleaseDC", lambda *_args: 1)
        PrintWindow = FakeFunction("PrintWindow", print_window)

    class FakeGdi32:
        CreateCompatibleDC = FakeFunction("CreateCompatibleDC", lambda *_args: 200)

        @staticmethod
        def _create_dib_section(*args):
            bits = ctypes.cast(args[3], ctypes.POINTER(ctypes.c_void_p))
            bits[0] = ctypes.c_void_p(ctypes.addressof(backing))
            return 300

        CreateDIBSection = FakeFunction("CreateDIBSection", _create_dib_section)
        SelectObject = FakeFunction("SelectObject", lambda *_args: 400)
        DeleteObject = FakeFunction("DeleteObject", lambda *_args: 1)
        DeleteDC = FakeFunction("DeleteDC", lambda *_args: 1)

    monkeypatch.setattr(screen_capture, "MODULE_PLATFORM", "Windows")
    monkeypatch.setattr(
        screen_capture,
        "_load_windows_capture_apis",
        lambda: (FakeUser32(), FakeGdi32()),
    )

    assert screen_capture._capture_window_with_print_window(selected) is None
    assert [name for name, _args in calls] == [
        "GetDC",
        "CreateCompatibleDC",
        "CreateDIBSection",
        "SelectObject",
        "PrintWindow",
        "SelectObject",
        "DeleteObject",
        "DeleteDC",
        "ReleaseDC",
    ]
    print_call = next(args for name, args in calls if name == "PrintWindow")
    assert print_call[2] == screen_capture.PW_RENDERFULLCONTENT


def test_black_window_native_capture_uses_visible_bounds_fallback(monkeypatch) -> None:
    selected = _capture_window_target()
    _mock_window_geometry(monkeypatch, selected)
    resolve_count = 0
    calls: list[dict[str, object]] = []

    def resolve(*_args):
        nonlocal resolve_count
        resolve_count += 1
        return dict(selected)

    class FakeImageGrab:
        @staticmethod
        def grab(**kwargs):
            calls.append(kwargs)
            if "window" in kwargs:
                return screen_capture.Image.new("RGB", (100, 80), (0, 0, 0))
            return screen_capture.Image.new("RGB", (100, 80), (180, 30, 20))

    monkeypatch.setattr(screen_capture, "available", lambda: True)
    monkeypatch.setattr(screen_capture, "resolve_capture_target", resolve)
    monkeypatch.setattr(screen_capture, "ImageGrab", FakeImageGrab)
    monkeypatch.setattr(
        screen_capture,
        "enumerate_capture_targets",
        lambda **_kwargs: {
            "displays": [
                {"bounds": {"x": 0, "y": 0, "width": 1920, "height": 1080}}
            ]
        },
    )

    data = screen_capture.capture_target_png(
        target_kind="window", target_id=str(selected["target_id"])
    )

    assert resolve_count == 2
    assert calls == [
        {"window": 100},
        {"bbox": (10, 20, 110, 100), "all_screens": True},
    ]
    with _png_image(data) as image:
        assert image.getpixel((50, 40)) == (180, 30, 20)


def test_black_window_partial_negative_bounds_are_padded_to_window_frame(monkeypatch) -> None:
    selected = _capture_window_target(x=-50, y=-20, width=100, height=80)
    _mock_window_geometry(monkeypatch, selected)
    calls: list[dict[str, object]] = []

    class FakeImageGrab:
        @staticmethod
        def grab(**kwargs):
            calls.append(kwargs)
            if "window" in kwargs:
                return screen_capture.Image.new("RGB", (100, 80), (0, 0, 0))
            return screen_capture.Image.new("RGB", (50, 60), (20, 100, 200))

    monkeypatch.setattr(screen_capture, "available", lambda: True)
    monkeypatch.setattr(screen_capture, "resolve_capture_target", lambda *_args: dict(selected))
    monkeypatch.setattr(screen_capture, "ImageGrab", FakeImageGrab)
    monkeypatch.setattr(
        screen_capture,
        "enumerate_capture_targets",
        lambda **_kwargs: {
            "displays": [{"bounds": {"x": 0, "y": 0, "width": 100, "height": 100}}]
        },
    )

    metadata = {}
    data = screen_capture.capture_target_png(
        target_kind="window", target_id=str(selected["target_id"]), metadata=metadata,
    )

    assert calls[1] == {"bbox": (0, 0, 50, 60), "all_screens": True}
    assert metadata["target"]["bounds"] == selected["bounds"]
    assert metadata["target"]["frame_geometry"] == {"kind": "bounds"}
    with _png_image(data) as image:
        assert image.size == (100, 80)
        assert image.getpixel((49, 19)) == (0, 0, 0)
        assert image.getpixel((50, 20)) == (20, 100, 200)
        assert image.getpixel((99, 79)) == (20, 100, 200)


def test_black_window_fallback_rejects_target_that_disappears(monkeypatch) -> None:
    selected = _capture_window_target()
    _mock_window_geometry(monkeypatch, selected)
    resolve_count = 0

    def resolve(*_args):
        nonlocal resolve_count
        resolve_count += 1
        if resolve_count == 1:
            return selected
        raise RuntimeError("window disappeared")

    class FakeImageGrab:
        @staticmethod
        def grab(**_kwargs):
            return screen_capture.Image.new("RGB", (100, 80), (0, 0, 0))

    monkeypatch.setattr(screen_capture, "available", lambda: True)
    monkeypatch.setattr(screen_capture, "resolve_capture_target", resolve)
    monkeypatch.setattr(screen_capture, "ImageGrab", FakeImageGrab)

    try:
        screen_capture.capture_target_png(
            target_kind="window", target_id=str(selected["target_id"])
        )
    except screen_capture.VisionCaptureUnavailableError as error:
        assert str(error) == "vision_control.capture_target_changed"
    else:
        raise AssertionError("a disappeared fallback target must be rejected")
    assert resolve_count == 2


def test_pillow_dpi_size_mismatch_uses_outer_frame_without_guessing_scale(monkeypatch) -> None:
    selected = _capture_window_target(x=-120, y=20, width=150, height=120)
    client = {"x": -112, "y": 50, "width": 134, "height": 82}
    _mock_window_geometry(monkeypatch, selected, client)
    calls = []

    def grab(**kwargs):
        calls.append(kwargs)
        if "window" in kwargs:
            return screen_capture.Image.new("RGB", (107, 66), (40, 80, 120))
        return screen_capture.Image.new("RGB", (150, 120), (20, 160, 70))

    monkeypatch.setattr(screen_capture, "available", lambda: True)
    monkeypatch.setattr(screen_capture, "resolve_capture_target", lambda *_: selected)
    monkeypatch.setattr(screen_capture, "_window_class_name", lambda _: None)
    monkeypatch.setattr(screen_capture.ImageGrab, "grab", grab)
    monkeypatch.setattr(
        screen_capture, "enumerate_capture_targets",
        lambda **_: {"displays": [{"bounds": {"x": -1920, "y": 0, "width": 3840, "height": 1080}}]},
    )
    metadata = {}
    data = screen_capture.capture_target_png(
        target_kind="window", target_id=str(selected["target_id"]), metadata=metadata,
    )
    assert calls == [{"window": 100}, {"bbox": (-120, 20, 30, 140), "all_screens": True}]
    assert metadata["target"]["bounds"] == selected["bounds"]
    assert metadata["target"]["frame_geometry"] == {"kind": "bounds"}
    with _png_image(data) as image:
        assert image.size == (150, 120)
        assert image.getpixel((0, 0)) == (20, 160, 70)


def test_capture_rejects_client_rect_change_during_grab_even_with_stable_outer_frame(monkeypatch) -> None:
    selected = _capture_window_target(width=150, height=120)
    client = {"x": 18, "y": 50, "width": 134, "height": 82}
    _mock_window_geometry(monkeypatch, selected, client)

    def grab(**_):
        client["y"] += 3
        return screen_capture.Image.new("RGB", (134, 82), (40, 80, 120))

    monkeypatch.setattr(screen_capture, "available", lambda: True)
    monkeypatch.setattr(screen_capture, "resolve_capture_target", lambda *_: selected)
    monkeypatch.setattr(screen_capture, "_window_class_name", lambda _: None)
    monkeypatch.setattr(screen_capture.ImageGrab, "grab", grab)
    metadata = {}
    with pytest.raises(screen_capture.VisionCaptureUnavailableError, match="capture_target_changed"):
        screen_capture.capture_target_png(
            target_kind="window", target_id=str(selected["target_id"]), metadata=metadata,
        )
    assert metadata == {}


def test_black_display_capture_never_uses_window_fallback(monkeypatch) -> None:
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
        "enumerate_capture_targets",
        lambda **_kwargs: (_ for _ in ()).throw(AssertionError("display capture must not fallback")),
    )

    data = screen_capture.capture_target_png(
        target_kind="display", target_id="display:one"
    )

    assert calls == [{"bbox": (-100, 0, 100, 100), "all_screens": True}]
    with _png_image(data) as image:
        assert image.size == (200, 100)
