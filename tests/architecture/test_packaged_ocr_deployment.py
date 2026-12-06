from __future__ import annotations

from pathlib import Path
import runpy
import sys

import pytest


ROOT = Path(__file__).resolve().parents[2]
SCRIPT_PATH = ROOT / "tools/verify/verify-packaged-ocr-deployment.py"
SCRIPT = runpy.run_path(str(SCRIPT_PATH))
EXPECTED_VERSIONS = {
    "torch": "2.6.0+cu124",
    "torchvision": "0.21.0+cu124",
}
DIGEST = "0" * 64


def _write_distribution(root: Path, name: str, version: str) -> None:
    distribution = root / f"{name}-{version}.dist-info"
    distribution.mkdir(parents=True)
    (distribution / "METADATA").write_text(
        f"Metadata-Version: 2.1\nName: {name}\nVersion: {version}\n",
        encoding="utf-8",
    )


def _runtime_root(
    tmp_path: Path,
    *,
    cuda_version: str | None = "12.4",
    retired_cpu_distribution: bool = False,
) -> Path:
    runtime = tmp_path / "ocr-runtime"
    python_runtime = runtime / "python-runtime"
    torch = python_runtime / "torch"
    torch.mkdir(parents=True)
    (torch / "version.py").write_text(
        "from typing import Optional\n"
        "__version__ = '2.6.0+cu124'\n"
        f"cuda: Optional[str] = {cuda_version!r}\n",
        encoding="utf-8",
    )
    _write_distribution(python_runtime, "torch", EXPECTED_VERSIONS["torch"])
    _write_distribution(
        python_runtime, "torchvision", EXPECTED_VERSIONS["torchvision"]
    )
    if retired_cpu_distribution:
        _write_distribution(python_runtime, "torch", "2.6.0+cpu")
    return runtime


def _deferred_runtime_root(tmp_path: Path) -> Path:
    runtime = tmp_path / "ocr-runtime"
    (runtime / "python-runtime").mkdir(parents=True)
    return runtime


def _pp_capability(**overrides: object) -> dict[str, object]:
    capability: dict[str, object] = {
        "engine_id": "pp-ocrv5-mobile-cpu",
        "device": "cpu",
        "availability": "available",
        "engine_version": "3.0.3",
        "model_digest_sha256": DIGEST,
        "dependency_digest_sha256": DIGEST,
        "credential_dependency_versions": {},
        "reason_code": None,
    }
    capability.update(overrides)
    return capability


def _deepseek_capability(**overrides: object) -> dict[str, object]:
    capability: dict[str, object] = {
        "engine_id": "deepseek-ocr-nvidia-gpu",
        "device": "cuda",
        "model_id": "deepseek-ai/DeepSeek-OCR",
        "supports_images": True,
        "availability": "degraded",
        "engine_version": (
            "torch/2.6.0+cu124;transformers/4.46.3;"
            "accelerate/1.1.1;cuda/12.4"
        ),
        "model_digest_sha256": DIGEST,
        "dependency_digest_sha256": DIGEST,
        "credential_dependency_versions": dict(EXPECTED_VERSIONS),
        "reason_code": "llm.workbench.ocr.deepseek_gpu_experimental",
        "detail": (
            "Local NVIDIA CUDA BF16 execution is available on NVIDIA Test GPU "
            "with 24.0 GiB VRAM."
        ),
    }
    capability.update(overrides)
    return capability


def _probe(capability: dict[str, object]) -> dict[str, object]:
    return {
        "ok": True,
        "resource_limit_enforced": True,
        "capability": capability,
    }


def test_packaged_runtime_identity_requires_cu124_and_cuda_12_4(
    tmp_path: Path,
) -> None:
    observed = SCRIPT["_verify_runtime_identity"](_runtime_root(tmp_path))

    assert observed == {
        **EXPECTED_VERSIONS,
        "torch.version.cuda": "12.4",
    }


def test_packaged_runtime_identity_rejects_any_cpu_dist_info(
    tmp_path: Path,
) -> None:
    runtime = _runtime_root(tmp_path, retired_cpu_distribution=True)

    with pytest.raises(RuntimeError, match="retired CPU distribution metadata"):
        SCRIPT["_verify_runtime_identity"](runtime)


def test_packaged_runtime_identity_rejects_non_cuda_torch_build(
    tmp_path: Path,
) -> None:
    runtime = _runtime_root(tmp_path, cuda_version=None)

    with pytest.raises(RuntimeError, match="torch.version.cuda is not 12.4"):
        SCRIPT["_verify_runtime_identity"](runtime)


