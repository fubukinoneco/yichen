from __future__ import annotations

import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile

import pytest

from tests.release.fixtures.furnace_reviewer import put, stage_reviewer
from tools.release.furnace_release_assets import FURNACE_MANIFEST, FURNACE_ROOT, MODEL_ID, MODEL_PATH


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("dependency_catalog_generator", ROOT / "tools/release/generate-dependency-catalog.py")
GEN = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GEN)


def stage_webview2_notice(root):
    put(root, GEN.WEBVIEW2_NOTICE, GEN.WEBVIEW2_NOTICE_REPOSITORY.read_bytes())


@pytest.fixture
def catalog_root():
    # Match the real generator's owned-output contract; never weaken its root fence for tests.
    with tempfile.TemporaryDirectory(prefix="dependency-catalog-", dir=ROOT / ".validation") as directory:
        path = Path(directory).resolve()
        assert path.is_relative_to((ROOT / ".validation").resolve())
        stage_webview2_notice(path)
        yield path


def test_real_locked_manifests_derive_deterministic_catalog_without_models_or_python_execution(catalog_root):
    tmp_path = catalog_root
    first = GEN.generate(tmp_path)
    assert len(first["artifacts"]) == 17
    assert GEN.generate(tmp_path, check=True) == first
    rows = {row["id"]: row for row in first["artifacts"]}
    speech = json.loads((ROOT / "core/llm_core/local_deploy/speech_models.json").read_text(encoding="utf-8"))
    expected = next(model for model in speech["models"] if model["operation"] == "text_to_speech")
    assert rows["speech-tts"]["probe"]["files"][0]["sha256"] == expected["files"][0]["sha256"]
    assert rows["speech-tts"]["compressed_size_bytes"] is None
    assert rows["speech-tts"]["packaging_preference"] == "prefer_bundled"
    assert rows["sovits-runtime-cpu"]["probe"]["files"] == []
    assert rows["sovits-weights"]["probe"]["files"] == []
    assert rows["sovits-runtime-gpu"]["probe"]["kind"] == "unavailable"
    assert rows["data-chart-runtime"]["kind"] == "core_runtime"
    assert rows["data-chart-runtime"]["depends_on"] == ["webview2-runtime"]
    assert rows["data-chart-runtime"]["packaging_preference"] == "must_bundle"
    assert rows["nvidia-driver"]["profiles"] == ["gpu_fp32", "gpu_fp16"]
    assert all(row["kind"] != "core_runtime" for row in first["artifacts"] if row["id"].startswith("sovits"))
    assert first["automatic_install"] is first["automatic_download"] is first["offline_import_supported"] is False
    assert {path.name for path in (tmp_path / "runtime").iterdir()} == {"webview2-selection.json"}
    notice = GEN.WEBVIEW2_NOTICE_REPOSITORY.read_bytes()
    assert {"path": GEN.WEBVIEW2_NOTICE, "size_bytes": len(notice),
            "sha256": hashlib.sha256(notice).hexdigest()} in first["sources"]


@pytest.mark.parametrize("change,error", [
    ("missing", "webview2_notice_missing"),
    ("changed", "webview2_notice_source_mismatch"),
])
def test_fixed_runtime_notice_must_match_packaged_source(catalog_root, change, error):
    notice = catalog_root / GEN.WEBVIEW2_NOTICE
    if change == "missing":
        notice.unlink()
    else:
        notice.write_bytes(notice.read_bytes() + b"\nchanged\n")
    with pytest.raises(ValueError, match=error):
        GEN.generate(catalog_root)
    assert not (catalog_root / GEN.CATALOG).exists()


