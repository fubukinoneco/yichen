from __future__ import annotations

import importlib.util
import json
from pathlib import Path
import shutil
import sys
from zipfile import ZipFile

import pytest

from core.shared import windows_mxc_installation as installation
from tools.release import release_source_inputs as inputs
from tools.release import windows_command_sandbox_assets as assets


def release_module(name):
    script = inputs.ROOT / "tools" / "release" / f"{name}.py"
    spec = importlib.util.spec_from_file_location(name, script)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@pytest.fixture
def input_runtime(tmp_path, monkeypatch):
    repository = tmp_path / "inputs"
    candidate = repository / "build" / "candidate"
    (candidate / "runtime").mkdir(parents=True)
    (repository / assets.NOTICE_INPUT).mkdir(parents=True)
    for name in assets.NOTICES:
        shutil.copyfile(inputs.ROOT / assets.NOTICE_INPUT / name, repository / assets.NOTICE_INPUT / name)
    source = repository / assets.UPSTREAM_EXE
    source.write_bytes(b"not executable, synthetic locked command runtime")
    pin, _ = assets.load_source()
    pin["program_files"][0] = assets.byte_lock(f"{assets.SLOT}/{assets.EXE}", source.read_bytes())
    pin["program_files"][1] = assets.byte_lock(f"{assets.SLOT}/manifest.json", assets.manifest_bytes(pin))
    (repository / assets.PIN).parent.mkdir()
    raw = (json.dumps(pin, indent=2) + "\n").encode()
    (repository / assets.PIN).write_bytes(raw)
    load_source = assets.load_source
    monkeypatch.setattr(assets, "load_source", lambda _=None: load_source(repository))
    return repository, candidate, source, pin, raw


@pytest.fixture
def symphonia_runtime(input_runtime, monkeypatch):
    repository, _, _, pin, _ = input_runtime
    monkeypatch.setattr(assets, "SYMPHONIA_EXE_SHA256", pin["program_files"][0]["sha256"])
    for name in assets.SYMPHONIA_NOTICES:
        shutil.copyfile(inputs.ROOT / assets.NOTICE_INPUT / name, repository / assets.NOTICE_INPUT / name)
    return input_runtime


def release_manifest(*, declared=True, sealed=False):
    value = {"schema_version": 2 if sealed else 1, "version": "0.1.9", "build_id": "b" * 64,
             "package_profile": "internal", "release_channel": "internal", "release_role": "update",
             "distribution": "portable-release", "temporary_auth_bypass_capable": False,
             "runtime_directories": [assets.SLOT] if declared else []}
    if sealed:
        value["activation"] = {"startup_protocol": 2, "validated_from_build_ids": ["a" * 64]}
        value["program_files"] = []
    return value


def test_exact_upstream_program_and_notices_are_source_inputs_not_user_or_cache_files():
    pin, raw = assets.load_source()
    bundle = assets.artifact(pin, raw)
    assert bundle["version"] == "0.169.0-alpha.11"
    assert bundle["packaging_preference"] == "must_bundle" and bundle["startup_required"] is False
    assert bundle["redistribution"] == "blocked" and bundle["license"] is None
    assert pin["codex"]["commit"] == installation.MXC_SOURCE
    assert pin["program_files"][0]["sha256"] in installation._REVIEWED_MXC_EXECUTABLES
    assert json.loads(assets.manifest_bytes(pin))["protocol"] == installation.MXC_PROTOCOL
    expected = {f"{assets.NOTICE_INPUT.as_posix()}/{name}" for name in (*assets.NOTICES, *assets.SYMPHONIA_NOTICES)}
    assert expected == inputs.WINDOWS_COMMAND_SANDBOX_NOTICE_INPUTS
    source_export = release_module("prepare-private-source-snapshot")
    assert expected.issubset(source_export.ROOT_FILES)
    assert all(inputs.selected(name) for name in {*expected, assets.PIN, "tools/release/windows_command_sandbox_assets.py",
                                                 "tools/release/stage-windows-command-sandbox.py"})
    assert not inputs.selected(f"var/build-tools/{assets.RUNTIME_ID}/{assets.UPSTREAM_EXE}")
    assert not inputs.selected(f"{assets.SLOT}/{assets.EXE}")
    assert pin["program_files"][0]["sha256"] == assets.SYMPHONIA_EXE_SHA256
    assert all(not assets.sandbox_path(f"{assets.SYMPHONIA_DOCS}/{name}") for name in assets.SYMPHONIA_NOTICES)
    for name, lock in zip(assets.NOTICES, pin["program_files"][2:]):
        assert assets.byte_lock(lock["path"], (inputs.ROOT / assets.NOTICE_INPUT / name).read_bytes()) == lock