def test_deferred_runtime_identity_requires_deepseek_runtime_to_be_absent(
    tmp_path: Path,
) -> None:
    observed = SCRIPT["_verify_runtime_identity"](
        _deferred_runtime_root(tmp_path), "deferred"
    )

    assert observed == {"deepseek_ocr_runtime": "deferred_not_packaged"}


@pytest.mark.parametrize(
    "entry", ["accelerate", "functorch", "psutil", "torch", "torchgen", "torchvision"]
)
def test_deferred_runtime_identity_rejects_deepseek_runtime_entries(
    tmp_path: Path, entry: str
) -> None:
    runtime = _deferred_runtime_root(tmp_path)
    (runtime / "python-runtime" / entry).mkdir()

    with pytest.raises(RuntimeError, match="deferred DeepSeek runtime artifacts"):
        SCRIPT["_verify_runtime_identity"](runtime, "deferred")


def test_deferred_pp_probe_has_no_deepseek_dependency_credential() -> None:
    capability = SCRIPT["_verify_pp_capability"](
        _probe(_pp_capability()), "deferred"
    )

    assert capability["engine_id"] == "pp-ocrv5-mobile-cpu"

    with pytest.raises(RuntimeError, match="leaked dependency credentials"):
        SCRIPT["_verify_pp_capability"](
            _probe(
                _pp_capability(
                    credential_dependency_versions={"torch": "2.6.0+cu124"}
                )
            ),
            "deferred",
        )


def test_deepseek_runnable_probe_proves_frozen_cuda_contract() -> None:
    disposition, capability = SCRIPT["_deepseek_probe_disposition"](
        _probe(_deepseek_capability()), "official"
    )

    assert disposition == "execute"
    assert capability["engine_id"] == "deepseek-ocr-nvidia-gpu"


def test_test_profile_skips_only_an_honest_hardware_gap() -> None:
    capability = _deepseek_capability(
        availability="unavailable",
        engine_version=None,
        reason_code="llm.workbench.ocr.cuda_runtime_unavailable",
        detail="Unavailable: cuda_runtime_unavailable, cuda_bf16_unavailable",
    )

    disposition, _ = SCRIPT["_deepseek_probe_disposition"](
        _probe(capability), "test"
    )

    assert disposition == "skip_hardware_unavailable"


@pytest.mark.parametrize("package_profile", ["official", "internal"])
def test_non_test_profiles_never_skip_missing_cuda_hardware(
    package_profile: str,
) -> None:
    capability = _deepseek_capability(
        availability="unavailable",
        engine_version=None,
        reason_code="llm.workbench.ocr.cuda_runtime_unavailable",
        detail="Unavailable: cuda_runtime_unavailable, cuda_bf16_unavailable",
    )

    with pytest.raises(RuntimeError, match=f"{package_profile} package requires runnable"):
        SCRIPT["_deepseek_probe_disposition"](_probe(capability), package_profile)


