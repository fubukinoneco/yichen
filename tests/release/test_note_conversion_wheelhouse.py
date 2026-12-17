from dataclasses import replace
import hashlib
from pathlib import Path
import tomllib

import pytest
from packaging.requirements import Requirement
from packaging.utils import canonicalize_name

from tools.sidecar import note_conversion_wheels as note_wheels


ROOT = Path(__file__).resolve().parents[2]


def test_note_wheels_are_not_part_of_the_lean_workbench_lock():
    wheels = {wheel.name: wheel.version for wheel in note_wheels.load_lock()}
    common = (ROOT / "tools/sidecar/requirements-sidecar-build.lock").read_text(encoding="utf-8").lower()
    project = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"]
    base = {canonicalize_name(Requirement(requirement).name) for requirement in project["dependencies"]}
    note_extra = {requirement.lower() for requirement in project["optional-dependencies"]["note-conversion"]}
    assert set(wheels) == {"charset-normalizer", "opencv-python-headless", "pillow-heif", "pymupdf", "reportlab",
                           "resvg-py", "vtracer"}
    assert "numpy==2.3.5" in common and "pillow==12.0.0" in common
    assert all(f"{name}==" not in common for name in wheels)
    assert base.isdisjoint(wheels)
    assert note_extra == {f"{name}=={version}" for name, version in wheels.items() if name != "charset-normalizer"}


@pytest.fixture
def cache(tmp_path, monkeypatch):
    monkeypatch.setattr(note_wheels, "CACHE", tmp_path)
    pin = note_wheels.load_lock()[0]
    payload = b"contents of a pinned wheel"
    wheel = replace(pin, size_bytes=len(payload), sha256=hashlib.sha256(payload).hexdigest())
    source = tmp_path / "existing"
    source.mkdir()
    (source / wheel.filename).write_bytes(payload)
    return wheel, payload, source, tmp_path / "build-input"


def test_prepare_reuses_exact_input_and_verifies_retained_copy(cache, monkeypatch):
    wheel, payload, source, target = cache

    def no_network(*args, **kwargs):
        pytest.fail("Offline preparation attempted network access")

    monkeypatch.setattr(note_wheels, "build_opener", no_network)
    note_wheels.prepare(target, (wheel,), reuse_from=source)
    assert (target / wheel.filename).read_bytes() == payload
    note_wheels.prepare(target, (wheel,))
    assert (target / wheel.filename).stat().st_nlink == 1
    assert list(target.iterdir()) == [target / wheel.filename]


def test_prepare_refuses_same_size_corruption_without_publishing(cache):
    wheel, payload, source, target = cache
    corrupted = bytes([payload[0] ^ 1]) + payload[1:]
    original = source / wheel.filename
    original.write_bytes(corrupted)
    with pytest.raises(ValueError, match="SHA-256 mismatch"):
        note_wheels.prepare(target, (wheel,), reuse_from=source)
    assert not list(target.iterdir())
    assert original.read_bytes() == corrupted
    assert not list(target.parent.glob(".note-wheels-*"))


def test_inventory_rejects_missing_foreign_and_wrong_length_inputs(cache):
    wheel, payload, _, target = cache
    target.mkdir()
    with pytest.raises(ValueError, match="inventory mismatch"):
        note_wheels.check_shape(target, (wheel,))
    (target / wheel.filename).write_bytes(payload[:-1])
    with pytest.raises(ValueError, match="Invalid file or length"):
        note_wheels.check_shape(target, (wheel,))
    (target / "unexpected.whl").touch()
    with pytest.raises(ValueError, match="extra=\\['unexpected.whl'\\]"):
        note_wheels.check_shape(target, (wheel,))


def test_installer_uses_only_hash_bound_local_files(cache, monkeypatch):
    wheel, _, source, _ = cache
    monkeypatch.setattr(note_wheels.sys, "prefix", "isolated")
    monkeypatch.setattr(note_wheels.sys, "version_info", (3, 13, 9))
    monkeypatch.setattr(note_wheels.sysconfig, "get_platform", lambda: "win-amd64")
    monkeypatch.setenv("PIP_REQUIREMENT", "must-not-be-read")
    monkeypatch.setenv("PIP_INDEX_URL", "must-not-be-queried")
    calls = []

    def capture(cmd, **kwargs):
        pins = Path(cmd[cmd.index("--requirement") + 1])
        calls.append((cmd, kwargs, pins, pins.read_text(encoding="ascii")))

    monkeypatch.setattr(note_wheels.subprocess, "run", capture)
    note_wheels.install(source, (wheel,))
    (command, opts, pins, content), = calls
    assert {"--no-deps", "--no-index", "--require-hashes", "--force-reinstall", "--no-cache-dir"}.issubset(command)
    assert command[command.index("--find-links") + 1] == source.as_uri()
    assert content == f"{wheel.name}=={wheel.version} --hash=sha256:{wheel.sha256}\n"
    assert not pins.exists()
    assert {k for k in opts["env"] if k.upper().startswith("PIP_")} == {"PIP_CONFIG_FILE"}
    assert opts["check"] is True


def test_candidate_wheelhouse_is_forwarded_only_to_beichen():
    builder = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(encoding="utf-8")
    beichen = (ROOT / "tools/sidecar/build-beichen-sidecar.ps1").read_text(encoding="utf-8")
    workbench = (ROOT / "tools/sidecar/build-llm-workbench-sidecar.ps1").read_text(encoding="utf-8")
    workbench_spec = (ROOT / "tools/sidecar/llm-workbench-sidecar.spec").read_text(encoding="utf-8")
    assert builder.index("check-shape") < builder.index("$sourceSnapshot = $null") < builder.index("Write-BuildPhase 'frontend'")
    assert 'build-beichen-sidecar.ps1") -NoteConversionWheelhouse $NoteConversionWheelhouse' in builder
    assert "note_conversion_wheels.py') install --wheelhouse $noteWheels" in beichen
    assert "note_conversion_wheels.py" not in workbench
    assert '"core.shared.note_conversion",' in workbench_spec
