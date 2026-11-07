from __future__ import annotations

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import random
import sys
import zipfile

import pytest

SCRIPT = Path(__file__).resolve().parents[2] / "tools/release/prepare-signed-update.py"
SPEC = importlib.util.spec_from_file_location("signed_update", SCRIPT)
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)
CPU_ROOT = "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal"
LLAMA_PATH = "runtime/llm-workbench-sidecar/_internal/runtime/llama-server.exe"


def lock(path, content):
    return {"path": path, "size_bytes": len(content), "sha256": hashlib.sha256(content).hexdigest()}


def candidate(tmp_path):
    root = tmp_path / "candidate"
    root.mkdir()
    names = ["yichen.exe", "runtime/maintenance/yichen-updater.exe", "runtime/maintenance/dependencies.json",
             "runtime/ocr-runtime/baseline.bin", "models/tts.bin", "models/stt.bin", "models/sovits.bin"]
    content = b"synthetic non executable"
    artifacts = [{"id": "llama-runtime", "packaging_preference": "optional_external",
                  "probe": {"kind": "locked_files", "files": [lock(LLAMA_PATH, content)]}}]
    for identifier, path in zip(("ocr-runtime", "speech-tts", "speech-stt", "sovits-weights"), names[-4:]):
        probe = {"kind": "release_prefix", "required_paths": [path]} if identifier == "ocr-runtime" else {
            "kind": "locked_files", "required_paths": [path], "files": [lock(path, content)]}
        artifacts.append({"id": identifier, "packaging_preference": "must_bundle", "probe": probe})
    catalog = {"schema_version": 2, "artifacts": artifacts}
    names.extend((f"{CPU_ROOT}/runtime.json", *MODULE.MAINTENANCE_ENTRYPOINTS))
    for name in names:
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
    catalog_bytes = json.dumps(catalog).encode("utf-8")
    (root / MODULE.CATALOG).write_bytes(catalog_bytes)
    manifest = {"schema_version": 2, "version": "0.1.2", "build_id": "b" * 64,
                "package_profile": "internal", "temporary_auth_bypass_capable": False,
                "activation": {"validated_from_build_ids": ["a" * 64], "startup_protocol": 2},
                "program_files": [*(lock(name, content) for name in names), lock(MODULE.CATALOG, catalog_bytes)]}
    (root / "yichen-release-manifest.json").write_text(json.dumps(manifest))
    return root, manifest, catalog


def test_unsigned_preparation_is_explicit_and_one_logical_archive(tmp_path, monkeypatch):
    root, _, _ = candidate(tmp_path)
    calls = []
    monkeypatch.setattr(MODULE.subprocess, "run", lambda args, **kw: calls.append(args))
    result = MODULE.prepare(root, tmp_path / "out", "Reviewed notice", [], None, None, None)
    assert result["signature_created"] is False
    assert result["publishable"] is False
    note = json.loads((tmp_path / "out/update.json").read_text())
    descriptor = MODULE.check_installer_archive(root, tmp_path / "out")
    assert descriptor["program"] == note["program"]
    assert descriptor["manifest_sha256"] == note["manifest_sha256"]
    assert note["official_provider_ids"] == MODULE.OFFICIAL_IDS
    assert note["user_data_changes"] == []
    assert note["program"]["format"] == "zip"
    assert len(note["program"]["parts"]) == 1
    assert calls[0][1] == "verify"
    with zipfile.ZipFile(tmp_path / "out/program.zip") as archive:
        assert "yichen-release-manifest.json" in archive.namelist()


def test_signer_receipt_includes_real_created_minisig(tmp_path, monkeypatch):
    root, _, _ = candidate(tmp_path)
    key = tmp_path / "external.key"
    key.write_bytes(b"synthetic not a key")
    signer = tmp_path / "minisign.exe"
    signer.write_bytes(b"synthetic not executable")
    def execute(args, **kw):
        if "-x" in args:
            Path(args[args.index("-x") + 1]).write_text("synthetic signature fixture")
    monkeypatch.setattr(MODULE.subprocess, "run", execute)
    result = MODULE.prepare(root, tmp_path / "out", "notice", [], None, signer, key)
    assert result["signature_created"] is True
    assert str(tmp_path / "out/update.json.minisig") in result["assets"]
    assert key.read_bytes() == b"synthetic not a key"


def test_signer_success_without_output_is_not_signature_success(tmp_path, monkeypatch):
    root, _, _ = candidate(tmp_path)
    key = tmp_path / "external.key"
    key.write_bytes(b"fixture")
    monkeypatch.setattr(MODULE.subprocess, "run", lambda *a, **kw: None)
    with pytest.raises(ValueError, match="signature_missing"):
        MODULE.prepare(root, tmp_path / "out", "notice", [], None, tmp_path / "signer.exe", key)


