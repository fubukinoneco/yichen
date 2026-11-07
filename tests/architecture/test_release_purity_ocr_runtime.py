from __future__ import annotations

from pathlib import Path
import hashlib
import json
import os
import shutil
import subprocess
import uuid

import pytest

ROOT = Path(__file__).resolve().parents[2]
PURITY_SCRIPT = ROOT / "tools/release/check-release-purity.ps1"
STAGE_OCR_SCRIPT = ROOT / "tools/release/stage-windows-ocr-runtime.ps1"


def _pwsh() -> str:
    executable = shutil.which("pwsh")
    assert executable is not None
    return executable


def _fixture() -> Path:
    return ROOT / "build" / f".release-purity-ocr-{uuid.uuid4().hex}"


def _write_candidate(candidate: Path) -> None:
    candidate.mkdir(parents=True)
    (candidate / "yichen-release-manifest.json").write_text(
        json.dumps({"product": "易辰", "version": "0.1.0"}),
        encoding="utf-8",
    )
    beichen_config = (
        candidate
        / "runtime/beichen-sidecar/_internal/core/llm_core/config/channels.json"
    )
    beichen_config.parent.mkdir(parents=True)
    beichen_config.write_text(
        json.dumps({"channels": []}),
        encoding="utf-8",
    )
    workbench_internal = candidate / "runtime/llm-workbench-sidecar/_internal"
    workbench_config = (
        workbench_internal / "core/yichen_llm_workbench/config/channels.json"
    )
    workbench_config.parent.mkdir(parents=True)
    workbench_config.write_text(
        json.dumps(
            {
                "channels": []
            }
        ),
        encoding="utf-8",
    )
    (candidate / "runtime/ocr-runtime/python-runtime/numpy").mkdir(parents=True)
    for relative in (
        "tool_packages/resource_index.stage1/manifest.json",
        "tool_packages/resource_index.stage1/versions/4/manifest.json",
        "tool_packages/resource_index.stage1/versions/3/manifest.json",
        "tool_packages/resource_index.stage1/versions/2/manifest.json",
        "tool_packages/resource_index.stage1/versions/1/manifest.json",
        "tool_packages/resource_index.stage2/manifest.json",
        "tool_packages/resource_index.stage2/versions/5/manifest.json",
        "tool_packages/resource_index.stage3/manifest.json",
        "tool_packages/resource_index.stage3/versions/2/manifest.json",
        "tool_packages/resource_index.stage3/versions/1/manifest.json",
    ):
        destination = candidate / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes((ROOT / relative).read_bytes())
    workbench_runtime = candidate / "runtime/llm-workbench-sidecar"
    workbench_runtime.mkdir(parents=True, exist_ok=True)
    (workbench_runtime / "llm-workbench-sidecar.exe").write_bytes(b"runtime")
    (workbench_internal / "base_library.zip").write_bytes(b"runtime")
    (workbench_internal / "python313.dll").write_bytes(b"runtime")
    for package_id in ("browser.service", "beichen.target", "resource_index.structure"):
        relative = Path("tool_packages") / package_id / "manifest.json"
        destination = workbench_internal / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes((ROOT / relative).read_bytes())


def test_purity_gate_rejects_missing_stage3_v1_manifest() -> None:
    candidate = _fixture()
    _write_candidate(candidate)
    legacy = candidate / "tool_packages/resource_index.stage3/versions/1/manifest.json"
    legacy.unlink()
    try:
        result = _run(candidate)
        assert result.returncode != 0
        assert "Required resource tool-package manifest is unavailable" in result.stderr
    finally:
        shutil.rmtree(candidate)


def _run(candidate: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            _pwsh(),
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            str(PURITY_SCRIPT),
            "-CandidateRoot",
            str(candidate),
            "-VerifiedOcrRuntime",
        ],
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )


@pytest.mark.parametrize("relative", ["resource-data", "RESOURCE-DATA", "nested/resource-data",
    "runtime/ocr-runtime/python-runtime/numpy/resource-data"])
