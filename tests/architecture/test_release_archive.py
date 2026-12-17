from __future__ import annotations

import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import subprocess
import zipfile

import pytest


ROOT = Path(__file__).resolve().parents[2]
MODULE_PATH = ROOT / "tools/release/create_verified_release_archive.py"
SPEC = importlib.util.spec_from_file_location("create_verified_release_archive", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
ARCHIVE_MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ARCHIVE_MODULE)


APPROVED_MODEL_DIRECTORY = "runtime/model-assets/models/qwen3.5-0.8b-q8_0"
APPROVED_MODEL_PATH = f"{APPROVED_MODEL_DIRECTORY}/Qwen3.5-0.8B-Q8_0.gguf"


@pytest.mark.parametrize("empty_directory", [True, False])
def test_approved_model_path_is_admitted_before_content_validation(
    tmp_path: Path, empty_directory: bool,
) -> None:
    root = tmp_path / "candidate"
    target = root / APPROVED_MODEL_PATH
    target.parent.mkdir(parents=True)
    expected: dict[str, Path] = {}
    if not empty_directory:
        target.write_bytes(b"synthetic model; path admission only")
        expected[APPROVED_MODEL_PATH] = target
    assert ARCHIVE_MODULE._collect_candidate_files(root) == expected


def test_approved_model_path_is_admitted_in_sha256_sums() -> None:
    ARCHIVE_MODULE._parse_sha256_sums(
        ("a" * 64 + "  " + APPROVED_MODEL_PATH + "\n").encode()
    )


@pytest.mark.parametrize("directory,empty_directory", [
    ("qwen3.5-0.8b-q8_0", False),
    ("qwen3.5-2b-q8_0", True),
    ("qwen3.5-2b-q8_0", False),
])
def test_unadmitted_models_are_rejected_before_archive_collection(
    tmp_path: Path, directory: str, empty_directory: bool,
) -> None:
    root = tmp_path / "candidate"
    target = root / "runtime/model-assets/models" / directory
    target.mkdir(parents=True)
    if not empty_directory:
        (target / "model.gguf").write_bytes(b"retired")
    with pytest.raises(ARCHIVE_MODULE.ArchiveValidationError, match="retired bundled model"):
        ARCHIVE_MODULE._collect_candidate_files(root)
    relative = f"runtime/model-assets/models/{directory}/model.gguf"
    with pytest.raises(ARCHIVE_MODULE.ArchiveValidationError, match="retired bundled model"):
        ARCHIVE_MODULE._parse_sha256_sums(
            ("a" * 64 + "  " + relative + "\n").encode()
        )


@pytest.mark.parametrize("relative", [
    "nested/" + APPROVED_MODEL_PATH,
    "nested/qwen3.5-0.8b-q8_0/model.gguf",
    "Qwen3.5-0.8B-Q8_0.gguf",
    "nested/Qwen3.5-0.8B-Q8_0.gguf",
    APPROVED_MODEL_PATH.lower(),
    APPROVED_MODEL_PATH.replace("runtime/", "Runtime/", 1),
    APPROVED_MODEL_PATH.replace("qwen3.5-0.8b-q8_0", "Qwen3.5-0.8B-Q8_0"),
    f"{APPROVED_MODEL_DIRECTORY}/extra.txt",
    f"{APPROVED_MODEL_DIRECTORY}/nested/Qwen3.5-0.8B-Q8_0.gguf",
    "nested/Qwen3.5-2B-Q8_0/model.gguf",
    "Qwen3.5-2B-Q8_0.gguf",
    "nested/Qwen3.5-2B-Q8_0.gguf",
])
def test_unadmitted_model_paths_are_rejected_by_collection_and_sums(
    tmp_path: Path, relative: str,
) -> None:
    root = tmp_path / "candidate"
    target = root / relative
    target.parent.mkdir(parents=True)
    target.write_bytes(b"unadmitted model path")
    with pytest.raises(ARCHIVE_MODULE.ArchiveValidationError, match="retired bundled model"):
        ARCHIVE_MODULE._collect_candidate_files(root)
    with pytest.raises(ARCHIVE_MODULE.ArchiveValidationError, match="retired bundled model"):
        ARCHIVE_MODULE._parse_sha256_sums(
            ("a" * 64 + "  " + relative + "\n").encode()
        )