def test_stage_one_private_slot_for_both_packaged_harnesses(input_runtime, monkeypatch):
    repository, candidate, source, pin, raw = input_runtime
    assets.stage(source, candidate, "internal", repository=repository)
    slot = candidate / assets.SLOT
    assert (slot / "source.json").read_bytes() == raw
    assert (slot / "manifest.json").read_bytes() == assets.manifest_bytes(pin)
    row = assets.candidate_artifact(candidate, 2, release_manifest(), {}, sealed=False)
    assert row == assets.artifact(pin, raw)
    assert len(list(candidate.rglob(assets.EXE))) == 1
    assert not (candidate / assets.SYMPHONIA_DOCS).exists()
    assets.check_symphonia_projection(candidate, {"program_files": row["probe"]["files"]})
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    for owner in ("beichen-sidecar", "llm-workbench-sidecar"):
        assert installation.packaged_slot(candidate / "runtime" / owner / "_internal") == slot
    with pytest.raises(FileExistsError):
        assets.stage(source, candidate, "internal", repository=repository)


@pytest.mark.parametrize("bad_input", ["same-size-exe", "missing-license", "official"])
def test_staging_declines_wrong_source_missing_notices_or_external_profile(input_runtime, bad_input):
    repository, candidate, source, _, _ = input_runtime
    profile = "internal"
    if bad_input == "same-size-exe":
        source.write_bytes(b"!" * source.stat().st_size)
    elif bad_input == "missing-license":
        (repository / assets.NOTICE_INPUT / assets.NOTICES[-1]).unlink()
    else:
        profile = "official"
    with pytest.raises((OSError, ValueError), match="(?i)(sandbox|license)"):
        assets.stage(source, candidate, profile, repository=repository)
    assert not (candidate / assets.SLOT / "manifest.json").exists()


def test_staging_refuses_modified_symphonia_source_before_copying_the_exe(symphonia_runtime):
    repository, candidate, source, _, _ = symphonia_runtime
    name = next(iter(assets.SYMPHONIA_NOTICES))
    path = repository / assets.NOTICE_INPUT / name
    path.write_bytes(b"!" * path.stat().st_size)
    with pytest.raises(ValueError, match="symphonia_notice_bytes_mismatch"):
        assets.stage(source, candidate, "internal", repository=repository)
    assert not (candidate / assets.SLOT).exists()
    assert not (candidate / assets.SYMPHONIA_DOCS).exists()


def test_legacy_absence_is_valid_but_current_snapshot_or_declared_slot_cannot_omit_payload(input_runtime):
    _, candidate, _, _, raw = input_runtime
    legacy = release_manifest(declared=False, sealed=True)
    assert assets.candidate_artifact(candidate, 2, legacy, {}, sealed=True) is None
    with pytest.raises(ValueError, match="internal_v2_slot_required"):
        assets.candidate_artifact(candidate, 2, release_manifest(), {}, sealed=False)
    (candidate / "release-source-inputs.json").write_text(json.dumps({"files": [assets.byte_lock(assets.PIN, raw)]}))
    with pytest.raises(ValueError, match="internal_v2_slot_required"):
        assets.candidate_artifact(candidate, 2, legacy, {}, sealed=True)


def test_catalog_generation_probes_full_slot_and_refuses_harness_copy_or_extra_asset(input_runtime, monkeypatch):
    repository, candidate, source, pin, raw = input_runtime
    assets.stage(source, candidate, "internal", repository=repository)
    (candidate / "yichen-release-manifest.json").write_text(json.dumps(release_manifest()))
    generator = release_module("generate-dependency-catalog")
    # Other release resources (the reviewer and native sidecars) have their own fixtures.
    monkeypatch.setattr(generator, "resource_root", lambda path: path)
    monkeypatch.setattr(generator, "validate_reviewer_layout", lambda *a, **kw: None)
    webview_notice = candidate / generator.WEBVIEW2_NOTICE
    webview_notice.parent.mkdir(parents=True)
    shutil.copyfile(generator.WEBVIEW2_NOTICE_REPOSITORY, webview_notice)
    catalog = generator.generate(candidate, schema_version=2)
    assert [row for row in catalog["artifacts"] if row["id"] == assets.RUNTIME_ID] == [assets.artifact(pin, raw)]
    assert all(not assets.sandbox_path(row["path"]) for row in catalog["sources"])
    sidecars = {"beichen-sidecar": {"files": [{"path": "_internal/tools/renamed.exe", "sha256": pin["program_files"][0]["sha256"]}]}}
    with pytest.raises(ValueError, match="slot_must_be_shared"):
        assets.candidate_artifact(candidate, 2, release_manifest(), sidecars, sealed=False)
    (candidate / assets.SLOT / "codex-resources").mkdir()
    with pytest.raises(ValueError, match="slot_inventory_mismatch"):
        assets.candidate_artifact(candidate, 2, release_manifest(), {}, sealed=False)


