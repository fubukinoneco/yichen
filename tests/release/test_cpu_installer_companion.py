"""Bounded synthetic packaging contracts; no product EXE, installation or model execution."""
from copy import deepcopy
import hashlib
import importlib
import json
from pathlib import Path
import struct
import sys
import zipfile

import pytest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/release"))
cpu = importlib.import_module("installer_cpu_companion")
publisher = importlib.import_module("publish_internal_release")
source = importlib.import_module("release_source_inputs")


def fixture(tmp_path):
    candidate = tmp_path / "candidate"
    candidate.mkdir()
    files = {f"{root}/fixture.bin": b"inert locked CPU fixture" * 16 for root in cpu.CPU_ROOTS}
    files["yichen.exe"] = b"inert core fixture, never executed"
    manifest = {"schema_version": 2, "package_profile": "internal", "release_channel": "internal",
                "temporary_auth_bypass_capable": False, "build_id": "a" * 64, "program_files": []}
    for name, raw in files.items():
        path = candidate / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(raw)
        manifest["program_files"].append({"path": name, "size_bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()})
    source.write_new_json(candidate / "yichen-release-manifest.json", manifest)
    return candidate, manifest, files, tmp_path / "installer.exe"


def compiled(manifest, metadata):
    return {"package_profile": "internal", "release_channel": "internal", "build_id": manifest["build_id"], "cpu_data_companion": metadata}


def test_real_writer_keeps_only_exact_cpu_files_and_uses_zip64_deterministically(tmp_path, monkeypatch):
    candidate, manifest, files, installer = fixture(tmp_path)
    # Exercise genuine ZIP64 central/local headers without allocating multi-gigabyte fixtures.
    monkeypatch.setattr(zipfile, "ZIP64_LIMIT", 32)
    output = Path(str(installer) + cpu.SUFFIX)
    metadata = cpu.create_companion(candidate, output, assets_local_only=True)
    assert metadata["file_count"] == 2
    assert metadata["uncompressed_bytes"] == sum(len(raw) for name, raw in files.items() if cpu.is_cpu_path(name))
    assert metadata["public_redistribution_approved"] is False and metadata["model_inference_tested"] is False
    raw = output.read_bytes()
    assert b"PK\x06\x06" in raw and b"PK\x06\x07" in raw
    assert struct.unpack_from("<H", raw, 4)[0] == 45
    with zipfile.ZipFile(output) as archive:
        assert set(archive.namelist()) == {name for name in files if cpu.is_cpu_path(name)}
        for info in archive.infolist():
            assert info.file_size == len(files[info.filename])
            assert archive.read(info) == files[info.filename]
            assert info.compress_type == zipfile.ZIP_DEFLATED
    second = tmp_path / ("second.exe" + cpu.SUFFIX)
    other = cpu.create_companion(candidate, second, assets_local_only=True)
    assert other["sha256"] == metadata["sha256"]
    assert cpu.companion_binding(compiled(manifest, metadata), installer, manifest) == metadata
    assert not (candidate / "data").exists()


@pytest.mark.parametrize("change", ["no_approval", "test", "official", "source_changed", "missing_root", "alias", "traversal"])
def test_creation_refuses_unapproved_or_nonexact_sources(tmp_path, change):
    candidate, manifest, files, installer = fixture(tmp_path)
    if change in {"test", "official"}:
        manifest["package_profile"] = change
    elif change == "source_changed":
        name = next(name for name in files if cpu.is_cpu_path(name))
        (candidate / name).write_bytes(b"X" * len(files[name]))
    elif change == "missing_root":
        manifest["program_files"] = [row for row in manifest["program_files"] if not row["path"].startswith(cpu.CPU_ROOTS[1])]
    elif change == "alias":
        manifest["program_files"].append({"path": "elsewhere/sovits-native/held.txt", "size_bytes": 1, "sha256": "b" * 64})
    elif change == "traversal":
        manifest["program_files"][0]["path"] = cpu.CPU_ROOTS[0] + "/../escape.bin"
    (candidate / "yichen-release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    with pytest.raises(ValueError, match="release.cpu_companion"):
        cpu.create_companion(candidate, Path(str(installer) + cpu.SUFFIX), assets_local_only=change != "no_approval")


def test_create_only_output_and_core_bytes_are_never_overwritten(tmp_path):
    candidate, _, files, installer = fixture(tmp_path)
    output = Path(str(installer) + cpu.SUFFIX)
    output.write_bytes(b"held existing archive")
    with pytest.raises(ValueError, match="create_only"):
        cpu.create_companion(candidate, output, assets_local_only=True)
    assert output.read_bytes() == b"held existing archive"
    assert (candidate / "yichen.exe").read_bytes() == files["yichen.exe"]


@pytest.mark.parametrize("key,value", [("file_suffix", "/elsewhere.zip"), ("build_id", "c" * 64), ("length", True),
    ("length", 1.5), ("length", 1 << 64), ("schema_version", True), ("file_count", 3),
    ("uncompressed_bytes", 1 << 32), ("public_redistribution_approved", True), ("model_inference_tested", True)])
def test_companion_metadata_cannot_rebind_path_build_size_scope_or_claims(tmp_path, key, value):
    candidate, manifest, _, installer = fixture(tmp_path)
    metadata = cpu.create_companion(candidate, Path(str(installer) + cpu.SUFFIX), assets_local_only=True)
    changed = {**metadata, key: value}
    with pytest.raises(ValueError, match="release.cpu_companion"):
        cpu.companion_binding(compiled(manifest, changed), installer, manifest)


def test_missing_companion_is_not_a_standalone_exe_delivery(tmp_path):
    candidate, manifest, _, installer = fixture(tmp_path)
    output = Path(str(installer) + cpu.SUFFIX)
    metadata = cpu.create_companion(candidate, output, assets_local_only=True)
    output.rename(tmp_path / "held.zip")
    with pytest.raises(ValueError, match="unavailable_or_changed"):
        cpu.companion_binding(compiled(manifest, metadata), installer, manifest)
    assert cpu.companion_binding({"build_id": "a" * 64}, installer) is None, "legacy installers keep their original format"


def test_u64_inventory_sizes_are_not_rounded_or_truncated():
    manifest = {"schema_version": 2, "package_profile": "internal", "release_channel": "internal",
                "temporary_auth_bypass_capable": False, "build_id": "a" * 64, "program_files": [
                    {"path": root + "/large.bin", "size_bytes": (1 << 32) + 3, "sha256": "b" * 64} for root in cpu.CPU_ROOTS]}
    assert sum(row["size_bytes"] for row in cpu.selected_files(manifest)) == (1 << 33) + 6
    manifest["program_files"][0]["size_bytes"] = 1 << 64
    with pytest.raises(ValueError, match="inventory_invalid"):
        cpu.selected_files(manifest)


def test_readiness_separates_core_locked_cpu_optional_and_permission_evidence(tmp_path):
    candidate, manifest, _, installer = fixture(tmp_path)
    binding = cpu.create_companion(candidate, Path(str(installer) + cpu.SUFFIX), assets_local_only=True)
    report = {"schema_version": 1, "profile": "cpu", "core_ready": True, "selected_profile_ready": False,
              "cpu_sovits_required_files_ready": True, "inference_tested": False, "artifacts": [
                  {"id": "sovits-weights", "selected": True, "state": "license_not_admitted", "redistribution": "blocked", "reason_code": "license"},
                  {"id": "speech-stt", "selected": True, "state": "missing", "redistribution": "unknown", "reason_code": "files"}]}
    ready = cpu.cpu_readiness(report, binding)
    assert ready["core_ready"] and ready["cpu_sovits_required_files_ready"] and not ready["selected_profile_ready"]
    assert ready["internal_user_assets_local_only_approved"] and not ready["public_redistribution_approved"]
    assert ready["selected_optional_not_ready"] == [{key: row[key] for key in ("id", "state", "reason_code", "redistribution")} for row in report["artifacts"]]
    for key in ("core_ready", "cpu_sovits_required_files_ready"):
        with pytest.raises(ValueError, match="cpu_required_files_not_ready"):
            cpu.cpu_readiness({**report, key: False}, binding)
    fresh = {"kind": "internal_release_fresh_acceptance", "status": "passed", "build_id": manifest["build_id"],
             "application_starts": 0, "old_data_inherited": False, "cpu_data_companion": binding, "cpu_dependency_readiness": ready,
             "steps": [{"name": name, "natural_exit_code": code} for name, code in
                       [("fresh-install", 0), ("existing-target-refusal", 2), ("installed-inventory", 0), ("cpu-required-files", 0)]]}
    publisher.validate_fresh_report(fresh, manifest["build_id"])
    failed = deepcopy(fresh)
    failed["cpu_dependency_readiness"]["cpu_sovits_required_files_ready"] = False
    with pytest.raises(ValueError, match="cpu_required_files_evidence_required"):
        publisher.validate_fresh_report(failed, manifest["build_id"])
    failed = deepcopy(fresh)
    failed["steps"][0]["natural_exit_code"] = 3
    with pytest.raises(ValueError, match="actual_fresh_evidence_required"):
        publisher.validate_fresh_report(failed, manifest["build_id"])


def test_archive_builder_is_a_bound_source_input_and_wrapper_uses_existing_maintenance_paths():
    assert source.selected("tools/release/installer_cpu_companion.py")
    wrapper = (ROOT / "tools/release/windows-test-installer.nsi").read_text(encoding="utf-8")
    builder = (ROOT / "tools/release/build-windows-test-installer.ps1").read_text(encoding="utf-8")
    assert '$EXEPATH.cpu-data.zip' in wrapper
    assert 'File /r /x "gpt-sovits-minimal" /x "sovits-native"' in wrapper
    extract = wrapper.split("Function ExtractPayload\n", 1)[1].split("FunctionEnd", 1)[0]
    assert extract.index("prepare-installer-cpu-data") < extract.index('StrCpy $PayloadReady "1"')
    assert "${PAYLOAD_CPU_DATA_SHA256}" in extract and "${PAYLOAD_CPU_DATA_LENGTH}" in extract
    assert "Call PrintDependencyReport" in extract
    assert "SoVitsNativeAssetsLocalOnly" in builder and "cpu_data_companion_v1" in builder
    assert '"/DPAYLOAD_REQUIRED_BYTES=$($payloadSize.required_bytes)"' in builder


@pytest.mark.parametrize("failure", [None, "hash", "short", "long"])
def test_publication_staging_checks_streamed_hash_and_u64_length_without_publishing_or_overwriting(tmp_path, failure):
    incoming = tmp_path / "fixture-data.zip"
    output = tmp_path / "published.exe.cpu-data.zip"
    raw = b"bounded synthetic compressed data"
    incoming.write_bytes(raw)
    output.write_bytes(b"held existing output")
    digest = hashlib.sha256(raw).hexdigest() if failure != "hash" else "a" * 64
    length = len(raw) + (1 if failure == "short" else -1 if failure == "long" else 0)
    if failure is None:
        pending = publisher._stage_bound_file(incoming, output, digest, length, "fixture.changed")
        assert pending.read_bytes() == raw
        assert pending.name.startswith(".published.exe.cpu-data.zip.") and pending.suffix == ".pending"
    else:
        with pytest.raises(ValueError, match="fixture.changed"):
            publisher._stage_bound_file(incoming, output, digest, length, "fixture.changed")
    assert incoming.read_bytes() == raw and output.read_bytes() == b"held existing output"