# Use checksum text so trailing dots cannot be normalized by the filesystem.
@pytest.mark.parametrize("relative", [
    f"{APPROVED_MODEL_DIRECTORY}./Qwen3.5-0.8B-Q8_0.gguf",
    APPROVED_MODEL_PATH + ".",
    "nested/Qwen3.5-2B-Q8_0./model.gguf",
    "nested/Qwen3.5-2B-Q8_0.gguf.",
])
def test_trailing_dot_model_aliases_are_rejected_in_sha256_sums(relative: str) -> None:
    with pytest.raises(ARCHIVE_MODULE.ArchiveValidationError, match="retired bundled model"):
        ARCHIVE_MODULE._parse_sha256_sums(
            ("a" * 64 + "  " + relative + "\n").encode()
        )


def test_release_requires_the_seven_ocr_models_and_canonical_qwen() -> None:
    assert ARCHIVE_MODULE.REQUIRED_MODEL_IDS == {
        "pp_ocr_detector_params", "pp_ocr_detector_graph",
        "pp_ocr_recognizer_params", "pp_ocr_recognizer_graph",
        "deepseek_ocr_index", "deepseek_ocr_weights", "deepseek_ocr_config",
        "qwen3_5_0_8b_q8_0",
    }
    assert APPROVED_MODEL_PATH in ARCHIVE_MODULE.REQUIRED_RELATIVE_PATHS


@pytest.mark.parametrize("relative", [
    "resource-data", "RESOURCE-DATA", "nested/resource-data", "runtime/ocr-runtime/python-runtime/numpy/resource-data",
    "nested/resource-data.", "nested/.SECRETS", "runtime/ocr-runtime/python-runtime/local.pfx",
    "nested/.minisign", "nested/personal.KEY",
])
@pytest.mark.parametrize("empty_directory", [True, False])
def test_private_state_is_rejected_before_archive_collection(tmp_path: Path, relative: str, empty_directory: bool):
    root = tmp_path / "candidate"
    target = root / relative
    if empty_directory:
        target.mkdir(parents=True)
    else:
        target.parent.mkdir(parents=True)
        target.write_bytes(b"synthetic user resource root collision")
    with pytest.raises(ARCHIVE_MODULE.ArchiveValidationError, match="forbidden persistent path"):
        ARCHIVE_MODULE._collect_candidate_files(root)
    with pytest.raises(ARCHIVE_MODULE.ArchiveValidationError, match="forbidden persistent path"):
        ARCHIVE_MODULE._parse_sha256_sums(("a" * 64 + "  " + relative + "/ordinary.pdf\n").encode())
    assert target.exists()