def test_internal_profile_cli_preserves_candidate_identity(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    (tmp_path / "yichen-release-manifest.json").write_text(
        '{"package_profile":"internal"}', encoding="utf-8"
    )
    observed = []

    def stop_after_profile(candidate: Path, policy: str) -> None:
        observed.append((candidate, policy))
        raise RuntimeError("profile_identity_verified")

    monkeypatch.setattr(
        sys,
        "argv",
        [
            str(SCRIPT_PATH),
            "--candidate-root", str(tmp_path),
            "--package-profile", "internal",
            "--deepseek-runtime-policy", "deferred",
        ],
    )
    monkeypatch.setitem(
        SCRIPT["main"].__globals__, "_verify_runtime_manifest", stop_after_profile
    )
    with pytest.raises(RuntimeError, match="^profile_identity_verified$"):
        SCRIPT["main"]()
    assert observed == [(tmp_path.resolve(), "deferred")]


@pytest.mark.parametrize("manifest_profile", ["test", "official"])
def test_internal_profile_rejects_different_manifest(
    tmp_path: Path, manifest_profile: str
) -> None:
    (tmp_path / "yichen-release-manifest.json").write_text(
        f'{{"package_profile":"{manifest_profile}"}}', encoding="utf-8"
    )
    with pytest.raises(RuntimeError, match="profile does not match"):
        SCRIPT["_verify_candidate_profile"](tmp_path, "internal")


def test_test_profile_does_not_hide_packaging_failure_behind_missing_cuda() -> None:
    capability = _deepseek_capability(
        availability="unavailable",
        engine_version=None,
        reason_code="llm.workbench.ocr.python_dependency_missing",
        detail="Unavailable: python_dependency_missing, cuda_runtime_unavailable",
    )

    with pytest.raises(RuntimeError, match="test package requires runnable"):
        SCRIPT["_deepseek_probe_disposition"](_probe(capability), "test")


def test_frozen_probe_must_observe_exact_torchvision_version() -> None:
    capability = _deepseek_capability(
        credential_dependency_versions={
            "torch": "2.6.0+cu124",
            "torchvision": "0.21.0+cpu",
        }
    )

    with pytest.raises(RuntimeError, match="dynamically observe the pinned"):
        SCRIPT["_deepseek_probe_disposition"](_probe(capability), "official")


def test_worker_environment_cannot_use_host_python_cuda_or_network(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv("PATH", "host-tools")
    monkeypatch.setenv("PYTHONPATH", "host-python")
    monkeypatch.setenv("CUDA_PATH_V12_3", "host-cuda")

    environment = SCRIPT["_controlled_environment"](
        tmp_path / "det",
        tmp_path / "rec",
        tmp_path / "deepseek",
        tmp_path / "font.ttf",
    )

    assert environment["PATH"] == ""
    assert "PYTHONPATH" not in environment
    assert "CUDA_PATH_V12_3" not in environment
    assert environment["HF_HUB_OFFLINE"] == "1"
    assert environment["TRANSFORMERS_OFFLINE"] == "1"
    assert environment["HTTPS_PROXY"] == "http://127.0.0.1:9"


def test_deferred_worker_environment_disables_deepseek_without_affecting_pp(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv("YICHEN_ENABLE_DEEPSEEK_OCR_GPU", "1")
    monkeypatch.setenv("YICHEN_DEEPSEEK_OCR_MODEL_DIR", "host-model")
    monkeypatch.setenv("YICHEN_OCR_DEPENDENCY_VERSIONS_JSON", '{"torch":"host"}')

    environment = SCRIPT["_controlled_environment"](
        tmp_path / "det",
        tmp_path / "rec",
        tmp_path / "deepseek",
        tmp_path / "font.ttf",
        "deferred",
    )

    assert environment["YICHEN_ENABLE_DEEPSEEK_OCR_GPU"] == "0"
    assert "YICHEN_DEEPSEEK_OCR_MODEL_DIR" not in environment
    assert "YICHEN_OCR_DEPENDENCY_VERSIONS_JSON" not in environment
    assert environment["YICHEN_PP_OCRV5_DET_MODEL_DIR"].endswith("det")


def test_deferred_runtime_manifest_is_explicit_and_fenced(tmp_path: Path) -> None:
    candidate = tmp_path / "candidate"
    manifest = candidate / "runtime/ocr-runtime-manifest.json"
    manifest.parent.mkdir(parents=True)
    manifest.write_text(
        __import__("json").dumps(
            {
                "schema_version": 1,
                "runtime_id": "yichen-ocr-runtime",
                "pp_ocr_runtime": "required",
                "deepseek_ocr_runtime": "deferred_not_packaged",
                "deepseek_ocr_excluded_entries": list(
                    SCRIPT["DEFERRED_DEEPSEEK_ENTRIES"]
                ),
            }
        ),
        encoding="utf-8",
    )

    observed = SCRIPT["_verify_runtime_manifest"](candidate, "deferred")

    assert observed["deepseek_ocr_runtime"] == "deferred_not_packaged"


def test_release_verifier_passes_profile_to_the_dynamic_ocr_gate() -> None:
    verifier = (
        ROOT / "tools/release/verify-windows-test-candidate.ps1"
    ).read_text(encoding="utf-8")
    gate = SCRIPT_PATH.read_text(encoding="utf-8")

    assert "--package-profile $PackageProfile" in verifier
    assert "& python -B `\n" in verifier
    assert "--deepseek-runtime-policy deferred" in verifier
    assert "deferred_not_packaged" in verifier
    assert "torch-2.6.0+cu124.dist-info" not in verifier
    assert '"--ocr-worker"' in gate
    assert '"operation": "execute"' in gate
    assert 'DEEPSEEK_ENGINE = "deep_seek_ocr_gpu"' in gate
    assert '"torch": "2.6.0+cu124"' in gate
    assert '"torchvision": "0.21.0+cu124"' in gate
    assert 'EXPECTED_CUDA_BUILD_VERSION = "12.4"' in gate
    assert 'package_profile == "test" and hardware_only' in gate
    assert '"status": "deferred_not_packaged"' in gate
