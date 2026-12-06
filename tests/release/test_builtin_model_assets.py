from __future__ import annotations

import hashlib
import importlib
import json
import os
from pathlib import Path
import subprocess
import zipfile

import pytest

from tests.release.fixtures.furnace_reviewer import stage_reviewer
from tests.release.test_signed_update import MODULE as packaging, candidate, lock
from tools.release import builtin_model_assets as models
from tools.release.furnace_release_assets import MODEL_PATH, QWEN_NOTICE_DEST, QWEN_NOTICE_SOURCE, canonical_reviewer, qwen_notice_locks
from tools.release.release_source_inputs import digest_file, selected


delta = importlib.import_module("prepare-file-delta")
REPO = Path(__file__).resolve().parents[2]
CONFIG = models.MODEL_ROOTS[1] + "sovits-native/common/g2pw/config.py"
FIXTURE_MODELS = {
    "tts": models.MODEL_ROOTS[1] + "vits-aishell3-zh-int8/model.int8.onnx",
    "stt": models.MODEL_ROOTS[1] + "sensevoice-zh-int8/model.int8.onnx",
    "sovits": models.MODEL_ROOTS[1] + "sovits-native/official-base/GPT.ckpt",
}


def write(root, path, content):
    dest = root / path
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_bytes(content)
    return lock(path, content)


def encoded(value):
    return json.dumps(value, ensure_ascii=True).encode("utf-8")


def source_fixture(rows):
    revision = "a" * 40
    return {"schema_version": 1, "kind": models.SOURCE_KIND,
            "sources": {"fixture": {"kind": "file_repo", "family": "official", "revision": revision,
                                     "upstream": "https://huggingface.co/fixture/model",
                                     "base_url": f"https://huggingface.co/fixture/model/resolve/{revision}/"}},
            "files": [{**row, "source_id": "fixture", "source_member": f"inputs/{n}.bin"}
                      for n, row in enumerate(sorted(rows, key=lambda item: item["path"]))]}


def test_exact_model_sources_match_existing_weight_owners():
    raw = (REPO / models.SOURCE_LOCK).read_bytes()
    rows = {row["path"]: row for row in models.model_rows_from_source(raw)}
    _, reviewer = canonical_reviewer(REPO)
    for row in reviewer["local-llm-weights"]:
        assert rows[row["path"]] == row
    for row in reviewer["llama-runtime"]:
        assert row["path"] not in rows
    speech = json.loads((REPO / "core/llm_core/local_deploy/speech_models.json").read_bytes())
    for model in speech["models"]:
        for entry in model["files"]:
            path = models.MODEL_ROOTS[1] + model["directory"] + "/" + entry["path"]
            if entry["path"] == "model.int8.onnx" or entry["path"] in {"tokens.txt", "lexicon.txt", "phone.fst", "date.fst", "number.fst"}:
                assert rows[path] == {"path": path, "size_bytes": entry["size"], "sha256": entry["sha256"]}
            else:
                assert path not in rows
    source = json.loads(raw)
    g2pw = [row for row in source["files"] if row["source_id"] == "g2pw-gpt-sovits"]
    assert len(g2pw) == 5 and all(row["source_member"].startswith("G2PWModel/") for row in g2pw)
    assert CONFIG not in rows
    assert len(rows) == 32
    installed = {models.installed_model_path(path) for path in rows}
    assert len(installed) == len(rows) and all(path.startswith("model-assets/models/") for path in installed)
    assert models.installed_model_path(MODEL_PATH) in installed
    assert "model-assets/models/sensevoice-zh-int8/model.int8.onnx" in installed


@pytest.mark.parametrize("parts", [
    ("shared/same.onnx", "shared/Same.onnx"),
    ("Shared/first.onnx", "shared/second.onnx"),
    ("shared.bin", "shared.bin/child.onnx"),
])
def test_legacy_transport_paths_cannot_collide_in_installed_model_root(parts):
    rows = [lock(prefix + path, b"bad") for prefix, path in zip(models.MODEL_ROOTS, parts)]
    with pytest.raises(ValueError, match="model_install_path_conflict"):
        models.model_rows_from_source(encoded(source_fixture(rows)))