def _write_candidate(root: Path) -> None:
    for relative in ARCHIVE_MODULE.REQUIRED_RELATIVE_PATHS:
        if relative == "SHA256SUMS.txt":
            continue
        path = root / Path(relative)
        path.parent.mkdir(parents=True, exist_ok=True)
        source = ROOT / relative
        if relative in (
            ARCHIVE_MODULE.RESOURCE_STAGE1_MANIFESTS
            | ARCHIVE_MODULE.RESOURCE_STAGE2_MANIFESTS
            | ARCHIVE_MODULE.RESOURCE_STAGE3_MANIFESTS
        ):
            path.write_bytes(source.read_bytes())
        elif relative == APPROVED_MODEL_PATH:
            # The existing fixture helpers hash these actual synthetic bytes for
            # the model tree, program inventory, and SHA256SUMS.txt.
            path.write_bytes(b"synthetic Qwen fixture; not production model bytes\n")
        else:
            path.write_bytes((relative + "\n").encode("utf-8"))

    (root / "yichen-release-manifest.json").write_text(
        json.dumps(
            {
                "schema_version": 1,
                "product": "\u6613\u8fb0",
                "version": "0.1.0",
                "platform": "windows-x86_64",
                "executable": "yichen.exe",
                "distribution": "portable-release",
                "package_profile": "official",
                "model_assets": "embedded",
                "temporary_auth_bypass_capable": False,
            },
            ensure_ascii=True,
        ),
        encoding="utf-8",
    )
    _rewrite_model_manifest(root)
    helper = root / "runtime/maintenance/yichen-updater.exe"
    helper.parent.mkdir(parents=True)
    helper.write_bytes(b"synthetic updater, not an executable")
    manifest_path = root / "yichen-release-manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest.update({
        "schema_version": 2, "build_id": "a" * 64,
        "maintenance": {"schema_version": 3, "postgres_major_version": 17,
            "design_layout_version": 5, "helper": "runtime/maintenance/yichen-updater.exe",
            "owner_schema_matrix": json.loads((ROOT / "architecture/release_schema_matrix.json").read_text(encoding="utf-8")),
            "sidecar_schema_matrix": json.loads((ROOT / "architecture/sidecar_schema_matrix.json").read_text(encoding="utf-8")),
            "persistent_owner_catalog": json.loads((ROOT / "architecture/persistent_owner_catalog.json").read_text(encoding="utf-8"))},
    })
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    _rewrite_inventory(root)
    _rewrite_sums(root)


def _rewrite_inventory(root: Path) -> None:
    path = root / "yichen-release-manifest.json"
    manifest = json.loads(path.read_text(encoding="utf-8"))
    manifest["program_files"] = [{"path": file.relative_to(root).as_posix(), "size_bytes": file.stat().st_size,
        "sha256": hashlib.sha256(file.read_bytes()).hexdigest()}
        for file in sorted(root.rglob("*")) if file.is_file()
        and file.name not in {"SHA256SUMS.txt", "yichen-release-manifest.json"}]
    path.write_text(json.dumps(manifest), encoding="utf-8")


def _rewrite_model_manifest(root: Path) -> None:
    (root / "yichen-model-assets-manifest.json").write_text(
        json.dumps(
            {
                "schema_version": 1,
                "profile": "official",
                "source_kind": "embedded",
                "present": sorted(ARCHIVE_MODULE.REQUIRED_MODEL_IDS),
                "missing": [],
                **_model_tree_metadata(root),
            }
        ),
        encoding="utf-8",
    )


def _model_tree_metadata(root: Path) -> dict[str, int | str]:
    model_root = root / "runtime/model-assets/models"
    files = sorted(item for item in model_root.rglob("*") if item.is_file())
    digest = hashlib.sha256()
    total_bytes = 0
    for path in files:
        relative = path.relative_to(model_root).as_posix()
        content = path.read_bytes()
        total_bytes += len(content)
        digest.update(
            f"{relative}\0{len(content)}\0{hashlib.sha256(content).hexdigest()}\n".encode(
                "utf-8"
            )
        )
    return {
        "file_count": len(files),
        "total_bytes": total_bytes,
        "tree_sha256": digest.hexdigest(),
    }


def _rewrite_sums(root: Path) -> None:
    lines = []
    for path in sorted(item for item in root.rglob("*") if item.is_file()):
        relative = path.relative_to(root).as_posix()
        if relative == "SHA256SUMS.txt":
            continue
        lines.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {relative}")
    (root / "SHA256SUMS.txt").write_text(
        "\n".join(lines) + "\n",
        encoding="utf-8",
        newline="\n",
    )