def test_resource_data_is_never_an_ocr_purity_exception(relative: str) -> None:
    candidate = _fixture()
    _write_candidate(candidate)
    resource = candidate / relative
    resource.mkdir(parents=True)
    try:
        result = _run(candidate)
        assert result.returncode != 0
        assert "forbidden" in result.stderr and "resource-data" in result.stderr.lower()
        assert resource.is_dir(), "purity checks reject, never erase user resources"
    finally:
        shutil.rmtree(candidate)


def test_verified_ocr_dependency_build_paths_do_not_fail_purity() -> None:
    candidate = _fixture()
    _write_candidate(candidate)
    config = candidate / "runtime/ocr-runtime/python-runtime/numpy/__config__.py"
    config.write_text(r'path = "C:\Users\runneradmin\wheel"', encoding="utf-8")
    static_data = candidate / "runtime/ocr-runtime/python-runtime/cv2/data/model.xml"
    static_data.parent.mkdir(parents=True)
    static_data.write_text("static dependency data", encoding="utf-8")
    try:
        result = _run(candidate)
        assert result.returncode == 0, result.stderr
    finally:
        shutil.rmtree(candidate)


def test_ocr_staging_keeps_pp_and_defers_deepseek_runtime(tmp_path: Path) -> None:
    candidate = _fixture()
    candidate.mkdir(parents=True)
    source = tmp_path / "ocr-source"
    python_runtime = source / "python-runtime"
    (python_runtime / "paddle").mkdir(parents=True)
    (python_runtime / "paddle" / "__init__.py").write_text("", encoding="utf-8")
    for entry in ("accelerate", "functorch", "psutil", "torch", "torchgen", "torchvision"):
        (python_runtime / entry).mkdir()
    for distribution in (
        "accelerate-1.1.1.dist-info",
        "psutil-7.0.0.dist-info",
        "torch-2.6.0+cu124.dist-info",
        "torchvision-0.21.0+cu124.dist-info",
    ):
        (python_runtime / distribution).mkdir()
    bin_root = python_runtime / "bin"
    bin_root.mkdir()
    for launcher in ("paddleocr.exe", "accelerate.exe", "torchrun.exe"):
        (bin_root / launcher).write_bytes(b"launcher")

    font_root = source / "assets/fonts"
    font_root.mkdir(parents=True)
    font = font_root / "NotoSansSC-VF.ttf"
    license_file = font_root / "LICENSE-NOTO-CJK-OFL-1.1.txt"
    font.write_bytes(b"font")
    license_file.write_bytes(b"license")
    (font_root / "font-manifest.json").write_text(
        json.dumps(
            {
                "font_family": "Noto Sans SC",
                "version": "test",
                "font_file": font.name,
                "size_bytes": font.stat().st_size,
                "sha256": hashlib.sha256(font.read_bytes()).hexdigest(),
                "license_spdx": "OFL-1.1",
                "license_file": license_file.name,
                "license_size_bytes": license_file.stat().st_size,
                "license_sha256": hashlib.sha256(
                    license_file.read_bytes()
                ).hexdigest(),
            }
        ),
        encoding="utf-8",
    )

    try:
        result = subprocess.run(
            [
                _pwsh(),
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                str(STAGE_OCR_SCRIPT),
                "-CandidateRoot",
                str(candidate),
                "-SourceRoot",
                str(source),
            ],
            check=False,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        assert result.returncode == 0, result.stderr
        staged = candidate / "runtime/ocr-runtime/python-runtime"
        assert (staged / "paddle/__init__.py").is_file()
        assert (staged / "bin/paddleocr.exe").is_file()
        for entry in (
            "accelerate",
            "functorch",
            "psutil",
            "torch",
            "torchgen",
            "torchvision",
            "accelerate-1.1.1.dist-info",
            "psutil-7.0.0.dist-info",
            "torch-2.6.0+cu124.dist-info",
            "torchvision-0.21.0+cu124.dist-info",
        ):
            assert not (staged / entry).exists()
            assert (python_runtime / entry).exists()
        assert not (staged / "bin/accelerate.exe").exists()
        assert not (staged / "bin/torchrun.exe").exists()
        manifest = json.loads(
            (candidate / "runtime/ocr-runtime-manifest.json").read_text(
                encoding="utf-8"
            )
        )
        assert manifest["pp_ocr_runtime"] == "required"
        assert manifest["deepseek_ocr_runtime"] == "deferred_not_packaged"
    finally:
        shutil.rmtree(candidate)


def test_runtime_state_inside_verified_ocr_dependency_root_is_rejected() -> None:
    candidate = _fixture()
    _write_candidate(candidate)
    state = candidate / "runtime/ocr-runtime/python-runtime/numpy/runtime_state/state.bin"
    state.parent.mkdir(parents=True)
    state.write_bytes(b"state")
    try:
        result = _run(candidate)
        assert result.returncode != 0
        assert "forbidden persistent path" in result.stderr
    finally:
        shutil.rmtree(candidate)


def test_machine_local_text_outside_verified_dependency_root_is_rejected() -> None:
    candidate = _fixture()
    _write_candidate(candidate)
    config = candidate / "candidate-config.txt"
    config.write_text("I:\\yichen\\secret", encoding="utf-8")
    try:
        result = _run(candidate)
        assert result.returncode != 0
        assert "candidate-config.txt" in result.stderr
    finally:
        shutil.rmtree(candidate)


@pytest.mark.parametrize("directory", ["qwen3.5-0.8b-q8_0", "qwen3.5-2b-q8_0"])
def test_purity_rejects_retired_model_directories(directory: str) -> None:
    candidate = _fixture()
    _write_candidate(candidate)
    (candidate / "runtime/model-assets/models" / directory).mkdir(parents=True)
    try:
        result = _run(candidate)
        assert result.returncode != 0
        assert "retired bundled model" in result.stderr
    finally:
        shutil.rmtree(candidate)


@pytest.mark.parametrize("model_id", ["qwen3_5_0_8b_q8_0", "qwen3_5_2b_q8_0"])
def test_purity_rejects_retired_system_model_channels(model_id: str) -> None:
    candidate = _fixture()
    _write_candidate(candidate)
    config = candidate / "runtime/llm-workbench-sidecar/_internal/core/yichen_llm_workbench/config/channels.json"
    config.write_text(json.dumps({"channels": [{
        "channel_id": "yichen_local_models", "system_managed": True,
        "enabled": True, "api_key": "", "models": [{"model_id": model_id}],
    }]}), encoding="utf-8")
    try:
        result = _run(candidate)
        assert result.returncode != 0
        assert "retired bundled model channel" in result.stderr
    finally:
        shutil.rmtree(candidate)


OCR_MODEL_FILES = (
    "ocr/pp-ocrv5/det/inference.pdiparams",
    "ocr/pp-ocrv5/det/inference.json",
    "ocr/pp-ocrv5/rec/inference.pdiparams",
    "ocr/pp-ocrv5/rec/inference.json",
    "ocr/deepseek-ocr/model.safetensors.index.json",
    "ocr/deepseek-ocr/model-00001-of-000001.safetensors",
    "ocr/deepseek-ocr/config.json",
)
PP_OCR_MODEL_KEYS = (
    "pp_ocr_detector_params",
    "pp_ocr_detector_graph",
    "pp_ocr_recognizer_params",
    "pp_ocr_recognizer_graph",
)
PP_OCR_SUPPLEMENTARY_FILES = (
    "ocr/pp-ocrv5/README.md",
    "ocr/pp-ocrv5/det/config.json",
    "ocr/pp-ocrv5/det/inference.yml",
    "ocr/pp-ocrv5/rec/config.json",
    "ocr/pp-ocrv5/rec/inference.yml",
    "ocr/pp-ocrv5/rec/README.md",
)


def _model_tree_inventory(models_root: Path, subtree: str = "") -> dict[str, int | str]:
    files = sorted(
        (path for path in (models_root / subtree).rglob("*") if path.is_file()),
        key=lambda path: path.relative_to(models_root).as_posix(),
    )
    tree = hashlib.sha256()
    total_bytes = 0
    for path in files:
        payload = path.read_bytes()
        relative = path.relative_to(models_root).as_posix()
        tree.update(
            f"{relative}\0{len(payload)}\0{hashlib.sha256(payload).hexdigest()}\n".encode("utf-8")
        )
        total_bytes += len(payload)
    return {"file_count": len(files), "total_bytes": total_bytes, "tree_sha256": tree.hexdigest()}


def _stage_models(
    candidate: Path, source: Path, profile: str = "official", *, dry_run: bool = False,
) -> subprocess.CompletedProcess[str]:
    command = [
        _pwsh(), "-NoProfile", "-File",
        str(ROOT / "tools/release/stage-windows-model-assets.ps1"),
        "-CandidateRoot", str(candidate), "-ReuseRoot", str(source), "-Profile", profile,
    ]
    if dry_run:
        command.append("-DryRun")
    return subprocess.run(
        command, capture_output=True, text=True, encoding="utf-8", errors="replace", check=False,
    )


@pytest.mark.parametrize("profile", ["official", "test"])
@pytest.mark.parametrize("missing", [None, *OCR_MODEL_FILES])
def test_model_staging_requires_all_seven_ocr_assets_and_keeps_supplementary_files(
    tmp_path: Path, missing: str | None, profile: str,
) -> None:
    candidate = _fixture()
    source = tmp_path / "source"
    supplementary = "ocr/deepseek-ocr/tokenizer.json"
    for relative in (*OCR_MODEL_FILES, supplementary):
        if relative == missing:
            continue
        path = source / "models" / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"small fixture")
    try:
        result = _stage_models(candidate, source, profile)
        if missing:
            assert result.returncode != 0
            assert "source is incomplete" in result.stderr
            assert not candidate.exists()
        else:
            assert result.returncode == 0, result.stderr
            staged = candidate / "runtime/model-assets/models"
            assert {p.relative_to(staged).as_posix() for p in staged.rglob("*") if p.is_file()} == {
                *OCR_MODEL_FILES, supplementary,
            }
            manifest = json.loads((candidate / "yichen-model-assets-manifest.json").read_text())
            assert manifest["profile"] == profile
            assert len(manifest["present"]) == 7
            assert manifest["missing"] == []
            assert manifest["file_count"] == 8
            inventory = _model_tree_inventory(staged)
            assert {key: manifest[key] for key in inventory} == inventory
    finally:
        if candidate.exists():
            shutil.rmtree(candidate)