def test_installed_model_directory_is_never_a_framework_archive_member():
    manifest = {"program_files": [lock("Model-Assets/models/not-framework.bin", b"bad")]}
    with pytest.raises(ValueError, match="model_install_directory_in_framework_inventory"):
        models.sealed_model_rows(manifest, lambda _path, _limit: pytest.fail("unexpected asset read"))


@pytest.fixture
def split(tmp_path):
    for directory in ("build", "dist", ".validation"):
        (tmp_path / directory).mkdir()
    root, manifest, catalog = candidate(tmp_path / "build")
    rows = {key: write(root, path, f"model-only-fixture-{key}".encode()) for key, path in FIXTURE_MODELS.items()}
    for artifact in catalog["artifacts"]:
        key = artifact["id"].removeprefix("speech-").removesuffix("-weights")
        if key in rows:
            artifact["probe"].update(files=[rows[key]], required_paths=[rows[key]["path"]])
    for key in rows:
        (root / f"models/{key}.bin").unlink()
    framework = [row for row in manifest["program_files"] if not row["path"].startswith("models/")
                 and row["path"] != packaging.CATALOG]
    framework.append(write(root, packaging.CATALOG, encoded(catalog)))
    framework.append(write(root, CONFIG, b"# first-party verification still covers this executable config\n"))
    manifest.update(product="\u6613\u8fb0", version="0.3.0", platform="windows-x86_64", executable="yichen.exe",
                    distribution="portable-release", data_directory="data", model_assets="embedded")
    write(tmp_path, models.SOURCE_LOCK, encoded(source_fixture(rows.values())))
    write(root, packaging.MANIFEST, encoded({**{k: v for k, v in manifest.items() if k != "program_files"}, "schema_version": 1}))
    inventory = models.stage(root, tmp_path)
    assert {row["path"] for row in inventory} == set(FIXTURE_MODELS.values())
    assert (root / models.SOURCE_CATALOG).read_bytes() == (tmp_path / models.SOURCE_LOCK).read_bytes()
    framework.extend(lock(path, (root / path).read_bytes()) for path in (models.MODEL_CATALOG, models.SOURCE_CATALOG))
    manifest["program_files"] = framework
    write(root, packaging.MANIFEST, encoded(manifest))
    return root, manifest, inventory


def test_full_installer_and_every_online_format_have_disjoint_model_payload(tmp_path, split, monkeypatch):
    root, manifest, inventory = split
    monkeypatch.setattr(packaging.subprocess, "run", lambda *_a, **_kw: None)
    installer = tmp_path / "installer"
    online = tmp_path / "online"
    full = packaging.prepare(root, installer, "fixture", [], None, None, None)
    signed_control = packaging.prepare(root, online, "fixture", [], None, None, None, online_framework=True)
    assert full["installer_descriptor"] and signed_control["installer_descriptor"] is None
    assert not (installer / "update.json").exists() and not (online / packaging.INSTALLER_DESCRIPTOR).exists()
    install_desc = packaging.check_installer_archive(root, installer)
    note = json.loads((online / "update.json").read_bytes())
    assert install_desc["manifest_sha256"] == note["manifest_sha256"]
    assert install_desc["program"]["expanded_size_bytes"] - note["program"]["expanded_size_bytes"] == sum(
        row["size_bytes"] for row in inventory)
    framework_paths = {row["path"] for row in manifest["program_files"]}
    for directory, expected in ((installer, framework_paths | set(FIXTURE_MODELS.values())), (online, framework_paths)):
        with zipfile.ZipFile(directory / "program.zip") as payload:
            assert set(payload.namelist()) == expected | {packaging.MANIFEST}
            assert payload.read(packaging.MANIFEST) == (root / packaging.MANIFEST).read_bytes()

    with pytest.raises(ValueError, match="full_installer_not_valid_as_online_archive"):
        packaging.prepare(root, tmp_path / "invalid-merge", "fixture", [], None, None, None, online_sources=[])
    assert not (tmp_path / "invalid-merge").exists()

    verifier = tmp_path / "updater.exe"
    verifier.write_bytes(b"fixture binary")
    output = tmp_path / "dist/delta"
    evidence = tmp_path / ".validation/delta.json"
    delta.prepare(root, output, evidence, verifier, root=tmp_path)
    index = json.loads((output / delta.INDEX).read_bytes())
    assert {row["path"] for row in index["files"]} == framework_paths
    assert sum(row["size_bytes"] for row in index["assets"]) + index["target"]["manifest_size_bytes"] == note["program"]["expanded_size_bytes"]