def test_unknown_source_license_and_compressed_size_are_not_fabricated(catalog_root):
    tmp_path = catalog_root
    rows = {row["id"]: row for row in GEN.generate(tmp_path)["artifacts"]}
    assert rows["sovits-runtime-cpu"]["version"] is None
    assert rows["sovits-runtime-cpu"]["license"] is None
    assert rows["sovits-runtime-cpu"]["redistribution"] == "unknown"
    assert rows["sovits-weights"]["compressed_size_bytes"] is None
    assert rows["webview2-runtime"]["installed_size_bytes"] is None
    assert rows["data-chart-runtime"]["version"] is rows["data-chart-runtime"]["license"] is None
    assert rows["data-chart-runtime"]["compressed_size_bytes"] is rows["data-chart-runtime"]["archive_sha256"] is None
    local = json.loads((ROOT / "core/yichen_llm_workbench/local_deploy/local_llm_assets.json").read_text(encoding="utf-8"))
    assert rows["llama-runtime"]["compressed_size_bytes"] == local["runtime"]["archive"]["size"]
    assert rows["llama-runtime"]["archive_sha256"] == local["runtime"]["archive"]["sha256"]


@pytest.mark.parametrize("path", ["../outside", "runtime/../outside", "data/private", "runtime\\x", "C:/outside", "runtime/NUL.txt", "runtime/space. "])
def test_generator_rejects_escape_data_and_windows_alias_paths(path):
    with pytest.raises(ValueError, match="path_invalid"):
        GEN.relative(path)


def test_generator_rejects_unknown_sidecar_shape_without_overwriting_candidate(catalog_root):
    tmp_path = catalog_root
    runtime = tmp_path / "runtime"
    runtime.mkdir()
    (runtime / "beichen-sidecar-manifest.json").write_text(json.dumps({"schema_version": 999}), encoding="utf-8")
    with pytest.raises(ValueError, match="sidecar_manifest_invalid"):
        GEN.generate(tmp_path)
    assert not (tmp_path / GEN.CATALOG).exists()
    assert not (tmp_path / "dependency-sources").exists()


def test_catalog_is_no_overwrite_and_check_reports_source_or_catalog_drift(catalog_root):
    tmp_path = catalog_root
    GEN.generate(tmp_path)
    original = (tmp_path / GEN.CATALOG).read_bytes()
    with pytest.raises(ValueError, match="already_exists"):
        GEN.generate(tmp_path)
    assert (tmp_path / GEN.CATALOG).read_bytes() == original
    (tmp_path / GEN.CATALOG).write_bytes(original + b" ")
    with pytest.raises(ValueError, match="catalog_stale"):
        GEN.generate(tmp_path, check=True)


def test_generator_rejects_unowned_output_root(tmp_path):
    with pytest.raises(ValueError, match="root_not_owned"):
        GEN.resource_root(ROOT / "tools")


def test_duplicate_json_keys_are_rejected_not_last_wins():
    with pytest.raises(ValueError, match="duplicate_json_key"):
        json.loads('{"schema_version":1,"schema_version":2}', object_pairs_hook=GEN._pairs)


def test_v1_default_and_explicit_generation_keep_identical_bytes_and_legacy_fields(catalog_root):
    default = GEN.generate(catalog_root)
    raw = (catalog_root / GEN.CATALOG).read_bytes()
    explicit_root = catalog_root / "explicit"
    stage_webview2_notice(explicit_root)
    assert GEN.generate(explicit_root, schema_version=1) == default
    assert (explicit_root / GEN.CATALOG).read_bytes() == raw
    assert default["schema_version"] == 1
    assert all("startup_required" not in row for row in default["artifacts"])
    ocr = next(row for row in default["artifacts"] if row["id"] == "ocr-runtime")
    assert ocr["profiles"] == ["cpu", "gpu_fp32", "gpu_fp16"]
    assert ocr["packaging_preference"] == "optional_external"


