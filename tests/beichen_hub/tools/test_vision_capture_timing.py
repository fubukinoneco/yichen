from __future__ import annotations

import json

import pytest

from core.beichen_hub.tools.vision_control import quick_capture_cli, screen_capture


def test_capture_segments_are_measured_with_a_mocked_grab(monkeypatch) -> None:
    moments = iter([10.0, 10.02, 10.06])
    target = {
        "kind": "display",
        "target_id": "display:one",
        "bounds": {"x": 0, "y": 0, "width": 100, "height": 80},
    }

    class FakeImageGrab:
        @staticmethod
        def grab(**_arguments):
            return screen_capture.Image.new("RGB", (100, 80), (30, 150, 90))

    monkeypatch.setattr(screen_capture, "available", lambda: True)
    monkeypatch.setattr(screen_capture, "resolve_capture_target", lambda *_args: target)
    monkeypatch.setattr(screen_capture, "ImageGrab", FakeImageGrab)
    monkeypatch.setattr(screen_capture.time, "perf_counter", lambda: next(moments))
    timing: dict[str, float] = {}
    data = screen_capture.capture_target_png(target_kind="display", target_id="display:one", timings=timing)
    assert data.startswith(b"\x89PNG\r\n\x1a\n")
    assert timing == pytest.approx({"capture_ms": 20, "encoding_ms": 40})


def test_capture_cli_emits_only_numeric_stderr_diagnostics(tmp_path, monkeypatch, capsys) -> None:
    moments = iter([10.0, 10.5])

    def capture(**arguments):
        arguments["timings"].update({"capture_ms": 120.5, "encoding_ms": 30.25, "text": "private"})
        return b"mock capture bytes"

    monkeypatch.setattr(quick_capture_cli.time, "perf_counter", lambda: next(moments))
    monkeypatch.setattr(quick_capture_cli, "capture_target_png", capture)
    output = tmp_path / "private-output.png"
    assert quick_capture_cli.main(["--output", str(output), "--diagnostics", "--target-id", "display:private"]) == 0
    streams = capsys.readouterr()
    assert "wrote 18 bytes" in streams.out
    assert json.loads(streams.err) == {
        "type": "vision_control.capture_timing",
        "capture_ms": 120.5,
        "encoding_ms": 30.25,
        "worker_local_ms": 500.0,
    }
    assert "private" not in streams.err


@pytest.mark.parametrize("value", [-1, 300_001, float("nan"), float("inf"), True, "10", None])
def test_diagnostic_values_must_be_finite_bounded_numbers(monkeypatch, capsys, value) -> None:
    monkeypatch.setattr(quick_capture_cli.time, "perf_counter", lambda: 11.0)
    quick_capture_cli._emit_capture_timing({"capture_ms": value, "encoding_ms": 20.0}, 10.0)
    assert capsys.readouterr().err == ""


def test_cache_stdout_contract_is_unchanged_when_timing_is_enabled(monkeypatch, capsys) -> None:
    moments = iter([10.0, 10.1])

    def cached(**arguments):
        arguments["timings"].update({"capture_ms": 25, "encoding_ms": 12})
        return {"path": "private-capture-path.png"}

    monkeypatch.setattr(quick_capture_cli.time, "perf_counter", lambda: next(moments))
    monkeypatch.setattr(quick_capture_cli, "capture_and_cache", cached)
    assert quick_capture_cli.main(["--cache", "--diagnostics"]) == 0
    streams = capsys.readouterr()
    assert streams.out == "private-capture-path.png\n"
    assert "private" not in streams.err
    assert json.loads(streams.err)["worker_local_ms"] == 100.0