def test_full_installer_rejects_bad_model_bytes_even_after_framework_verifies(tmp_path, split, monkeypatch):
    root, _, inventory = split
    row = inventory[0]
    monkeypatch.setattr(packaging.subprocess, "run", lambda *_a, **_kw: None)
    (root / row["path"]).write_bytes(b"!" * row["size_bytes"])
    with pytest.raises(ValueError, match="archive_member_hash_mismatch"):
        packaging.prepare(root, tmp_path / "bad-full", "fixture", [], None, None, None)
    assert not (tmp_path / "bad-full" / packaging.INSTALLER_DESCRIPTOR).exists()


@pytest.mark.parametrize("tamper_notice_source", [False, True])
def test_split_furnace_projects_exact_qwen_notices_without_online_approval(tmp_path, monkeypatch, tamper_notice_source):
    (tmp_path / "build").mkdir()
    root, manifest, catalog = candidate(tmp_path / "build", "internal")
    reviewer = stage_reviewer(tmp_path, root)
    monkeypatch.setattr(packaging, "ROOT", tmp_path)
    monkeypatch.setattr(delta.archive, "ROOT", tmp_path)
    notices = qwen_notice_locks()
    for row in notices:
        name = f"{QWEN_NOTICE_SOURCE}/{Path(row['path']).name}"
        assert selected(name)
        content = (REPO / name).read_bytes()
        if tamper_notice_source and row == notices[0]:
            content = b"Y" + content[1:]
        write(tmp_path, name, content)

    catalog["artifacts"] = [artifact for artifact in catalog["artifacts"] if artifact["id"] not in reviewer]
    for identifier, locks in reviewer.items():
        catalog["artifacts"].append({"id": identifier, "startup_required": False, "packaging_preference": "must_bundle",
            "probe": {"kind": "locked_files", "files": locks, "required_paths": [row["path"] for row in locks]}})

    manifest.update(product="\u6613\u8fb0", version="0.2.2-rc.1", platform="windows-x86_64", executable="yichen.exe",
                    distribution="portable-release", data_directory="data", model_assets="embedded",
                    release_channel="internal", release_role="update")
    write(root, packaging.MANIFEST, encoded({**{k: v for k, v in manifest.items() if k != "program_files"}, "schema_version": 1}))
    write(tmp_path, models.SOURCE_LOCK, encoded(source_fixture(reviewer["local-llm-weights"])))
    if tamper_notice_source:
        with pytest.raises(ValueError, match="qwen_notice_source_mismatch"):
            models.stage(root, tmp_path)
        assert not (root / QWEN_NOTICE_DEST).exists() and not (root / models.MODEL_CATALOG).exists()
        return

    rows = models.stage(root, tmp_path)
    projected = [lock(row["path"], (root / row["path"]).read_bytes()) for row in notices]
    assert projected == notices
    manifest["program_files"] = [
        *(row for row in manifest["program_files"] if row["path"] != packaging.CATALOG),
        *reviewer["llama-runtime"],
        *projected,
        *(lock(path, (root / path).read_bytes()) for path in (models.MODEL_CATALOG, models.SOURCE_CATALOG)),
        write(root, packaging.CATALOG, encoded(catalog)),
    ]
    write(root, packaging.MANIFEST, encoded(manifest))
    assert rows == reviewer["local-llm-weights"]
    assert MODEL_PATH not in {row["path"] for row in manifest["program_files"]}
    assert packaging.check_sealed_layout(root)["build_id"] == manifest["build_id"]
    monkeypatch.setattr(packaging, "verify_candidate_receipt", lambda *_a, **_kw: {"fixture": True})
    calls = []
    monkeypatch.setattr(packaging.subprocess, "run", lambda args, **_kw: calls.append(args))
    setup = tmp_path / "setup"
    assert packaging.prepare(root, setup, "fixture", [], None, None, None)["installer_descriptor"]
    with zipfile.ZipFile(setup / "program.zip") as archive:
        assert MODEL_PATH in archive.namelist()
        assert [lock(row["path"], archive.read(row["path"])) for row in notices] == notices
    assert not (setup / "update.json").exists()

    output = tmp_path / "not-created"
    error = "bundled_furnace_reviewer_requires_internal_installer"
    with pytest.raises(ValueError, match=error):
        packaging.prepare(root, output, "fixture", [], None, None, None, online_framework=True)
    with pytest.raises(ValueError, match=error):
        delta.plan(root, root=tmp_path)
    assert not output.exists()
    assert calls == [[str(root / "runtime/maintenance/yichen-updater.exe"), "verify", str(root)]]

    manifest["program_files"].remove(projected[0])
    write(root, packaging.MANIFEST, encoded(manifest))
    with pytest.raises(ValueError, match="qwen_notices_not_sealed"):
        packaging.check_sealed_layout(root)


