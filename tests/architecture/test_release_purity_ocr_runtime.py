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
QWEN_MODEL_ID = "qwen3_5_0_8b_q8_0"
QWEN_MODEL_DIRECTORY = "qwen3.5-0.8b-q8_0"
QWEN_MODEL_FILE = "Qwen3.5-0.8B-Q8_0.gguf"
QWEN_MODEL_RELATIVE = f"{QWEN_MODEL_DIRECTORY}/{QWEN_MODEL_FILE}"
SYNTHETIC_QWEN = b"synthetic canonical Qwen fixture\n"
BEICHEN_INTERNAL = "runtime/beichen-sidecar/_internal"
WORKBENCH_INTERNAL = "runtime/llm-workbench-sidecar/_internal"
BEICHEN_CHANNELS = f"{BEICHEN_INTERNAL}/core/llm_core/config/channels.json"
WORKBENCH_CONFIG = f"{WORKBENCH_INTERNAL}/core/yichen_llm_workbench/config"
ACTIVE_SIDECAR_RESOURCES = (
    f"{WORKBENCH_CONFIG}/runtime.json",
    f"{WORKBENCH_CONFIG}/settings.json",
    *(f"{root}/core/browser_security/{name}"
      for root in (BEICHEN_INTERNAL, WORKBENCH_INTERNAL)
      for name in ("financial_policy.json", "financial_guard.js")),
)
RETIRED_SIDECAR_PAYLOADS = (
    f"{WORKBENCH_CONFIG}/channels.json",
    f"{WORKBENCH_CONFIG}/search.json",
    *(f"{WORKBENCH_CONFIG}/templates/{name}.json"
      for name in ("deepseek", "glm", "ollama", "openai", "qwen", "volcengine")),
    f"{BEICHEN_INTERNAL}/core/browser_security/financial_policy_cases.json",
    f"{WORKBENCH_INTERNAL}/core/browser_security/financial_policy_cases.json",
)


def _write_synthetic_qwen(models_root: Path) -> None:
    model = models_root / QWEN_MODEL_RELATIVE
    model.parent.mkdir(parents=True, exist_ok=True)
    model.write_bytes(SYNTHETIC_QWEN)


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
    _write_synthetic_qwen(candidate / "runtime/model-assets/models")
    beichen_config = candidate / BEICHEN_CHANNELS
    beichen_config.parent.mkdir(parents=True)
    beichen_config.write_text(
        json.dumps({"channels": []}),
        encoding="utf-8",
    )
    workbench_internal = candidate / WORKBENCH_INTERNAL
    for relative in ACTIVE_SIDECAR_RESOURCES:
        source = ROOT / relative.split("/_internal/", 1)[1]
        target = candidate / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)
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


@pytest.mark.parametrize("relative", RETIRED_SIDECAR_PAYLOADS)
def test_purity_rejects_each_retired_sidecar_payload(tmp_path: Path, relative: str) -> None:
    candidate = tmp_path / "candidate"
    _write_candidate(candidate)
    obsolete = candidate / relative
    obsolete.parent.mkdir(parents=True, exist_ok=True)
    obsolete.write_text("{}", encoding="utf-8")

    result = _run(candidate)

    assert result.returncode != 0
    assert "obsolete sidecar payload" in result.stderr
    assert relative in result.stderr.replace("\\", "/")
    assert obsolete.is_file()


@pytest.mark.parametrize("relative", ACTIVE_SIDECAR_RESOURCES)
def test_purity_requires_retained_sidecar_resources(tmp_path: Path, relative: str) -> None:
    candidate = tmp_path / "candidate"
    _write_candidate(candidate)
    (candidate / relative).unlink()

    result = _run(candidate)

    assert result.returncode != 0
    assert "is unavailable" in result.stderr
    assert relative in result.stderr.replace("\\", "/")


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