@pytest.mark.parametrize(
    "missing, include_deepseek, dry_run",
    [(None, True, False), (None, False, False), (None, True, True)]
    + [(relative, True, False) for relative in OCR_MODEL_FILES[:4]],
)
def test_internal_model_staging_copies_only_the_complete_pp_tree_and_preserves_source(
    tmp_path: Path, missing: str | None, include_deepseek: bool, dry_run: bool,
) -> None:
    candidate = _fixture()
    source = tmp_path / "source"
    selected_files = (*OCR_MODEL_FILES[:4], *PP_OCR_SUPPLEMENTARY_FILES)
    source_files = [*selected_files, "other-model/unused.bin"]
    if include_deepseek:
        source_files.extend((*OCR_MODEL_FILES[4:], "ocr/deepseek-ocr/tokenizer.json"))
    for relative in source_files:
        if relative == missing:
            continue
        path = source / "models" / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(f"fixture:{relative}".encode("utf-8"))
    source_before = {
        path.relative_to(source).as_posix(): path.read_bytes()
        for path in source.rglob("*") if path.is_file()
    }
    try:
        result = _stage_models(candidate, source, "internal", dry_run=dry_run)
        if missing:
            assert result.returncode != 0
            assert "source is incomplete" in result.stderr
            assert not candidate.exists()
        else:
            assert result.returncode == 0, result.stderr
            expected_inventory = _model_tree_inventory(source / "models", "ocr/pp-ocrv5")
            if dry_run:
                manifest = json.loads(result.stdout)
                assert not candidate.exists()
            else:
                staged = candidate / "runtime/model-assets/models"
                assert {
                    path.relative_to(staged).as_posix() for path in staged.rglob("*") if path.is_file()
                } == set(selected_files)
                assert not (staged / "ocr/deepseek-ocr").exists()
                assert not (staged / "other-model").exists()
                assert _model_tree_inventory(staged) == expected_inventory
                manifest = json.loads((candidate / "yichen-model-assets-manifest.json").read_text())
            assert manifest == {
                "schema_version": 1,
                "profile": "internal",
                "source_kind": "embedded",
                "present": list(PP_OCR_MODEL_KEYS),
                "missing": [],
                **expected_inventory,
            }
        assert {
            path.relative_to(source).as_posix(): path.read_bytes()
            for path in source.rglob("*") if path.is_file()
        } == source_before
    finally:
        if candidate.exists():
            shutil.rmtree(candidate)


