"""Prove release arithmetic and display without building or changing package sources."""
import hashlib
import importlib
import json
from pathlib import Path
import shutil
import subprocess
import sys

import pytest


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/release"))
source = importlib.import_module("release_source_inputs")


@pytest.mark.parametrize(("version", "canonical", "display"), [
    ("0.0.0", "0.0.0", "0.00.00"),
    ("0.1.3", "0.1.3", "0.01.03"),
    (" 000.001.003 ", "0.1.3", "0.01.03"),
    ("12.34.56", "12.34.56", "12.34.56"),
    ("0.100.103", "0.100.103", "0.100.103"),
    ("0.1.3-preview.7+local.4", "0.1.3-preview.7+local.4", "0.01.03-preview.7+local.4"),
    ("9007199254740993.1.3", "9007199254740993.1.3", "9007199254740993.01.03"),
])
def test_normalization_and_display_keep_all_integer_segments(version, canonical, display):
    assert source.normalize_release_version(version) == canonical
    assert source.display_release_version(version) == display
    assert source.override_release_version(version) == canonical


@pytest.mark.parametrize("version", [None, True, 0.13, 1, "", "0.1", "0.1.3.4", "-1.2.3", "0.-1.3",
    "0.1.-3", "0.1.2e3", "v0.1.3", "V0.1.3", "+0.1.3", "0. 1.3", "\u0660.1.3", "0.1.3-", "0.1.3+"])
def test_policy_rejects_non_integer_triplets_without_coercion(version):
    for operation in (source.normalize_release_version, source.display_release_version, source.override_release_version):
        with pytest.raises(ValueError, match="release.version_invalid"):
            operation(version)


@pytest.mark.parametrize(("version", "kind", "expected"), [
    ("0.0.0", "internal", "0.0.1"),
    ("0.0.0", "formal", "0.0.1"),
    ("0.1.0", "formal", "0.1.1"),
    ("0.7.23", "internal", "0.7.24"),
    ("0.7.23", "formal", "0.7.24"),
    ("12.98.98", "formal", "12.98.99"),
    ("12.99.98", "internal", "12.99.99"),
])
def test_release_profiles_advance_only_patch_without_reset(version, kind, expected):
    assert source.bump_release_version(version, kind) == expected


@pytest.mark.parametrize(("version", "kind"), [
    ("0.7.99", "internal"), ("0.99.99", "formal"),
    ("0.100.3", "internal"), ("0.1.103", "formal"),
])
def test_bump_refuses_overflow_without_carry_or_truncation(version, kind):
    with pytest.raises(ValueError, match="release.version_manual_override_required"):
        source.bump_release_version(version, kind)
    assert source.override_release_version(version) == version


def test_special_versions_and_unknown_bump_kinds_require_explicit_choice():
    with pytest.raises(ValueError, match="release.version_special_requires_override"):
        source.bump_release_version("0.1.3-preview.7", "internal")
    for kind in ("major", "patch", "minor", "", None):
        with pytest.raises(ValueError, match="release.version_bump_invalid"):
            source.bump_release_version("0.1.3", kind)
    assert source.override_release_version("0.100.103-preview.7") == "0.100.103-preview.7"


@pytest.mark.parametrize(("action", "version", "display"), [
    ("current", "0.7.23", "0.07.23"),
    ("internal", "0.7.24", "0.07.24"),
    ("formal", "0.7.24", "0.07.24"),
    ("override", "0.100.103", "0.100.103"),
])
def test_cli_reads_one_version_source_and_only_prints_a_calculation(tmp_path, capsys, monkeypatch, action, version, display):
    package = tmp_path / "package.json"
    package_text = '{"version":"0.7.23","other":"preserved"}\n'
    package.write_text(package_text, encoding="utf-8")
    monkeypatch.setattr(source, "snapshot", lambda *_: pytest.fail("version calculation must not snapshot or build"))
    arguments = ["--root", str(tmp_path), "--release-version", action]
    if action == "override":
        arguments.extend(("--version", version))
    source.main(arguments)
    assert json.loads(capsys.readouterr().out) == {"version": version, "display_version": display}
    assert package.read_text(encoding="utf-8") == package_text
    assert sorted(path.name for path in tmp_path.iterdir()) == ["package.json"]