def test_opt_in_v2_separates_startup_packaging_models_and_driver_policy(catalog_root):
    catalog = GEN.generate(catalog_root, schema_version=2)
    assert GEN.generate(catalog_root, check=True, schema_version=2) == catalog
    rows = {row["id"]: row for row in catalog["artifacts"]}
    assert catalog["schema_version"] == 2
    assert {id for id, row in rows.items() if row["startup_required"]} == {
        "desktop-runtime", "beichen-runtime", "workbench-runtime", "postgresql-runtime",
        "webview2-runtime", "data-chart-runtime", "vc-runtime", "ocr-runtime",
    }
    assert {id for id, row in rows.items() if row["packaging_preference"] == "must_bundle"} == {
        "desktop-runtime", "beichen-runtime", "workbench-runtime", "postgresql-runtime",
        "webview2-runtime", "data-chart-runtime", "vc-runtime", "ocr-runtime",
        "speech-runtime", "speech-tts", "speech-stt", "sovits-weights", "llama-runtime", "local-llm-weights",
    }
    assert {id for id, row in rows.items() if row["packaging_preference"] == "optional_external"} == {
        "sovits-runtime-cpu", "sovits-runtime-gpu",
    }
    assert rows["ocr-runtime"]["profiles"] == ["core_only", "cpu", "gpu_fp32", "gpu_fp16"]
    assert rows["ocr-runtime"]["kind"] == "optional_runtime"
    assert "requires this bundled PP-OCR" in rows["ocr-runtime"]["guidance"][0]
    for id in ("speech-tts", "speech-stt", "sovits-weights"):
        assert rows[id]["kind"] == "model_weights"
        assert rows[id]["startup_required"] is False
    assert rows["nvidia-driver"]["kind"] == "driver_guidance"
    assert rows["nvidia-driver"]["packaging_preference"] == "guidance_only"
    gpu = rows["sovits-runtime-gpu"]
    assert gpu["probe"] == {"kind": "unavailable", "reason": "gpu_profile_not_validated"}
    assert gpu["version"] is gpu["archive_sha256"] is gpu["license"] is None
    assert gpu["compressed_size_bytes"] is gpu["installed_size_bytes"] is None
    assert gpu["redistribution"] == "unknown"
    assert catalog["automatic_install"] is catalog["automatic_download"] is catalog["offline_import_supported"] is False


@pytest.fixture
def staged_reviewer(catalog_root, monkeypatch):
    authority = catalog_root / "authority"
    staged = catalog_root / "staged"
    locks = stage_reviewer(authority, staged)
    stage_webview2_notice(staged)
    # Only the local-reviewer source belongs to this synthetic authority.
    read_reviewer = GEN.canonical_reviewer
    monkeypatch.setattr(GEN, "canonical_reviewer",
                        lambda _root, *, llvm_openmp: read_reviewer(authority, llvm_openmp=llvm_openmp))
    return staged, locks


def test_v2_staged_furnace_is_the_rendered_owner_and_not_a_startup_dependency(staged_reviewer):
    from core.shared.local_llm.assets import LocalLlmAssetCatalog

    root, locks = staged_reviewer
    payload = GEN.generate(root, schema_version=2)
    rows = {row["id"]: row for row in payload["artifacts"]}
    for identifier, expected in locks.items():
        row = rows[identifier]
        assert row["probe"] == {"kind": "locked_files", "files": expected,
                                "required_paths": [lock["path"] for lock in expected]}
        assert row["startup_required"] is False
        assert row["packaging_preference"] == "must_bundle"
    assert FURNACE_ROOT in rows["beichen-runtime"]["probe"]["exclude_prefixes"]
    assert not {row["path"] for row in payload["sources"]} & {FURNACE_MANIFEST, MODEL_PATH}
    owner = LocalLlmAssetCatalog.from_resource_root(root / GEN.BEICHEN, model_asset_root=root / "runtime/model-assets")
    checked = owner.verify_all(strict_hash=True)
    assert checked["runtime"]["files"] == 3 and checked["models"][0]["model_id"] == MODEL_ID


def test_installer_catalog_check_requires_reviewer_locks_to_match_the_same_program_seal(staged_reviewer):
    root, locks = staged_reviewer
    manifest = {"schema_version": 1, "model_assets": "embedded"}
    put(root, GEN.PROGRAM_MANIFEST, json.dumps(manifest).encode())
    expected = GEN.generate(root, schema_version=2)
    manifest.update(schema_version=2, program_files=[dict(row) for rows in locks.values() for row in rows])
    put(root, GEN.PROGRAM_MANIFEST, json.dumps(manifest).encode())
    assert GEN.generate(root, schema_version=2, check=True) == expected
    next(row for row in manifest["program_files"] if row["path"] == MODEL_PATH)["sha256"] = "a" * 64
    put(root, GEN.PROGRAM_MANIFEST, json.dumps(manifest).encode())
    with pytest.raises(ValueError, match="furnace_reviewer_payload_mismatch"):
        GEN.generate(root, schema_version=2, check=True)


