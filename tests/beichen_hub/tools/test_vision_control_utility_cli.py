from __future__ import annotations

from pathlib import Path
import hashlib
import json

import pytest

from core.beichen_hub.tools.vision_control import quick_capture_cli, utility_cli


def _roots(tmp_path: Path) -> tuple[Path, Path]:
    data_root = tmp_path / "data"
    resource_root = tmp_path / "runtime" / "_internal"
    data_root.mkdir()
    resource_root.mkdir(parents=True)
    return data_root, resource_root


def test_quick_capture_cache_is_forced_under_beichen_data_root(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    data_root, resource_root = _roots(tmp_path)
    observed: list[str] = []
    monkeypatch.setattr(
        utility_cli,
        "quick_capture_main",
        lambda arguments: observed.extend(arguments) or 0,
    )
    assert utility_cli.main([
        "quick-capture", "--data-root", str(data_root),
        "--resource-root", str(resource_root), "--cache-scope", "person-01",
        "--cache", "--resolution", "720p",
    ]) == 0
    cache_index = observed.index("--cache-root")
    assert Path(observed[cache_index + 1]) == (
        data_root / "runtime_state" / "vision-control" / "captures"
        / hashlib.sha256(b"person-01").hexdigest()[:32]
    )


def test_quick_capture_rejects_output_outside_beichen_data_root(
    tmp_path: Path,
) -> None:
    data_root, resource_root = _roots(tmp_path)
    with pytest.raises(SystemExit) as error:
        utility_cli.main([
            "quick-capture", "--data-root", str(data_root),
            "--resource-root", str(resource_root),
            "--output", str(tmp_path / "outside.png"),
        ])
    assert error.value.code == 2


def test_packaged_observation_utility_cannot_dispatch_input(tmp_path: Path) -> None:
    data_root, resource_root = _roots(tmp_path)
    arguments = [
        "--target-kind", "display", "--target-id", "display:primary",
        "--operation", "pointer_move", "--arguments-json", '{"x":1,"y":2}',
    ]
    with pytest.raises(SystemExit) as error:
        utility_cli.main(["input-control", "--data-root", str(data_root),
                          "--resource-root", str(resource_root), *arguments])
    assert error.value.code == 2


def test_legacy_input_is_not_discoverable_or_packaged() -> None:
    from importlib.util import find_spec
    from core.beichen_hub.tools import vision_control

    manifest = json.loads(Path(vision_control.__file__).with_name("manifest.json").read_text("utf-8"))
    assert all(script["module"] != "vision_control.input_control" for script in manifest["scripts"])
    assert not hasattr(vision_control, "execute_input_control")
    assert find_spec(f"{vision_control.__name__}.input_control") is None
    assert find_spec(f"{vision_control.__name__}.input_control_cli") is None


def test_target_catalog_stdout_is_ascii_json(
    monkeypatch: pytest.MonkeyPatch,
    capsys: pytest.CaptureFixture[str],
) -> None:
    monkeypatch.setattr(
        quick_capture_cli,
        "enumerate_capture_targets",
        lambda: {
            "displays": [{"target_id": "display:one", "label": "主显示器"}],
            "windows": [{"target_id": "window:one", "label": "测试窗口"}],
        },
    )

    assert quick_capture_cli.main(["--list-targets"]) == 0

    serialized = capsys.readouterr().out.strip()
    serialized.encode("ascii")
    catalog = json.loads(serialized)
    assert catalog["displays"][0]["label"] == "主显示器"
    assert catalog["windows"][0]["label"] == "测试窗口"