@pytest.mark.skipif(os.name != "nt", reason="Windows model-source junction validation")
@pytest.mark.parametrize(
    "linked_relative",
    ["models", "models/ocr", "models/ocr/pp-ocrv5", "models/ocr/pp-ocrv5/det"],
)
def test_internal_model_staging_rejects_selected_tree_and_ancestor_junctions(
    tmp_path: Path, linked_relative: str,
) -> None:
    source = tmp_path / "source"
    real_source = tmp_path / "real-source"
    linked_path = Path(linked_relative)
    for relative in OCR_MODEL_FILES[:4]:
        relative_path = Path("models") / relative
        real_file = real_source / relative_path
        real_file.parent.mkdir(parents=True, exist_ok=True)
        real_file.write_bytes(b"small fixture")
        if not relative_path.is_relative_to(linked_path):
            path = source / relative_path
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(real_file.read_bytes())
    link = source / linked_path
    link.parent.mkdir(parents=True, exist_ok=True)
    target = real_source / linked_path
    escaped_link = str(link).replace("'", "''")
    escaped_target = str(target).replace("'", "''")
    command = "\n".join(
        (
            "$ErrorActionPreference = 'Stop'",
            f"New-Item -ItemType Junction -Path '{escaped_link}' -Target '{escaped_target}' | Out-Null",
        )
    )
    junction = subprocess.run(
        [_pwsh(), "-NoProfile", "-Command", command],
        capture_output=True, text=True, encoding="utf-8", errors="replace", check=False,
    )
    assert junction.returncode == 0, junction.stderr
    candidate = _fixture()
    try:
        result = _stage_models(candidate, source, "internal")
        assert result.returncode != 0
        assert "real directories" in result.stderr or "must not contain directory links" in result.stderr
        assert not candidate.exists()
    finally:
        if candidate.exists():
            shutil.rmtree(candidate)


@pytest.mark.parametrize("directory", ["qwen3.5-0.8b-q8_0", "qwen3.5-2b-q8_0"])
def test_model_staging_rejects_retired_source_before_copy(tmp_path: Path, directory: str) -> None:
    source = tmp_path / "source"
    for relative in OCR_MODEL_FILES:
        path = source / "models" / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"small fixture")
    (source / "models" / directory).mkdir()
    candidate = _fixture()
    result = _stage_models(candidate, source)
    assert result.returncode != 0
    assert "retired bundled model" in result.stderr
    assert not candidate.exists()