@pytest.mark.parametrize("mutation,code", [
    ("v1", "explicit_catalog_v2"),
    ("cpu", "optional_sovits_environment"),
    ("llama", "optional_llm_assets"),
    ("missing_model", "required_bundled_asset_missing"),
    ("missing_native_lock", "required_bundled_asset_lock_missing"),
    ("missing_native_common", "required_bundled_asset_missing"),
    ("wrong_model_hash", "required_bundled_asset_lock_mismatch"),
    ("optional_ocr", "required_models_and_ocr"),
])
def test_new_release_never_relabels_legacy_cpu_recipe_as_external(tmp_path, mutation, code):
    _, manifest, catalog = candidate(tmp_path)
    artifacts = {entry["id"]: entry for entry in catalog["artifacts"]}
    if mutation == "v1":
        catalog["schema_version"] = 1
    elif mutation == "cpu":
        manifest["program_files"].append(lock(f"{CPU_ROOT}/Python-Runtime/python.exe", b"embedded runtime"))
    elif mutation == "llama":
        manifest["program_files"].append(lock(LLAMA_PATH.upper(), b"embedded runtime"))
    elif mutation == "missing_model":
        manifest["program_files"] = [p for p in manifest["program_files"] if p["path"] != "models/stt.bin"]
    elif mutation == "missing_native_lock":
        artifacts["sovits-weights"]["probe"]["files"].clear()
    elif mutation == "missing_native_common":
        artifacts["sovits-weights"]["probe"]["files"].append(lock("models/common.bin", b"bundled common"))
    elif mutation == "wrong_model_hash":
        next(entry for entry in manifest["program_files"] if entry["path"] == "models/sovits.bin")["sha256"] = "a" * 64
    else:
        artifacts["ocr-runtime"]["packaging_preference"] = "optional_external"
    with pytest.raises(ValueError, match=code):
        MODULE.admit_layout(manifest, catalog)


def test_layout_only_reads_sealed_metadata_without_helper_or_outputs(tmp_path, monkeypatch, capsys):
    root, manifest, _ = candidate(tmp_path)
    before = {path: path.read_bytes() for path in root.rglob("*") if path.is_file()}
    monkeypatch.setattr(MODULE.subprocess, "run", lambda *_a, **_kw: pytest.fail("Layout mode executed a child process."))
    monkeypatch.setattr(sys, "argv", [str(SCRIPT), "--candidate", str(root), "--check-layout-only"])
    MODULE.main()
    assert json.loads(capsys.readouterr().out) == {"status": "sealed_catalog_layout_admitted",
        "schema_version": 2, "build_id": manifest["build_id"]}
    assert {path: path.read_bytes() for path in root.rglob("*") if path.is_file()} == before
    assert list(tmp_path.iterdir()) == [root]