@pytest.mark.parametrize("relative,marker", [
    ("runtime/.SecrETS/staged.bin", "forbidden persistent path"),
    ("runtime/ocr-runtime/python-runtime/data/local.KEY", "forbidden persistent path"),
    ("runtime/ocr-runtime/python-runtime/certifi/untrusted.pem", "secret-like"),
])
def test_private_material_is_never_a_dependency_exception(tmp_path: Path, relative: str, marker: str) -> None:
    candidate = tmp_path / "candidate"
    _write_candidate(candidate)
    path = candidate / relative
    path.parent.mkdir(parents=True, exist_ok=True)
    fixture = b"-----BEGIN " + b"PRIVATE KEY-----" if path.suffix == ".pem" else b"synthetic"
    path.write_bytes(fixture)
    result = _run(candidate)
    assert result.returncode != 0 and marker in result.stderr
    assert path.read_bytes() == fixture


def test_verified_ocr_dependency_build_paths_do_not_fail_purity() -> None:
    candidate = _fixture()
    _write_candidate(candidate)
    config = candidate / "runtime/ocr-runtime/python-runtime/numpy/__config__.py"
    config.write_text(r'path = "C:\Users\runneradmin\wheel"', encoding="utf-8")
    config.with_name("cacert.pem").write_text("-----BEGIN CERTIFICATE-----", encoding="ascii")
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
    python_runtime.mkdir(parents=True)
    deferred_entries = (
        "accelerate", "functorch", "psutil", "torch", "torchgen", "torchvision",
        "accelerate-1.1.1.dist-info",
        "psutil-7.0.0.dist-info",
        "torch-2.6.0+cu124.dist-info",
        "torchvision-0.21.0+cu124.dist-info",
    )
    for entry in deferred_entries:
        (python_runtime / entry).mkdir()
    kept = {
        "paddle/__init__.py": b"version = 'fixture'\n",
        "paddle/config-3.py": b"config = True\n",
        "paddle/CaseSensitive.py": b"value = 1\n",
        "paddle/__pycache__/__init__.cpython-312.pyc": b"unknown tag",
        "paddle/__pycache__/__init__.cpython-313.opt-3.pyc": b"unknown optimization",
        "paddle/__pycache__/__init__.cpython-313.pyo": b"unknown suffix",
        "paddle/__pycache__/casesensitive.cpython-313.pyc": b"no exact source spelling",
        "paddle/__pycache__/sourceless.cpython-313.pyc": b"no source",
        "paddle/__pycache__/source_directory.cpython-313.pyc": b"source name is a directory",
        "paddle/__pycache__/data.bin": b"non-cache resource",
        "paddle/nested/__pycache__/__init__.cpython-313.pyc": b"no source in same package",
        "paddle/sourceless.pyc": b"sourceless module",
        "paddle/config-3.pyc": b"legacy layout",
        "paddle/config-3.pyo": b"legacy suffix",
        "shim.py": b"value = 2\n",
        "bin/wrapper.py": b"value = 3\n",
        "bin/paddleocr.exe": b"launcher",
    }
    redundant = (
        "paddle/__pycache__/__init__.cpython-313.pyc",
        "paddle/__pycache__/__init__.cpython-313.opt-1.pyc",
        "paddle/__pycache__/__init__.cpython-313.opt-2.pyc",
        "paddle/__pycache__/config-3.cpython-313.pyc",
        "__pycache__/shim.cpython-313.pyc",
        "bin/__pycache__/wrapper.cpython-313.pyc",
    )
    deferred_launchers = ("bin/accelerate.exe", "bin/accelerate-config.exe", "bin/torchrun.exe")
    python_files = kept | dict.fromkeys(redundant, b"generated cache") | dict.fromkeys(
        deferred_launchers, b"deferred launcher"
    )
    for relative, content in python_files.items():
        path = python_runtime / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
    (python_runtime / "paddle/source_directory.py").mkdir()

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
    (source / "assets/sample.py").write_bytes(b"value = 4\n")
    asset_cache = source / "assets/__pycache__/sample.cpython-313.pyc"
    asset_cache.parent.mkdir()
    asset_cache.write_bytes(b"asset outside Python runtime")

    def snapshot(root: Path) -> dict[str, bytes]:
        return {
            path.relative_to(root).as_posix(): path.read_bytes()
            for path in root.rglob("*") if path.is_file()
        }

    source_before = snapshot(source)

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
        runtime = candidate / "runtime/ocr-runtime"
        staged = runtime / "python-runtime"
        for entry in deferred_entries:
            assert not (staged / entry).exists()
            assert (python_runtime / entry).exists()
        assert (staged / "paddle/source_directory.py").is_dir()
        expected = {f"python-runtime/{relative}": content for relative, content in kept.items()}
        expected.update(
            (relative, content) for relative, content in source_before.items()
            if relative.startswith("assets/")
        )
        assert snapshot(runtime) == expected
        assert snapshot(source) == source_before
        manifest = json.loads(
            (candidate / "runtime/ocr-runtime-manifest.json").read_text(
                encoding="utf-8"
            )
        )
        assert manifest["pp_ocr_runtime"] == "required"
        assert manifest["deepseek_ocr_runtime"] == "deferred_not_packaged"
        assert manifest["file_count"] == len(expected)
        assert manifest["total_bytes"] == sum(map(len, expected.values()))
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