@pytest.mark.parametrize("failure", ["catalog_mutated", "file_overlap", "unclassified_payload", "legacy_version"])
def test_split_admission_is_bound_to_seal_and_refuses_leaks(tmp_path, split, failure):
    root, manifest, inventory = split
    if failure == "catalog_mutated":
        (root / models.SOURCE_CATALOG).write_bytes(b"{}")
        error = "model_catalog_seal_mismatch"
    elif failure == "file_overlap":
        manifest["program_files"].append(inventory[0])
        error = "model_payload_in_framework_inventory"
    elif failure == "unclassified_payload":
        manifest["program_files"].append(write(root, models.MODEL_ROOTS[0] + "other/unknown.onnx", b"new unlabeled model"))
        error = "unclassified_framework_model_member"
    else:
        manifest["version"] = "0.2.0"
        error = "model_split_manifest_invalid"
    write(root, packaging.MANIFEST, encoded(manifest))
    with pytest.raises(ValueError, match=error):
        delta.plan(root, root=tmp_path)


def test_source_lock_cannot_reclassify_owner_metadata_or_executable_code():
    for path in (CONFIG, models.MODEL_ROOTS[1] + "sovits-native/official-base/voice.json", "yichen.exe"):
        with pytest.raises(ValueError, match="model_payload_member_invalid"):
            models.model_rows_from_source(encoded(source_fixture([lock(path, b"bad")])))


def test_future_embedded_candidate_cannot_use_entire_legacy_inventory_for_updates(tmp_path):
    root, manifest, _ = candidate(tmp_path)
    manifest.update(version="0.3.0", model_assets="embedded")
    write(root, packaging.MANIFEST, encoded(manifest))
    with pytest.raises(ValueError, match="model_split_required_for_new_embedded_candidate"):
        packaging.check_sealed_layout(root)


def test_metadata_stager_refuses_sealed_or_incomplete_candidate(tmp_path):
    root = tmp_path / "build/fixture"
    (root / models.MODEL_CATALOG).parent.mkdir(parents=True)
    row = lock(FIXTURE_MODELS["stt"], b"model")
    write(tmp_path, models.SOURCE_LOCK, encoded(source_fixture([row])))
    manifest = {"schema_version": 2, "version": "0.3.0", "model_assets": "embedded"}
    write(root, packaging.MANIFEST, encoded(manifest))
    with pytest.raises(ValueError, match="fresh_candidate_required"):
        models.stage(root, tmp_path)
    write(root, packaging.MANIFEST, encoded({**manifest, "schema_version": 1}))
    write(root, row["path"], b"wrong size")
    with pytest.raises(ValueError, match="payload_size_mismatch"):
        models.stage(root, tmp_path)
    assert not (root / models.MODEL_CATALOG).exists()
    assert not (root / models.SOURCE_CATALOG).exists()


@pytest.mark.skipif(os.name != "nt" or os.environ.get("YICHEN_VERIFY_SEALED_020_FRAMEWORK") != "1",
                    reason="uses the exact preserved Windows 0.2.0 updater and a managed scratch fixture")