@pytest.mark.parametrize("mutation,code", [
    ("missing_binding", "dependency_catalog_not_sealed"),
    ("changed_catalog", "dependency_catalog_seal_mismatch"),
    ("unsealed", "sealed_candidate_required"),
    ("official", "sealed_candidate_required"),
    ("temporary_auth", "sealed_candidate_required"),
    ("old_protocol", "short_slot_startup_protocol_required"),
    ("missing_entrypoint", "sealed_maintenance_entrypoints_required"),
])
def test_layout_only_requires_catalog_bytes_bound_to_sealed_normal_auth_candidate(tmp_path, mutation, code):
    root, manifest, _ = candidate(tmp_path)
    if mutation == "missing_binding":
        manifest["program_files"] = [entry for entry in manifest["program_files"] if entry["path"] != MODULE.CATALOG]
    elif mutation == "changed_catalog":
        path = root / MODULE.CATALOG
        path.write_bytes(path.read_bytes().replace(b'"schema_version": 2', b'"schema_version": 1'))
    elif mutation == "unsealed":
        manifest["schema_version"] = 1
    elif mutation == "official":
        manifest["package_profile"] = "official"
    elif mutation == "old_protocol":
        manifest["activation"]["startup_protocol"] = 1
    elif mutation == "missing_entrypoint":
        manifest["program_files"] = [entry for entry in manifest["program_files"] if entry["path"] != "update.bat"]
    else:
        manifest["temporary_auth_bypass_capable"] = True
    (root / "yichen-release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    with pytest.raises(ValueError, match=code):
        MODULE.check_sealed_layout(root)


@pytest.mark.parametrize("args,expected", [
    (["--check-layout-only"], "--candidate"),
    (["--candidate", "not-read"], "--output, --notice"),
    (["--candidate", "not-read", "--check-layout-only", "--output", "not-created"], "cannot be combined"),
    (["--candidate", "not-read", "--check-layout-only", "--secret-key", "not-read"], "cannot be combined"),
])
def test_layout_and_archive_cli_modes_refuse_missing_or_mixed_arguments(monkeypatch, capsys, args, expected):
    monkeypatch.setattr(sys, "argv", [str(SCRIPT), *args])
    monkeypatch.setattr(MODULE, "check_sealed_layout", lambda *_a: pytest.fail("Invalid arguments reached layout inputs."))
    monkeypatch.setattr(MODULE, "prepare", lambda *_a: pytest.fail("Invalid arguments reached archive preparation."))
    with pytest.raises(SystemExit) as error:
        MODULE.main()
    assert error.value.code == 2
    assert expected in capsys.readouterr().err


def test_existing_output_and_private_key_inside_program_are_rejected(tmp_path, monkeypatch):
    root, _, _ = candidate(tmp_path)
    monkeypatch.setattr(MODULE.subprocess, "run", lambda *a, **kw: None)
    with pytest.raises(ValueError, match="fresh_external_output"):
        MODULE.prepare(root, root, "notice", [], None, None, None)
    key = root / "private.key"
    key.write_bytes(b"fixture")
    with pytest.raises(ValueError, match="key_must_remain_external"):
        MODULE.prepare(root, tmp_path / "out", "notice", [], None, tmp_path / "signer.exe", key)


@pytest.mark.parametrize("mutation,code", [
    ("binding", "installer_archive_binding_mismatch"),
    ("missing", "installer_archive_volume_missing"),
    ("size", "installer_archive_volume_size_mismatch"),
    ("extra", "installer_archive_volume_set_mismatch"),
])
def test_wrapper_rejects_archive_metadata_or_volume_set_drift(tmp_path, monkeypatch, mutation, code):
    root, _, _ = candidate(tmp_path)
    monkeypatch.setattr(MODULE.subprocess, "run", lambda *_a, **_kw: None)
    output = tmp_path / "out"
    MODULE.prepare(root, output, "reviewed notice", [], None, None, None)
    if mutation == "binding":
        path = output / MODULE.INSTALLER_DESCRIPTOR
        value = json.loads(path.read_bytes())
        value["build_id"] = "a" * 64
        path.write_text(json.dumps(value))
    elif mutation == "missing":
        (output / "program.zip").unlink()
    elif mutation == "size":
        (output / "program.zip").write_bytes(b"truncated fixture")
    else:
        (output / "program.zip.001").write_bytes(b"unexpected fixture volume")
    with pytest.raises(ValueError, match=code):
        MODULE.check_installer_archive(root, output)


def test_actual_7zip_volumes_are_one_archive_for_setup_and_update(tmp_path, monkeypatch):
    configured = os.environ.get("YICHEN_TEST_SEVEN_ZIP")
    if not configured:
        pytest.skip("set YICHEN_TEST_SEVEN_ZIP to use the verified local 7-Zip tool")
    tool = Path(configured)
    root, manifest, _ = candidate(tmp_path)
    name = "runtime/fixture-\u5b57.bin"
    content = random.Random(0).randbytes(24_000)
    (root / name).write_bytes(content)
    manifest["program_files"].append(lock(name, content))
    (root / MODULE.MANIFEST).write_text(json.dumps(manifest), encoding="utf-8")
    original = MODULE.subprocess.run
    calls = []
    def run(args, **kwargs):
        calls.append(args)
        if args[0] == str(tool):
            return original(args, **kwargs)
        assert args[1:] == ["verify", str(root)]  # Inert program fixture; no helper can run.
    monkeypatch.setattr(MODULE.subprocess, "run", run)
    monkeypatch.setattr(MODULE, "VOLUME_SIZE", 4096)
    output = tmp_path / "out"
    MODULE.prepare(root, output, "reviewed notice", [], tool, None, None)
    descriptor = MODULE.check_installer_archive(root, output)
    program = descriptor["program"]
    assert program["format"] == "7zip_split_zip" and len(program["parts"]) > 1
    assert program == json.loads((output / "update.json").read_bytes())["program"]
    assert len(calls) == 2 and not (output / "program.zip").exists()
    import io
    combined = b"".join((output / part["name"]).read_bytes() for part in program["parts"])
    assert hashlib.sha256(combined).hexdigest() == program["sha256"]
    with zipfile.ZipFile(io.BytesIO(combined)) as archive:
        assert archive.read(name) == content