@pytest.mark.parametrize("directory,accepted", [
    (QWEN_MODEL_DIRECTORY, True),
    ("qwen3.5-2b-q8_0", False),
])
def test_purity_distinguishes_canonical_and_retired_model_directories(
    directory: str, accepted: bool,
) -> None:
    candidate = _fixture()
    _write_candidate(candidate)
    (candidate / "runtime/model-assets/models" / directory).mkdir(parents=True, exist_ok=True)
    try:
        result = _run(candidate)
        assert (result.returncode == 0) is accepted, result.stderr
        if not accepted:
            assert "retired bundled model" in result.stderr
    finally:
        shutil.rmtree(candidate)


@pytest.mark.parametrize("model_id,accepted", [
    (QWEN_MODEL_ID, True),
    ("qwen3_5_2b_q8_0", False),
])
def test_purity_distinguishes_canonical_and_retired_system_model_channels(
    model_id: str, accepted: bool,
) -> None:
    candidate = _fixture()
    _write_candidate(candidate)
    config = candidate / BEICHEN_CHANNELS
    config.write_text(json.dumps({"channels": [{
        "channel_id": "yichen_local_models", "system_managed": True,
        "enabled": False, "api_key": "", "models": [{"model_id": model_id}],
    }]}), encoding="utf-8")
    try:
        result = _run(candidate)
        assert (result.returncode == 0) is accepted, result.stderr
        if not accepted:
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