def test_release_archive_is_exact_deflated_and_fully_verified(tmp_path: Path) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    archive = tmp_path / "release.zip"

    ARCHIVE_MODULE.create_verified_archive(candidate, archive)
    ARCHIVE_MODULE.verify_archive(candidate, archive)

    with zipfile.ZipFile(archive) as release:
        infos = release.infolist()
        assert release.testzip() is None
        assert [info.filename for info in infos] == [
            f"{candidate.name}/{path}"
            for path in sorted(
                item.relative_to(candidate).as_posix()
                for item in candidate.rglob("*")
                if item.is_file()
            )
        ]
        assert all(info.compress_type == zipfile.ZIP_DEFLATED for info in infos)


def test_release_archive_requires_immutable_stage3_v1_manifest(tmp_path: Path) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    legacy = candidate / "tool_packages/resource_index.stage3/versions/1/manifest.json"
    legacy.unlink()
    _rewrite_sums(candidate)

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="missing required files",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_release_archive_requires_immutable_stage1_v1_manifest(tmp_path: Path) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    legacy = candidate / "tool_packages/resource_index.stage1/versions/1/manifest.json"
    legacy.unlink()
    _rewrite_sums(candidate)

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="missing required files",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_release_archive_requires_immutable_stage1_v2_manifest(tmp_path: Path) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    legacy = candidate / "tool_packages/resource_index.stage1/versions/2/manifest.json"
    legacy.unlink()
    _rewrite_sums(candidate)

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="missing required files",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_release_archive_requires_immutable_stage1_v3_manifest(tmp_path: Path) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    legacy = candidate / "tool_packages/resource_index.stage1/versions/3/manifest.json"
    legacy.unlink()
    _rewrite_sums(candidate)

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="missing required files",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


@pytest.mark.parametrize(
    "relative",
    (
        "tool_packages/resource_index.stage1/versions/4/manifest.json",
        "tool_packages/resource_index.stage2/versions/5/manifest.json",
        "tool_packages/resource_index.stage3/versions/2/manifest.json",
    ),
)
def test_release_archive_requires_immediately_previous_manifests(
    tmp_path: Path,
    relative: str,
) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    (candidate / relative).unlink()
    _rewrite_sums(candidate)

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="missing required files",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_release_archive_rejects_changed_stage1_v1_manifest(tmp_path: Path) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    legacy = candidate / "tool_packages/resource_index.stage1/versions/1/manifest.json"
    payload = json.loads(legacy.read_text(encoding="utf-8"))
    payload["tools"][0]["handler_ref"] = "resource.stage1.changed"
    legacy.write_text(json.dumps(payload), encoding="utf-8")
    _rewrite_sums(candidate)

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="manifest bytes changed",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_release_archive_rejects_changed_stage1_v2_manifest(tmp_path: Path) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    legacy = candidate / "tool_packages/resource_index.stage1/versions/2/manifest.json"
    payload = json.loads(legacy.read_text(encoding="utf-8"))
    payload["tools"][0]["handler_ref"] = "resource.stage1.changed"
    legacy.write_text(json.dumps(payload), encoding="utf-8")
    _rewrite_sums(candidate)

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="manifest bytes changed",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_release_archive_rejects_changed_stage1_v3_manifest(tmp_path: Path) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    legacy = candidate / "tool_packages/resource_index.stage1/versions/3/manifest.json"
    payload = json.loads(legacy.read_text(encoding="utf-8"))
    payload["tools"][0]["handler_ref"] = "resource.stage1.changed"
    legacy.write_text(json.dumps(payload), encoding="utf-8")
    _rewrite_sums(candidate)

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="manifest bytes changed",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_release_archive_rejects_changed_stage3_v1_manifest(tmp_path: Path) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    legacy = candidate / "tool_packages/resource_index.stage3/versions/1/manifest.json"
    payload = json.loads(legacy.read_text(encoding="utf-8"))
    payload["tools"][0]["handler_ref"] = "resource.stage3.changed"
    legacy.write_text(json.dumps(payload), encoding="utf-8")
    _rewrite_sums(candidate)

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="manifest bytes changed",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