def test_exact_020_updater_verify_accepts_only_framework_with_model_catalogs(tmp_path):
    scratch = Path(os.environ["YICHEN_ARTIFACT_OUTPUT"]).resolve(strict=True)
    evidence = Path(os.environ["YICHEN_ARTIFACT_EVIDENCE"]).resolve(strict=True)
    assert scratch.parent.parent == REPO / ".tmp/managed-runs" and evidence == scratch.parent / "evidence"
    assert tmp_path.resolve().is_relative_to(scratch)
    prior = REPO / "build/v020a01"
    raw_prior = (prior / packaging.MANIFEST).read_bytes()
    original_manifest_sha256 = hashlib.sha256(raw_prior).hexdigest()
    assert original_manifest_sha256 == "c680db7dc080988003b8e05d99285628ded14f1cf4f2f024f6c7540bfdfa51ae"
    manifest = json.loads(raw_prior)
    original_build = manifest["build_id"]
    helper_path = "runtime/maintenance/yichen-updater.exe"
    helper = prior / helper_path
    helper_sha256 = digest_file(helper)
    assert helper_sha256 == next(row["sha256"] for row in manifest["program_files"] if row["path"] == helper_path)

    def manifest_bytes(value):
        return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode("utf-8")

    manifest["build_id"] = None
    # Use the serde order of the exact native seal; detect any canonicalization drift first.
    assert hashlib.sha256(manifest_bytes(manifest)).hexdigest() == original_build
    root = tmp_path / "framework-only"
    startup = (
        "yichen.exe", helper_path, "runtime/beichen-sidecar/beichen-sidecar.exe",
        "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe", "runtime/file-worker/yichen-file-worker.exe",
        "runtime/postgresql/bin/postgres.exe", "maintenance.ps1", "update.bat", "release-source-inputs.json",
    )
    program = [write(root, path, b"inert synthetic framework fixture, not a runnable image\n") for path in startup]
    sources = (REPO / models.SOURCE_LOCK).read_bytes()
    model_rows = models.model_rows_from_source(sources)
    program.extend((write(root, models.SOURCE_CATALOG, sources), write(root, models.MODEL_CATALOG, encoded({
        "schema_version": 1, "kind": models.ASSET_KIND, "files": model_rows,
    }))))
    manifest["version"] = "0.2.1"
    manifest["activation"]["validated_from_build_ids"] = [original_build]
    manifest["program_files"] = sorted(program, key=lambda row: row["path"])
    manifest["build_id"] = hashlib.sha256(manifest_bytes(manifest)).hexdigest()
    raw_target = manifest_bytes(manifest)
    write(root, packaging.MANIFEST, raw_target)
    assert models.local_sealed_model_rows(root, manifest) == model_rows
    assert not any((root / row["path"]).exists() for row in model_rows)

    def verify():
        return subprocess.run([str(helper), "verify", str(root)], cwd=root, capture_output=True,
                              check=False, text=True, encoding="utf-8", timeout=30)

    accepted = verify()
    assert accepted.returncode == 0 and accepted.stdout.strip() == "maintenance.program_inventory_verified", accepted.stderr
    write(root, model_rows[0]["path"], b"unexpected synthetic payload")
    rejected = verify()
    assert rejected.returncode == 2 and rejected.stderr.strip() == "maintenance.program_tree_not_exact", rejected
    receipt = {"schema_version": 1, "scope": "original_020_updater_verify_only_on_synthetic_target",
               "predecessor_manifest_sha256": original_manifest_sha256, "predecessor_build_id": original_build,
               "old_updater_sha256": helper_sha256, "synthetic_target_build_id": manifest["build_id"],
               "synthetic_target_manifest_sha256": hashlib.sha256(raw_target).hexdigest(),
               "framework_files": len(program), "catalog_model_files": len(model_rows), "actual_model_files": 0,
               "verify_framework_only": accepted.stdout.strip(), "verify_unexpected_model": rejected.stderr.strip(),
               "upgrade_applied": False, "production_package_prepared": False}
    with (evidence / "original-020-framework-only-verify.json").open("xb") as stream:
        stream.write(encoded(receipt) + b"\n")