@pytest.mark.parametrize("arguments", [
    ["--release-version", "override"],
    ["--release-version", "internal", "--version", "0.1.3"],
    ["--version", "0.1.3"],
    ["--release-version", "current", "--check-version", "0.1.3"],
    ["--release-version", "formal", "--output", "unused.json"],
    ["--release-version", "internal", "--check", "unused.json"],
])
def test_cli_refuses_ambiguous_or_implicit_version_mutation(arguments):
    with pytest.raises(SystemExit) as error:
        source.main(arguments)
    assert error.value.code == 2


@pytest.mark.parametrize("mismatch", ["host", "component"])
def test_source_version_gate_rejects_stale_bundled_inspiration(monkeypatch, mismatch):
    version = source.read_json(ROOT / "package.json")["version"]
    manifest = ROOT / "components/system/yichen.inspiration_generator/workbench-plugin/yichen-plugin.json"
    original = source.read_json

    def read_json(path):
        data = original(path)
        if path == manifest:
            if mismatch == "host":
                data["compatible_host_versions"] = [version, "0.0.0"]
            else:
                data["dependencies"][0]["version"] = "0.0.0"
        return data

    monkeypatch.setattr(source, "read_json", read_json)
    with pytest.raises(ValueError, match="release.version_mismatch:.*workbench-plugin/yichen-plugin"):
        source.check_version(ROOT, version)


@pytest.mark.parametrize(("package", "label"), [
    ("beichen_hub", "beichen_sidecar"), ("yichen_llm_workbench", "llm_workbench_sidecar"),
])
def test_source_version_gate_rejects_stale_sidecar_metadata(monkeypatch, package, label):
    version = source.read_json(ROOT / "package.json")["version"]
    sidecar = ROOT / "core" / package / "sidecar.py"
    original = Path.read_text

    def read_text(path, *args, **kwargs):
        text = original(path, *args, **kwargs)
        if path == sidecar:
            text = text.replace(f'SIDECAR_VERSION = "{version}"', 'SIDECAR_VERSION = "0.0.0"')
        return text

    monkeypatch.setattr(Path, "read_text", read_text)
    with pytest.raises(ValueError, match=f"release.version_mismatch:{label}"):
        source.check_version(ROOT, version)


@pytest.mark.skipif(sys.platform != "win32", reason="verifier uses the Windows bundle layout")
def test_workbench_bundle_verifier_requires_current_or_explicit_historical_version(tmp_path):
    pwsh = shutil.which("pwsh")
    if not pwsh:
        pytest.skip("PowerShell 7 is required")
    bundle = tmp_path / "bundle"
    bundle.mkdir()
    payload = b"packaged sidecar fixture"
    (bundle / "entry.txt").write_bytes(payload)
    manifest = tmp_path / "manifest.json"
    row = {"path": "entry.txt", "length": len(payload), "sha256": hashlib.sha256(payload).hexdigest()}
    args = [pwsh, "-NoProfile", "-File", str(ROOT / "tools/sidecar/verify-llm-workbench-sidecar-manifest.ps1"),
            "-Bundle", str(bundle), "-ManifestPath", str(manifest)]
    current = source.read_json(ROOT / "package.json")["version"]
    historical = "0.2.0" if current != "0.2.0" else "0.1.9"
    for recorded, explicit, success in ((current, [], True), (historical, [], False),
                                         (historical, ["-ExpectedVersion", historical], True)):
        manifest.write_text(json.dumps({"schema_version": 1, "runtime_id": "llm-workbench-sidecar",
                                        "runtime_version": recorded, "files": [row]}), encoding="utf-8")
        result = subprocess.run(args + explicit, capture_output=True, text=True, encoding="utf-8", errors="replace")
        if success:
            assert result.returncode == 0, result.stderr
        else:
            assert result.returncode != 0 and "manifest identity is invalid" in result.stderr