def test_sealed_layout_admits_offline_setup_but_never_emits_signable_controls(symphonia_runtime, monkeypatch):
    repository, candidate, source, pin, raw = symphonia_runtime
    assets.stage(source, candidate, "internal", repository=repository)
    monkeypatch.syspath_prepend(str(inputs.ROOT / "tools/release"))
    signed = release_module("prepare-signed-update")
    manifest = release_manifest(sealed=True)
    row = assets.artifact(pin, raw)
    files = [*row["probe"]["files"]]
    projection = {}
    notice_inputs = []
    for name in assets.SYMPHONIA_NOTICES:
        input_path = (assets.NOTICE_INPUT / name).as_posix()
        rel = f"{assets.SYMPHONIA_DOCS}/{name}"
        content = (repository / input_path).read_bytes()
        assert (candidate / rel).read_bytes() == content
        assert not (candidate / assets.SLOT / "notices" / name).exists()
        notice_inputs.append(assets.byte_lock(input_path, content))
        projection[rel] = content
        files.append(assets.byte_lock(rel, content))
    snapshot_path = candidate / "release-source-inputs.json"
    snapshot_raw = json.dumps({"files": notice_inputs}).encode()
    snapshot_path.write_bytes(snapshot_raw)
    files.append(assets.byte_lock(snapshot_path.name, snapshot_raw))
    artifact_rows = [row]
    for identifier in ("ocr-runtime", "speech-tts", "speech-stt", "sovits-weights"):
        path = f"fixture/{identifier}.txt"
        target = candidate / path
        target.parent.mkdir(exist_ok=True)
        target.write_bytes(b"synthetic asset")
        lock = assets.byte_lock(path, b"synthetic asset")
        files.append(lock)
        artifact_rows.append({"id": identifier, "packaging_preference": "must_bundle",
            "probe": {"kind": "locked_files", "files": [lock], "required_paths": [path]}})
    for path in (*signed.MAINTENANCE_ENTRYPOINTS, signed.LOCK, "runtime/maintenance/yichen-updater.exe"):
        target = candidate / path
        target.parent.mkdir(exist_ok=True)
        target.write_bytes(b"synthetic entrypoint")
        files.append(assets.byte_lock(path, b"synthetic entrypoint"))
    catalog = {"schema_version": 2, "artifacts": artifact_rows, "sources": []}
    catalog_raw = json.dumps(catalog).encode()
    (candidate / signed.CATALOG).write_bytes(catalog_raw)
    files.append(assets.byte_lock(signed.CATALOG, catalog_raw))
    manifest["program_files"] = files
    (candidate / signed.MANIFEST).write_text(json.dumps(manifest))
    assets.check_symphonia_projection(candidate, manifest)
    path = next(iter(projection))
    with pytest.raises(ValueError, match="symphonia_projection_not_sealed"):
        assets.check_symphonia_projection(candidate, {**manifest, "program_files": [
            item for item in files if item["path"] != path]})
    (candidate / path).write_bytes(b"!" * len(projection[path]))
    with pytest.raises(ValueError, match="symphonia_notice_bytes_mismatch"):
        assets.check_symphonia_projection(candidate, manifest)
    (candidate / path).write_bytes(projection[path])
    snapshot_path.write_text(json.dumps({"files": notice_inputs[1:]}))
    with pytest.raises(ValueError, match="symphonia_source_inputs_mismatch"):
        assets.check_symphonia_projection(candidate, manifest)
    snapshot_path.write_bytes(snapshot_raw)
    assert signed.check_sealed_layout(candidate)["build_id"] == manifest["build_id"]
    with pytest.raises(ValueError, match="redistribution_not_admitted"):
        signed.prepare(candidate, repository / "signed", "local fixture", [], None,
                       repository / "not-an-executable", repository / "no-key")
    assert not (repository / "signed").exists()
    monkeypatch.setattr(signed, "verify_candidate_receipt", lambda *_a, **_kw: {"test_receipt": True})
    monkeypatch.setattr(signed.subprocess, "run", lambda args, **_kw: (
        None if args[1] == "verify" else pytest.fail("fixture must not invoke a signer")))
    output = repository / "local"
    report = signed.prepare(candidate, output, "local fixture", [], None, None, None)
    assert not report["signature_created"] and not report["publishable"]
    assert not (output / "update.json").exists() and not (output / "update.json.minisig").exists()
    assert signed.check_installer_archive(candidate, output)["build_id"] == manifest["build_id"]
    with ZipFile(output / "program.zip") as bundle:
        for path, content in projection.items():
            assert bundle.read(path) == content
    for failed in [files[1:], files + [{**files[0], "path": "runtime/llm-workbench-sidecar/_internal/renamed.exe"}]]:
        with pytest.raises(ValueError, match="sealed_inventory_mismatch"):
            signed.admit_layout({**manifest, "program_files": failed}, catalog)
    with pytest.raises(ValueError, match="catalog_lock_invalid"):
        signed.admit_layout(manifest, {**catalog, "artifacts": artifact_rows[1:]})


