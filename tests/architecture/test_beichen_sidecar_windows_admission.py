from __future__ import annotations

from importlib.util import module_from_spec, spec_from_file_location
import json
from pathlib import Path
import sys
from types import ModuleType

import pytest


ROOT = Path(__file__).resolve().parents[2]


@pytest.fixture
def entry():
    spec = spec_from_file_location("_beichen_entry_test", ROOT / "tools/sidecar/beichen-sidecar-entry.py")
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@pytest.mark.parametrize(
    ("platform", "machine", "expected"),
    [
        ((10, 0, 19045, 2, 1), None, "required"),
        ((10, 0, 21999, 2, 1), None, "required"),
        ((10, 0, 22000, 2, 1), 0x8664, None),
        ((10, 0, 26200, 2, 1), 0x8664, None),
        ((10, 0, 28000, 2, 1), 0x8664, None),
        ((10, 0, 26100, 2, 2), None, "required"),
        ((10, 0, 26100, 2, 3), None, "required"),
        ((10, 0, 26100, 2, 1), 0xAA64, "required"),
        ((10, 0, 26100, 2, 1), 0x014C, "required"),
        ((10, 0, 26100, 2, 1), None, "detection_unavailable"),
        ((10, 0, 26100, 2, 0), None, "detection_unavailable"),
        ((10, 0, 26100, 0, 1), None, "detection_unavailable"),
        (None, None, "detection_unavailable"),
    ],
)
def test_windows_admission_policy(entry, monkeypatch, platform, machine, expected):
    monkeypatch.setattr(entry, "_windows_version", lambda: platform)
    monkeypatch.setattr(entry, "_native_machine", lambda: machine)
    rejection = None if expected is None else f"maintenance.platform.windows_11_x64_{expected}"
    assert entry._windows_021_maintenance_rejection() == rejection


def test_frozen_021_refuses_without_importing_the_data_reader(entry, monkeypatch, capsys):
    monkeypatch.setattr(sys, "platform", "win32")
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "_yichen_windows_021_only", True, raising=False)
    monkeypatch.setattr(sys, "argv", ["isolated-sidecar.exe", "--maintenance-inspect", "unopened-data-root"])
    monkeypatch.setitem(sys.modules, "core.beichen_hub.maintenance_inspect", None)
    monkeypatch.setattr(entry, "_windows_version", lambda: (10, 0, 19045, 2, 1))

    def fail_if_called():
        pytest.fail("unsupported OS must be rejected before probing architecture")

    monkeypatch.setattr(entry, "_native_machine", fail_if_called)
    assert entry.main() == 2
    assert json.loads(capsys.readouterr().out) == {
        "schema_version": 1,
        "read_only": True,
        "supported": False,
        "block_reasons": [entry.WINDOWS_11_X64_REQUIRED],
    }


@pytest.mark.parametrize(
    ("platform", "frozen", "marker", "expect_probe"),
    [("win32", True, True, True), ("win32", False, True, False),
     ("win32", True, False, False), ("linux", True, True, False)],
)
def test_allowed_and_other_packaging_modes_keep_the_existing_protocol(
    entry, monkeypatch, platform, frozen, marker, expect_probe,
):
    monkeypatch.setattr(sys, "platform", platform)
    monkeypatch.setattr(sys, "frozen", frozen, raising=False)
    monkeypatch.setattr(sys, "_yichen_windows_021_only", marker, raising=False)
    monkeypatch.setattr(sys, "argv", ["sidecar", "--maintenance-inspect", "specimen"])
    reader = ModuleType("core.beichen_hub.maintenance_inspect")
    calls = []

    def inspect(args):
        calls.append(args)
        return 7

    reader.main = inspect
    monkeypatch.setitem(sys.modules, reader.__name__, reader)
    monkeypatch.setattr(entry, "_windows_021_maintenance_rejection", lambda: calls.append("probe"))
    assert entry.main() == 7
    expected = ["probe"] if expect_probe else []
    assert calls == [*expected, ["specimen"]]