def _model_tree_inventory(
    models_root: Path, subtrees: tuple[str, ...] = ("",),
) -> dict[str, int | str]:
    files = sorted(
        (
            path for subtree in subtrees
            for path in (models_root / subtree).rglob("*") if path.is_file()
        ),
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
    # Match synthetic Qwen content without consulting production model metadata.
    repo = source.parent
    script = repo / "tools/release/stage-windows-model-assets.ps1"
    script.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(ROOT / "tools/release/stage-windows-model-assets.ps1", script)
    catalog = repo / "core/shared/local_llm/local_llm_assets.json"
    catalog.parent.mkdir(parents=True, exist_ok=True)
    catalog.write_text(json.dumps({"models": [{
        "model_id": QWEN_MODEL_ID,
        "directory": f"models/{QWEN_MODEL_DIRECTORY}",
        "file": {
            "path": QWEN_MODEL_FILE,
            "size": len(SYNTHETIC_QWEN),
            "sha256": hashlib.sha256(SYNTHETIC_QWEN).hexdigest(),
        },
    }]}), encoding="utf-8")
    command = [
        _pwsh(), "-NoProfile", "-File",
        str(script),
        "-CandidateRoot", str(candidate), "-ReuseRoot", str(source), "-Profile", profile,
    ]
    if dry_run:
        command.append("-DryRun")
    return subprocess.run(
        command, cwd=repo, capture_output=True, text=True, encoding="utf-8",
        errors="replace", check=False,
    )


@pytest.mark.parametrize("profile", ["official", "test"])
@pytest.mark.parametrize("missing", [None, *OCR_MODEL_FILES])
def test_model_staging_requires_all_seven_ocr_assets_and_keeps_supplementary_files(
    tmp_path: Path, missing: str | None, profile: str,
) -> None:
    candidate = tmp_path / "build" / "candidate"
    source = tmp_path / "source"
    supplementary = "ocr/deepseek-ocr/tokenizer.json"
    for relative in (*OCR_MODEL_FILES, supplementary):
        if relative == missing:
            continue
        path = source / "models" / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"small fixture")
    _write_synthetic_qwen(source / "models")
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
                *OCR_MODEL_FILES, supplementary, QWEN_MODEL_RELATIVE,
            }
            manifest = json.loads((candidate / "yichen-model-assets-manifest.json").read_text())
            assert manifest["profile"] == profile
            assert len(manifest["present"]) == 8
            assert QWEN_MODEL_ID in manifest["present"]
            assert manifest["missing"] == []
            assert manifest["file_count"] == 9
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
def test_internal_model_staging_copies_pp_and_canonical_qwen_and_preserves_source(
    tmp_path: Path, missing: str | None, include_deepseek: bool, dry_run: bool,
) -> None:
    candidate = tmp_path / "build" / "candidate"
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
    _write_synthetic_qwen(source / "models")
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
            expected_inventory = _model_tree_inventory(
                source / "models", ("ocr/pp-ocrv5", QWEN_MODEL_DIRECTORY),
            )
            if dry_run:
                manifest = json.loads(result.stdout)
                assert not candidate.exists()
            else:
                staged = candidate / "runtime/model-assets/models"
                assert {
                    path.relative_to(staged).as_posix() for path in staged.rglob("*") if path.is_file()
                } == {*selected_files, QWEN_MODEL_RELATIVE}
                assert not (staged / "ocr/deepseek-ocr").exists()
                assert not (staged / "other-model").exists()
                assert _model_tree_inventory(staged) == expected_inventory
                manifest = json.loads((candidate / "yichen-model-assets-manifest.json").read_text())
            assert {**manifest, "present": sorted(manifest["present"])} == {
                "schema_version": 1,
                "profile": "internal",
                "source_kind": "embedded",
                "present": sorted([*PP_OCR_MODEL_KEYS, QWEN_MODEL_ID]),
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
    for relative in (*OCR_MODEL_FILES[:4], QWEN_MODEL_RELATIVE):
        relative_path = Path("models") / relative
        real_file = real_source / relative_path
        real_file.parent.mkdir(parents=True, exist_ok=True)
        real_file.write_bytes(
            SYNTHETIC_QWEN if relative == QWEN_MODEL_RELATIVE else b"small fixture"
        )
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
    candidate = tmp_path / "build" / "candidate"
    try:
        result = _stage_models(candidate, source, "internal")
        assert result.returncode != 0
        assert "symlinks or reparse points" in result.stderr
        assert not candidate.exists()
    finally:
        if candidate.exists():
            shutil.rmtree(candidate)


@pytest.mark.parametrize("directory,accepted", [
    (QWEN_MODEL_DIRECTORY, True),
    ("qwen3.5-2b-q8_0", False),
])
def test_model_staging_distinguishes_canonical_and_retired_sources(
    tmp_path: Path, directory: str, accepted: bool,
) -> None:
    source = tmp_path / "source"
    for relative in OCR_MODEL_FILES:
        path = source / "models" / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"small fixture")
    _write_synthetic_qwen(source / "models")
    (source / "models" / directory).mkdir(exist_ok=True)
    candidate = tmp_path / "build" / "candidate"
    try:
        result = _stage_models(candidate, source)
        if accepted:
            assert result.returncode == 0, result.stderr
            model = candidate / "runtime/model-assets/models" / QWEN_MODEL_RELATIVE
            assert model.read_bytes() == SYNTHETIC_QWEN
        else:
            assert result.returncode != 0
            assert "retired bundled model" in result.stderr
            assert not candidate.exists()
    finally:
        if candidate.exists():
            shutil.rmtree(candidate)