@pytest.mark.parametrize("version", ["0.2.1", "0.2.2"])
def test_signable_inventory_keeps_both_slots_and_their_bundled_notices(version):
    command = assets.artifact(*assets.load_source())
    helpers = assets.tool_artifact()
    exe, *command_metadata = command["probe"]["files"]
    python = helpers["probe"]["files"][0]
    node = [{"path": f"{assets.tools.NODE_SLOT}/{name}", "size_bytes": lock.size, "sha256": lock.sha256}
            for name, lock in assets.tools.NODE_LOCKS.items()]
    notices = assets._symphonia_locks(assets.SYMPHONIA_DOCS)
    files = [exe, *command_metadata, python, *node, *notices]
    catalog = {"schema_version": 2, "artifacts": [command, helpers], "sources": []}
    manifest = {**release_manifest(sealed=True), "version": version, "platform": "windows-x86_64",
                "model_assets": "embedded", "runtime_directories": [assets.SLOT, assets.tools.TOOLS_SLOT],
                "program_files": files}
    assert assets.admit_sealed_catalog(manifest, catalog, signing=True)
    assert assets.admit_sealed_catalog(manifest, catalog, signing=False)

    legacy = {**manifest, "version": "0.2.0", "program_files": files[:-len(notices)]}
    assert assets.admit_sealed_catalog(legacy, catalog, signing=False)
    for values in ({"version": "0.2.0"}, {"version": "0.2.1-alpha.1"}, {"platform": "windows-arm64"},
                   {"release_role": "upgrade_probe"}, {"package_profile": "official"}):
        with pytest.raises(ValueError, match="redistribution_not_admitted"):
            assets.admit_sealed_catalog({**manifest, **values}, catalog, signing=True)
    with pytest.raises(ValueError, match="command_tools_catalog_lock_invalid"):
        assets.admit_sealed_catalog(manifest, {**catalog, "artifacts": [command]}, signing=True)
    with pytest.raises(ValueError, match="command_sandbox_sealed_inventory_mismatch"):
        assets.admit_sealed_catalog({**manifest, "program_files": [*files, {**exe, "path": "runtime/alias.exe"}]},
                                    catalog, signing=True)
    for missing in [python, *node]:
        with pytest.raises(ValueError, match="command_tools_sealed_inventory_mismatch"):
            assets.admit_sealed_catalog({**manifest, "program_files": [row for row in files if row != missing]},
                                        catalog, signing=True)
    with pytest.raises(ValueError, match="symphonia_projection_not_sealed"):
        assets.admit_sealed_catalog({**manifest, "program_files": files[:-1]}, catalog, signing=True)


def test_official_archive_also_refuses_a_renamed_local_only_binary():
    archive = release_module("create_verified_release_archive")
    pin, _ = assets.load_source()
    manifest = {"schema_version": 1, "product": "\u6613\u8fb0", "version": "0.1.9", "platform": "windows-x86_64",
                "executable": "yichen.exe", "distribution": "portable-release", "package_profile": "official",
                "model_assets": "embedded", "temporary_auth_bypass_capable": False}
    assert archive._validate_release_manifest(json.dumps(manifest).encode()) == manifest
    manifest["program_files"] = [{**pin["program_files"][0], "path": "runtime/alias.exe"}]
    with pytest.raises(archive.ArchiveValidationError, match="redistribution_not_admitted"):
        archive._validate_release_manifest(json.dumps(manifest).encode())