@pytest.mark.parametrize("change,error", [
    ("missing_owner", "furnace_owner_inventory_missing"),
    ("missing_declared_runtime", "furnace_owner_inventory_mismatch"),
    ("missing_runtime_file", "furnace_reviewer_payload_missing_or_wrong_size"),
    ("missing_model", "furnace_reviewer_payload_missing_or_wrong_size"),
    ("tampered_same_size_model", "furnace_reviewer_payload_mismatch"),
    ("extra_workbench", "foreign_furnace_asset"),
])
def test_v2_furnace_metadata_cannot_cover_absent_wrong_or_duplicated_staged_bytes(staged_reviewer, change, error):
    root, locks = staged_reviewer
    manifest_path = "runtime/beichen-sidecar-manifest.json"
    runtime_file = next(row["path"] for row in locks["llama-runtime"] if row["path"].endswith("/llama-server.exe"))
    if change == "missing_owner":
        (root / manifest_path).unlink()
    elif change == "missing_declared_runtime":
        receipt = json.loads((root / manifest_path).read_bytes())
        receipt["files"] = [row for row in receipt["files"] if not row["path"].endswith("/llama-server.exe")]
        put(root, manifest_path, json.dumps(receipt).encode())
    elif change == "missing_runtime_file":
        (root / runtime_file).unlink()
    elif change == "missing_model":
        (root / MODEL_PATH).unlink()
    elif change == "tampered_same_size_model":
        file = root / MODEL_PATH
        file.write_bytes(file.read_bytes()[::-1])
    else:
        path = "runtime/llm-workbench-sidecar-manifest.json"
        receipt = json.loads((root / path).read_bytes())
        extra = put(root, "runtime/llm-workbench-sidecar/_internal/core/shared/local_llm/local_llm_assets.json", b"duplicate")
        receipt["files"].append({"path": extra["path"].split("/", 2)[2], "length": extra["size_bytes"], "sha256": extra["sha256"]})
        put(root, path, json.dumps(receipt).encode())
    with pytest.raises(ValueError, match=error):
        GEN.generate(root, schema_version=2)
    assert not (root / GEN.CATALOG).exists()


def test_v2_opt_in_never_reinterprets_or_overwrites_existing_v1(catalog_root):
    GEN.generate(catalog_root)
    before = (catalog_root / GEN.CATALOG).read_bytes()
    with pytest.raises(ValueError, match="catalog_stale"):
        GEN.generate(catalog_root, check=True, schema_version=2)
    with pytest.raises(ValueError, match="catalog_already_exists"):
        GEN.generate(catalog_root, schema_version=2)
    assert (catalog_root / GEN.CATALOG).read_bytes() == before


@pytest.mark.parametrize("version", [0, 3, True, 1.0, "2", None])
def test_schema_selection_rejects_unknown_or_coerced_versions_before_reading(version, monkeypatch):
    monkeypatch.setattr(GEN, "resource_root", lambda _: pytest.fail("Unsupported schema touched the filesystem."))
    with pytest.raises(ValueError, match="catalog_schema_unsupported"):
        GEN.generate(Path("unread"), schema_version=version)


def test_cli_v2_is_explicit_and_reports_the_selected_schema(catalog_root, monkeypatch, capsys):
    monkeypatch.setattr("sys.argv", ["generate-dependency-catalog.py", "--resource-root",
        str(catalog_root), "--schema-version", "2"])
    assert GEN.main() == 0
    result = json.loads(capsys.readouterr().out)
    assert result == {"status": "catalog_generated", "schema_version": 2,
        "artifacts": 17, "automatic_install": False}