@pytest.mark.parametrize(
    "relative",
    (
        "tool_packages/resource_index.stage1/versions/4/manifest.json",
        "tool_packages/resource_index.stage2/versions/5/manifest.json",
        "tool_packages/resource_index.stage3/versions/2/manifest.json",
    ),
)
def test_release_archive_rejects_changed_immediately_previous_manifests(
    tmp_path: Path,
    relative: str,
) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    legacy = candidate / relative
    payload = json.loads(legacy.read_text(encoding="utf-8"))
    payload["tools"][0]["handler_ref"] = "resource.changed"
    legacy.write_text(json.dumps(payload), encoding="utf-8")
    _rewrite_sums(candidate)

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="manifest bytes changed",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_release_archive_uses_zip64_for_large_entries(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    large_relative = (
        "runtime/model-assets/models/ocr/deepseek-ocr/"
        "model-00001-of-000001.safetensors"
    )
    (candidate / Path(large_relative)).write_bytes(b"large-model" * 1024)
    _rewrite_model_manifest(candidate)
    _rewrite_inventory(candidate)
    _rewrite_sums(candidate)
    monkeypatch.setattr(zipfile, "ZIP64_LIMIT", 256)
    archive = tmp_path / "release.zip"

    ARCHIVE_MODULE.create_verified_archive(candidate, archive)

    with zipfile.ZipFile(archive) as release:
        info = release.getinfo(f"{candidate.name}/{large_relative}")
        assert info.extract_version >= 45
        assert ARCHIVE_MODULE._has_zip64_extra(info)


@pytest.mark.parametrize("forbidden_name", ["data", "runtime_state", "DATA"])
def test_release_archive_rejects_persistent_path_at_any_depth(
    tmp_path: Path,
    forbidden_name: str,
) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    forbidden = candidate / "runtime" / "nested" / forbidden_name / "state.bin"
    forbidden.parent.mkdir(parents=True)
    forbidden.write_bytes(b"state")

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="forbidden persistent path",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_release_archive_allows_static_data_in_verified_ocr_dependencies(
    tmp_path: Path,
) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    static_data = (
        candidate
        / "runtime/ocr-runtime/python-runtime/cv2/data/haarcascade_frontalface.xml"
    )
    static_data.parent.mkdir(parents=True)
    static_data.write_bytes(b"static dependency data")
    _rewrite_inventory(candidate)
    _rewrite_sums(candidate)

    archive = tmp_path / "release.zip"
    ARCHIVE_MODULE.create_verified_archive(candidate, archive)
    ARCHIVE_MODULE.verify_archive(candidate, archive)


def test_release_archive_rejects_runtime_state_inside_verified_ocr_dependencies(
    tmp_path: Path,
) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    state = (
        candidate
        / "runtime/ocr-runtime/python-runtime/package/runtime_state/state.bin"
    )
    state.parent.mkdir(parents=True)
    state.write_bytes(b"state")

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="forbidden persistent path",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_release_archive_rejects_stale_sha256_manifest(tmp_path: Path) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    (candidate / "yichen.exe").write_bytes(b"changed after SHA256SUMS")

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="program inventory conflicts with checksums",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_release_archive_rejects_stale_model_tree_manifest(tmp_path: Path) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    manifest_path = candidate / "yichen-model-assets-manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["tree_sha256"] = "0" * 64
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    _rewrite_sums(candidate)

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="does not match the packaged model tree",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_release_archive_rejects_official_temporary_auth_capability(
    tmp_path: Path,
) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    manifest_path = candidate / "yichen-release-manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["temporary_auth_bypass_capable"] = True
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    _rewrite_sums(candidate)

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="official embedded-model manifest",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_release_archive_rejects_test_candidate_distribution(tmp_path: Path) -> None:
    candidate = tmp_path / "yichen-v0.1.0-windows-x64"
    candidate.mkdir()
    _write_candidate(candidate)
    manifest_path = candidate / "yichen-release-manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["distribution"] = "portable-test-candidate"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    _rewrite_sums(candidate)

    with pytest.raises(
        ARCHIVE_MODULE.ArchiveValidationError,
        match="official embedded-model manifest",
    ):
        ARCHIVE_MODULE.create_verified_archive(candidate, tmp_path / "release.zip")


def test_purity_gate_rejects_nested_runtime_state_in_pwsh_7(
    tmp_path: Path,
) -> None:
    pwsh = shutil.which("pwsh")
    assert pwsh is not None
    candidate = tmp_path / "candidate"
    state = candidate / "runtime" / "nested" / "runtime_state"
    state.mkdir(parents=True)
    (state / "state.bin").write_bytes(b"state")
    # Reach the nested-state check after satisfying the required model path.
    model = candidate / (
        "runtime/model-assets/models/qwen3.5-0.8b-q8_0/"
        "Qwen3.5-0.8B-Q8_0.gguf"
    )
    model.parent.mkdir(parents=True)
    model.write_bytes(b"synthetic canonical Qwen fixture\n")
    (candidate / "yichen-release-manifest.json").write_text(
        json.dumps({"product": "\u6613\u8fb0", "version": "0.1.0"}),
        encoding="utf-8",
    )

    result = subprocess.run(
        [
            pwsh,
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            str(ROOT / "tools/release/check-release-purity.ps1"),
            "-CandidateRoot",
            str(candidate),
        ],
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    assert result.returncode != 0
    assert "forbidden persistent path" in result.stderr


def test_official_packager_rejects_temporary_auth_before_building() -> None:
    pwsh = shutil.which("pwsh")
    assert pwsh is not None
    result = subprocess.run(
        [
            pwsh,
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            str(ROOT / "tools/release/package-windows-release.ps1"),
            "-PackageProfile",
            "official",
            "-TemporaryAuthBypassCapable",
        ],
        check=False,
        capture_output=True,
        text=True,
        encoding="gb18030",
        errors="replace",
    )
    assert result.returncode != 0
    assert "forbids temporary authentication capability" in result.stderr


def _schema2_candidate(root: Path) -> None:
    _write_candidate(root)


def test_schema2_inventory_and_sha256sums_are_one_program_fact(tmp_path: Path) -> None:
    candidate = tmp_path / "candidate"
    _schema2_candidate(candidate)
    files = ARCHIVE_MODULE._collect_candidate_files(candidate)
    assert ARCHIVE_MODULE._validate_candidate_metadata(files)


@pytest.mark.parametrize("mutation", ["missing", "missing_metadata", "legacy", "unknown", "boolean", "reordered"])
def test_new_official_archives_require_the_complete_persistent_owner_baseline(tmp_path: Path, mutation: str) -> None:
    candidate = tmp_path / "candidate"
    _schema2_candidate(candidate)
    path = candidate / "yichen-release-manifest.json"
    manifest = json.loads(path.read_text(encoding="utf-8"))
    matrix = manifest["maintenance"]["sidecar_schema_matrix"]
    if mutation == "legacy":
        manifest["maintenance"]["schema_version"] = 2
        del manifest["maintenance"]["persistent_owner_catalog"]
        matrix["schema_version"] = 1
        matrix["families"] = [family for family in matrix["families"] if family["owner"] in {
            "beichen.runtime_state", "yichen.personal_pixel_room",
        }]
    elif mutation == "missing":
        matrix["families"].pop()
    elif mutation == "missing_metadata":
        matrix["families"] = [family for family in matrix["families"] if family["owner"] != "yichen.component_instance_metadata"]
    elif mutation == "unknown":
        next(family for family in matrix["families"] if family["owner"] == "yichen.notebook")["engine"] = "json"
    elif mutation == "boolean":
        matrix["families"][3]["target_version"] = True
    else:
        matrix["families"].reverse()
    raw = json.dumps(manifest).encode("utf-8")
    if mutation == "legacy":
        assert ARCHIVE_MODULE._validate_release_manifest(raw) == manifest, "old verification does not mutate a sealed declaration"
    path.write_bytes(raw)
    _rewrite_sums(candidate)
    archive = tmp_path / "refused.zip"
    with pytest.raises(ARCHIVE_MODULE.ArchiveValidationError, match="persistent owner"):
        ARCHIVE_MODULE.create_verified_archive(candidate, archive)
    assert not archive.exists(), "incomplete baseline is rejected before creating any archive"


@pytest.mark.parametrize("support_version", [1, 2])
def test_historical_support_remains_read_only_without_implicit_catalog(tmp_path: Path, support_version: int) -> None:
    candidate = tmp_path / "candidate"
    _write_candidate(candidate)
    manifest = json.loads((candidate / "yichen-release-manifest.json").read_text(encoding="utf-8"))
    support = manifest["maintenance"]
    support["schema_version"] = support_version
    del support["persistent_owner_catalog"]
    if support_version == 1:
        del support["sidecar_schema_matrix"]
    raw = json.dumps(manifest, separators=(",", ":")).encode()
    assert ARCHIVE_MODULE._validate_release_manifest(raw) == manifest
    assert "persistent_owner_catalog" not in support
    with pytest.raises(ARCHIVE_MODULE.ArchiveValidationError, match="current persistent owner baseline"):
        ARCHIVE_MODULE._validate_release_manifest(raw, require_current_owner_contract=True)


@pytest.mark.parametrize("mutation", ["missing", "owner", "leaf", "dependency", "root", "physical_root_template", "physical_root_sources", "preservation", "body_kind", "selector", "unknown_field", "boolean", "reordered"])
def test_new_archive_requires_full_typed_catalog_before_creating_output(tmp_path: Path, mutation: str) -> None:
    candidate = tmp_path / "candidate"
    _write_candidate(candidate)
    path = candidate / "yichen-release-manifest.json"
    manifest = json.loads(path.read_text(encoding="utf-8"))
    catalog = manifest["maintenance"]["persistent_owner_catalog"]
    if mutation == "missing":
        del manifest["maintenance"]["persistent_owner_catalog"]
    elif mutation == "owner":
        catalog["owners"].pop()
    elif mutation == "leaf":
        catalog["owners"][0]["leaves"].pop()
    elif mutation == "dependency":
        owner = next(owner for owner in catalog["owners"] if owner["owner"] == "yichen.identity")
        next(leaf for leaf in owner["leaves"] if leaf["leaf_id"] == "formal-package")["dependencies"] = []
    elif mutation == "root":
        catalog["owners"][0]["leaves"][0]["root_binding"]["paths"] = ["other.json"]
    elif mutation == "physical_root_template":
        catalog["roots"][0]["path_template"] = "other-controlled-root"
    elif mutation == "physical_root_sources":
        first, second = catalog["roots"][:2]
        assert first["construction_sources"] != second["construction_sources"]
        first["construction_sources"], second["construction_sources"] = second["construction_sources"], first["construction_sources"]
    elif mutation == "preservation":
        catalog["owners"][0]["leaves"][0]["preservation"] = "historical_readonly"
    elif mutation == "body_kind":
        catalog["owners"][0]["leaves"][0]["format_descriptor"] = {"kind": "opaque_bytes"}
    elif mutation == "selector":
        catalog["source_bindings"][0]["selector"] = "rust:guess:SCHEMA"
    elif mutation == "unknown_field":
        catalog["owners"][0]["leaves"][0]["unexpected"] = True
    elif mutation == "boolean":
        catalog["schema_version"] = True
    else:
        catalog["owners"].reverse()
    path.write_text(json.dumps(manifest), encoding="utf-8")
    _rewrite_sums(candidate)
    archive = tmp_path / "refused.zip"
    with pytest.raises(ARCHIVE_MODULE.ArchiveValidationError, match="persistent owner|maintenance declaration fields"):
        ARCHIVE_MODULE.create_verified_archive(candidate, archive)
    assert not archive.exists()


@pytest.mark.parametrize("binding", [
    "writer_bindings", "reader_bindings", "codec_bindings", "probe_readers", "integer_format", "literal_format", "nested_format",
])
def test_archive_rejects_cross_leaf_source_binding_swaps_before_creating_output(tmp_path: Path, binding: str) -> None:
    candidate = tmp_path / "candidate"
    _write_candidate(candidate)
    path = candidate / "yichen-release-manifest.json"
    manifest = json.loads(path.read_text(encoding="utf-8"))
    catalog = manifest["maintenance"]["persistent_owner_catalog"]
    reference = json.loads((ROOT / "architecture/persistent_owner_catalog.json").read_text(encoding="utf-8"))
    def leaf(owner: str, identifier: str) -> dict:
        return next(leaf for entry in catalog["owners"] if entry["owner"] == owner
                    for leaf in entry["leaves"] if leaf["leaf_id"] == identifier)
    first, second = leaf("beichen.formal_artifact", "lifecycle"), leaf("beichen.formal_artifact", "tool-results")
    if binding == "probe_readers":
        first, second = first["probe_binding"], second["probe_binding"]
        field = "reader_bindings"
    elif binding.endswith("_format"):
        if binding == "literal_format":
            first, second = leaf("beichen.experience", "shutdown-proof"), leaf("beichen.settings", "napcat")
        elif binding == "nested_format":
            first = leaf("yichen.notebook", "body-codecs")
        first, second = first["format_descriptor"], second["format_descriptor"]
        if binding == "nested_format":
            first = first["fields"][0]["descriptor"]
        field = "source_bindings"
    else:
        field = binding
    assert first[field] != second[field]
    first[field], second[field] = second[field], first[field]
    assert catalog["source_bindings"] == reference["source_bindings"]
    path.write_text(json.dumps(manifest), encoding="utf-8")
    _rewrite_sums(candidate)
    archive = tmp_path / "refused.zip"
    with pytest.raises(ARCHIVE_MODULE.ArchiveValidationError, match="persistent owner"):
        ARCHIVE_MODULE.create_verified_archive(candidate, archive)
    assert not archive.exists()


@pytest.mark.parametrize("relative", [
    "runtime/beichen-sidecar/_internal/beichen_hub/tools/vision_control/.runtime",
    "runtime/vision_control/.runtime/settings.json", "runtime/VISION_CONTROL/.RUNTIME/settings.json",
])
def test_unadmitted_vision_tool_local_state_is_not_a_program_payload(tmp_path: Path, relative: str) -> None:
    candidate = tmp_path / "candidate"
    target = candidate / relative
    if target.suffix == ".json":
        target.parent.mkdir(parents=True)
        target.write_bytes(b"synthetic original owner settings")
    else:
        target.mkdir(parents=True)
    with pytest.raises(ARCHIVE_MODULE.ArchiveValidationError, match="unadmitted vision tool-local"):
        ARCHIVE_MODULE._collect_candidate_files(candidate)
    assert target.exists()


def test_schema2_inventory_cannot_silently_omit_updater_or_user_material(tmp_path: Path) -> None:
    candidate = tmp_path / "candidate"
    _schema2_candidate(candidate)
    manifest_path = candidate / "yichen-release-manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["program_files"] = [entry for entry in manifest["program_files"]
        if entry["path"] != "runtime/maintenance/yichen-updater.exe"]
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    _rewrite_sums(candidate)
    with pytest.raises(ARCHIVE_MODULE.ArchiveValidationError, match="program inventory"):
        ARCHIVE_MODULE._validate_candidate_metadata(ARCHIVE_MODULE._collect_candidate_files(candidate))
