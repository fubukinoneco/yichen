from __future__ import annotations

import argparse
import ast
from email.parser import Parser
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from typing import Any, Literal


PROTOCOL = "yichen.llm-workbench-ocr-worker.v1"
PP_ENGINE = "pp_ocr_v5_mobile_cpu"
PP_ENGINE_ID = "pp-ocrv5-mobile-cpu"
DEEPSEEK_ENGINE = "deep_seek_ocr_gpu"
DEEPSEEK_ENGINE_ID = "deepseek-ocr-nvidia-gpu"
DEEPSEEK_RUNTIME_REQUIRED = "required"
DEEPSEEK_RUNTIME_DEFERRED = "deferred"
EXPECTED_RUNTIME_VERSIONS = {
    "torch": "2.6.0+cu124",
    "torchvision": "0.21.0+cu124",
}
EXPECTED_CUDA_BUILD_VERSION = "12.4"
DEFERRED_DEEPSEEK_ENTRIES = (
    "accelerate",
    "functorch",
    "psutil",
    "torch",
    "torchgen",
    "torchvision",
)
PP_MAX_RSS_BYTES = 4 * 1024 * 1024 * 1024
DEEPSEEK_MAX_RSS_BYTES = 16 * 1024 * 1024 * 1024
_HARDWARE_UNAVAILABLE_REASONS = {
    "cuda_runtime_unavailable",
    "cuda_bf16_unavailable",
}


def _exchange(
    executable: Path,
    ocr_runtime_root: Path,
    environment: dict[str, str],
    payload: dict[str, object],
    *,
    timeout_seconds: int,
) -> tuple[dict[str, object], str]:
    creation_flags = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0
    try:
        with tempfile.TemporaryDirectory(prefix="yichen-packaged-ocr-worker-") as cwd:
            completed = subprocess.run(
                [
                    str(executable),
                    "--ocr-worker",
                    "--ocr-runtime-root",
                    str(ocr_runtime_root),
                ],
                input=json.dumps(payload, ensure_ascii=True, separators=(",", ":")),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                env=environment,
                cwd=cwd,
                timeout=timeout_seconds,
                check=False,
                creationflags=creation_flags,
            )
    except subprocess.TimeoutExpired as error:
        raise RuntimeError(
            f"packaged OCR worker timed out after {timeout_seconds} seconds"
        ) from error

    diagnostic = completed.stderr.casefold()
    forbidden_diagnostics = (
        "downloading",
        "downloaded",
        "model source check",
        "fallback to remote",
        "connection refused",
        "failed to connect",
        "network is unreachable",
        "proxyerror",
    )
    if any(marker in diagnostic for marker in forbidden_diagnostics):
        raise RuntimeError("packaged OCR worker attempted a download or remote fallback")
    if completed.returncode != 0:
        raise RuntimeError(
            f"packaged OCR worker exited {completed.returncode}: "
            f"{completed.stderr[-2000:]}"
        )
    try:
        response = json.loads(completed.stdout)
    except (TypeError, ValueError) as error:
        raise RuntimeError("packaged OCR worker returned invalid JSON") from error
    if not isinstance(response, dict):
        raise RuntimeError("packaged OCR worker returned a non-object response")
    return response, completed.stderr[-2000:]


def _fixture(candidate: Path, target: Path) -> None:
    python_runtime = candidate / "runtime" / "ocr-runtime" / "python-runtime"
    sys.path.insert(0, str(python_runtime))
    from PIL import Image, ImageDraw, ImageFont

    font = ImageFont.truetype(
        str(
            candidate
            / "runtime"
            / "ocr-runtime"
            / "assets"
            / "fonts"
            / "NotoSansSC-VF.ttf"
        ),
        88,
    )
    image = Image.new("RGB", (1440, 320), "white")
    ImageDraw.Draw(image).text((48, 88), "YICHEN OCR TEST 123", fill="black", font=font)
    image.save(target, format="PNG")


def _metadata(path: Path) -> tuple[str, str]:
    message = Parser().parsestr(path.read_text(encoding="utf-8"))
    name = str(message.get("Name") or "").strip()
    version = str(message.get("Version") or "").strip()
    if not name or not version:
        raise RuntimeError(f"packaged distribution metadata is incomplete: {path}")
    return name, version


def _literal_assignments(path: Path) -> dict[str, object]:
    try:
        tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    except (OSError, SyntaxError) as error:
        raise RuntimeError(f"packaged Python version module is invalid: {path}") from error
    values: dict[str, object] = {}
    for statement in tree.body:
        name: str | None = None
        value: ast.expr | None = None
        if isinstance(statement, ast.Assign) and len(statement.targets) == 1:
            target = statement.targets[0]
            if isinstance(target, ast.Name):
                name = target.id
                value = statement.value
        elif isinstance(statement, ast.AnnAssign) and isinstance(statement.target, ast.Name):
            name = statement.target.id
            value = statement.value
        if name is not None and isinstance(value, ast.Constant):
            values[name] = value.value
    return values


def _verify_runtime_identity(
    ocr_runtime_root: Path,
    deepseek_runtime_policy: Literal["required", "deferred"] = DEEPSEEK_RUNTIME_REQUIRED,
) -> dict[str, str]:
    python_runtime = (ocr_runtime_root / "python-runtime").resolve(strict=True)
    distributions = sorted(
        (path for path in python_runtime.rglob("*.dist-info") if path.is_dir()),
        key=lambda path: path.as_posix().casefold(),
    )
    retired = [path for path in distributions if "+cpu" in path.name.casefold()]
    if retired:
        names = ", ".join(path.name for path in retired)
        raise RuntimeError(
            f"packaged OCR runtime contains retired CPU distribution metadata: {names}"
        )

    if deepseek_runtime_policy == DEEPSEEK_RUNTIME_DEFERRED:
        staged_entries = [
            name
            for name in DEFERRED_DEEPSEEK_ENTRIES
            if (python_runtime / name).exists()
        ]
        staged_distributions: list[str] = []
        for distribution in distributions:
            try:
                name, _ = _metadata(distribution / "METADATA")
            except RuntimeError:
                continue
            if name.casefold() in {"accelerate", "psutil", "torch", "torchvision"}:
                staged_distributions.append(distribution.name)
        bin_root = python_runtime / "bin"
        staged_launchers = (
            [
                path.name
                for path in bin_root.iterdir()
                if path.is_file()
                and (
                    path.name.casefold()
                    in {"accelerate.exe", "torchfrtrace.exe", "torchrun.exe"}
                    or path.name.casefold().startswith("accelerate-")
                )
            ]
            if bin_root.is_dir()
            else []
        )
        if staged_entries or staged_distributions or staged_launchers:
            staged = sorted(staged_entries + staged_distributions + staged_launchers)
            raise RuntimeError(
                "packaged OCR runtime contains deferred DeepSeek runtime artifacts: "
                + ", ".join(staged)
            )
        return {"deepseek_ocr_runtime": "deferred_not_packaged"}
    if deepseek_runtime_policy != DEEPSEEK_RUNTIME_REQUIRED:
        raise RuntimeError("packaged DeepSeek runtime policy is invalid")

    observed: dict[str, str] = {}
    for expected_name, expected_version in EXPECTED_RUNTIME_VERSIONS.items():
        matches: list[tuple[Path, str]] = []
        for distribution in distributions:
            metadata_path = distribution / "METADATA"
            if not metadata_path.is_file():
                continue
            name, version = _metadata(metadata_path)
            if name.casefold() == expected_name.casefold():
                matches.append((distribution, version))
        if len(matches) != 1:
            raise RuntimeError(
                f"packaged OCR runtime must contain exactly one {expected_name} distribution"
            )
        distribution, version = matches[0]
        if version != expected_version:
            raise RuntimeError(
                f"packaged {expected_name} version is {version}, expected {expected_version}"
            )
        expected_directory = f"{expected_name}-{expected_version}.dist-info".casefold()
        if distribution.name.casefold() != expected_directory:
            raise RuntimeError(
                f"packaged {expected_name} dist-info identity is not canonical: "
                f"{distribution.name}"
            )
        observed[expected_name] = version

    torch_version = _literal_assignments(python_runtime / "torch" / "version.py")
    if torch_version.get("__version__") != EXPECTED_RUNTIME_VERSIONS["torch"]:
        raise RuntimeError("packaged torch.version.__version__ does not match cu124")
    if torch_version.get("cuda") != EXPECTED_CUDA_BUILD_VERSION:
        raise RuntimeError("packaged torch.version.cuda is not 12.4")
    observed["torch.version.cuda"] = EXPECTED_CUDA_BUILD_VERSION
    return observed


def _sha256_snapshot(value: object, field: str) -> str:
    if (
        not isinstance(value, str)
        or len(value) != 64
        or any(character not in "0123456789abcdef" for character in value)
    ):
        raise RuntimeError(f"packaged OCR capability has no valid {field}")
    return value


def _capability_from_probe(
    probe: dict[str, object], engine_name: str
) -> dict[str, object]:
    capability = probe.get("capability")
    if (
        probe.get("ok") is not True
        or probe.get("resource_limit_enforced") is not True
        or not isinstance(capability, dict)
    ):
        raise RuntimeError(
            f"packaged {engine_name} capability probe failed its hard limit: {probe}"
        )
    return capability


def _verify_dynamic_dependency_versions(capability: dict[str, object]) -> None:
    observed = capability.get("credential_dependency_versions")
    if observed != EXPECTED_RUNTIME_VERSIONS:
        raise RuntimeError(
            "frozen OCR sidecar did not dynamically observe the pinned torch and "
            f"torchvision versions: {observed}"
        )


def _verify_pp_capability(
    probe: dict[str, object],
    deepseek_runtime_policy: Literal["required", "deferred"] = DEEPSEEK_RUNTIME_REQUIRED,
) -> dict[str, object]:
    capability = _capability_from_probe(probe, "PP-OCR")
    if deepseek_runtime_policy == DEEPSEEK_RUNTIME_REQUIRED:
        _verify_dynamic_dependency_versions(capability)
    elif deepseek_runtime_policy == DEEPSEEK_RUNTIME_DEFERRED:
        if capability.get("credential_dependency_versions") != {}:
            raise RuntimeError(
                "deferred DeepSeek runtime leaked dependency credentials into PP-OCR"
            )
    else:
        raise RuntimeError("packaged DeepSeek runtime policy is invalid")
    if (
        capability.get("availability") != "available"
        or capability.get("engine_id") != PP_ENGINE_ID
        or capability.get("device") != "cpu"
        or not isinstance(capability.get("engine_version"), str)
        or capability.get("reason_code") is not None
    ):
        raise RuntimeError(f"packaged PP-OCR capability is unavailable: {probe}")
    _sha256_snapshot(capability.get("model_digest_sha256"), "model digest")
    _sha256_snapshot(capability.get("dependency_digest_sha256"), "dependency digest")
    return capability


def _engine_version_parts(value: object) -> dict[str, str]:
    if not isinstance(value, str) or not value:
        raise RuntimeError("packaged DeepSeek capability has no engine version")
    parts: dict[str, str] = {}
    for item in value.split(";"):
        name, separator, version = item.partition("/")
        if not separator or not name or not version or name in parts:
            raise RuntimeError(f"packaged DeepSeek engine version is invalid: {value}")
        parts[name] = version
    return parts


def _unavailable_reasons(capability: dict[str, object]) -> set[str]:
    detail = capability.get("detail")
    prefix = "Unavailable: "
    return (
        {reason.strip() for reason in detail[len(prefix) :].split(",")}
        if isinstance(detail, str) and detail.startswith(prefix)
        else set()
    )


def _deepseek_probe_disposition(
    probe: dict[str, object], package_profile: Literal["test", "official", "internal"]
) -> tuple[Literal["execute", "skip_hardware_unavailable"], dict[str, object]]:
    capability = _capability_from_probe(probe, "DeepSeek-OCR")
    _verify_dynamic_dependency_versions(capability)
    if (
        capability.get("engine_id") != DEEPSEEK_ENGINE_ID
        or capability.get("device") != "cuda"
        or capability.get("model_id") != "deepseek-ai/DeepSeek-OCR"
        or capability.get("supports_images") is not True
    ):
        raise RuntimeError(f"packaged DeepSeek capability identity is invalid: {probe}")
    _sha256_snapshot(capability.get("model_digest_sha256"), "model digest")
    _sha256_snapshot(capability.get("dependency_digest_sha256"), "dependency digest")

    if capability.get("availability") == "degraded":
        if capability.get("reason_code") != "llm.workbench.ocr.deepseek_gpu_experimental":
            raise RuntimeError(f"packaged DeepSeek runnable state is invalid: {probe}")
        parts = _engine_version_parts(capability.get("engine_version"))
        if (
            parts.get("torch") != EXPECTED_RUNTIME_VERSIONS["torch"]
            or parts.get("cuda") != EXPECTED_CUDA_BUILD_VERSION
            or not parts.get("transformers")
            or not parts.get("accelerate")
        ):
            raise RuntimeError(
                "frozen DeepSeek sidecar did not observe torch 2.6.0+cu124 with CUDA 12.4"
            )
        return "execute", capability

    if capability.get("availability") != "unavailable":
        raise RuntimeError(f"packaged DeepSeek availability is invalid: {probe}")
    reason_code = capability.get("reason_code")
    prefix = "llm.workbench.ocr."
    detail_reasons = _unavailable_reasons(capability)
    hardware_only = (
        isinstance(reason_code, str)
        and reason_code.startswith(prefix)
        and reason_code[len(prefix) :] in _HARDWARE_UNAVAILABLE_REASONS
        and bool(detail_reasons)
        and detail_reasons <= _HARDWARE_UNAVAILABLE_REASONS
        and capability.get("engine_version") is None
    )
    if package_profile == "test" and hardware_only:
        return "skip_hardware_unavailable", capability
    raise RuntimeError(
        f"{package_profile} package requires runnable DeepSeek CUDA/BF16 capability: {probe}"
    )


def _limits(timeout_ms: int, max_rss_bytes: int) -> dict[str, int]:
    return {
        "timeout_ms": timeout_ms,
        "max_input_bytes": 64 * 1024 * 1024,
        "max_output_bytes": 3 * 1024 * 1024,
        "max_rss_bytes": max_rss_bytes,
    }


def _probe(
    executable: Path,
    ocr_runtime_root: Path,
    environment: dict[str, str],
    engine: str,
    limits: dict[str, int],
    *,
    timeout_seconds: int,
) -> tuple[dict[str, object], str]:
    return _exchange(
        executable,
        ocr_runtime_root,
        environment,
        {
            "protocol": PROTOCOL,
            "operation": "probe",
            "engine": engine,
            "checked_at_unix_ms": max(1, int(time.time() * 1000)),
            "limits": limits,
        },
        timeout_seconds=timeout_seconds,
    )


def _execute(
    executable: Path,
    ocr_runtime_root: Path,
    environment: dict[str, str],
    engine: str,
    engine_id: str,
    capability: dict[str, object],
    fixture: Path,
    limits: dict[str, int],
    *,
    experiment_id: str,
    timeout_seconds: int,
) -> tuple[dict[str, object], str]:
    source_digest = hashlib.sha256(fixture.read_bytes()).hexdigest()
    invocation = {
        "experiment_id": experiment_id,
        "input_path": str(fixture),
        "source_sha256": source_digest,
        "config_sha256": "0" * 64,
        "expected_engine_version": capability.get("engine_version"),
        "expected_model_revision": capability.get("model_revision"),
        "model_digest_sha256": capability.get("model_digest_sha256"),
        "dependency_digest_sha256": capability.get("dependency_digest_sha256"),
        "policy_revision": 1,
        **limits,
    }
    response, stderr_tail = _exchange(
        executable,
        ocr_runtime_root,
        environment,
        {
            "protocol": PROTOCOL,
            "operation": "execute",
            "engine": engine,
            "limits": limits,
            "invocation": invocation,
        },
        timeout_seconds=timeout_seconds,
    )
    result = response.get("result")
    pages = result.get("pages") if isinstance(result, dict) else None
    first_page = pages[0] if isinstance(pages, list) and len(pages) == 1 else None
    text = first_page.get("text") if isinstance(first_page, dict) else None
    if (
        response.get("ok") is not True
        or response.get("resource_limit_enforced") is not True
        or not isinstance(result, dict)
        or result.get("engine_id") != engine_id
        or result.get("engine_version") != capability.get("engine_version")
        or result.get("model_digest_sha256") != capability.get("model_digest_sha256")
        or result.get("dependency_digest_sha256")
        != capability.get("dependency_digest_sha256")
        or result.get("source_sha256") != source_digest
        or not isinstance(first_page, dict)
        or first_page.get("source_sha256") != source_digest
        or not isinstance(text, str)
        or "YICHEN" not in text.upper()
    ):
        raise RuntimeError(
            f"packaged {engine_id} execution did not recognize the fixture: {response}"
        )
    warnings = first_page.get("warnings")
    return (
        {
            "engine_id": engine_id,
            "engine_version": result.get("engine_version"),
            "recognized_text": text,
            "warnings": warnings if isinstance(warnings, list) else [],
            "wall_time_ms": result.get("wall_time_ms"),
            "peak_rss_bytes": result.get("peak_rss_bytes"),
        },
        stderr_tail,
    )


def _controlled_environment(
    detector: Path,
    recognizer: Path,
    deepseek_model: Path,
    font: Path,
    deepseek_runtime_policy: Literal["required", "deferred"] = DEEPSEEK_RUNTIME_REQUIRED,
) -> dict[str, str]:
    environment = dict(os.environ)
    removed_names = {
        "PYTHONHOME",
        "PYTHONPATH",
        "VIRTUAL_ENV",
        "CONDA_PREFIX",
        "CUDA_HOME",
        "YICHEN_OCR_MODEL_CONTENT_SHA256",
        "YICHEN_OCR_DEPENDENCY_CONTENT_SHA256",
        "YICHEN_OCR_DEPENDENCY_VERSIONS_JSON",
        "YICHEN_PP_OCRV5_MODEL_REVISION",
        "YICHEN_DEEPSEEK_OCR_MODEL_REVISION",
        "YICHEN_ENABLE_DEEPSEEK_OCR_GPU",
        "YICHEN_DEEPSEEK_OCR_MODEL_DIR",
    }
    removed_names.update(
        name for name in environment if name.upper().startswith("CUDA_PATH")
    )
    for name in removed_names:
        environment.pop(name, None)
    offline_proxy = "http://127.0.0.1:9"
    environment.update(
        {
            "HF_HUB_OFFLINE": "1",
            "HF_DATASETS_OFFLINE": "1",
            "HF_HUB_DISABLE_TELEMETRY": "1",
            "TRANSFORMERS_OFFLINE": "1",
            "TOKENIZERS_PARALLELISM": "false",
            "PATH": "",
            "PADDLE_PDX_DISABLE_MODEL_SOURCE_CHECK": "True",
            "PADDLE_PDX_LOCAL_FONT_FILE_PATH": str(font),
            "YICHEN_PP_OCRV5_DET_MODEL_DIR": str(detector),
            "YICHEN_PP_OCRV5_REC_MODEL_DIR": str(recognizer),
            "HTTP_PROXY": offline_proxy,
            "HTTPS_PROXY": offline_proxy,
            "ALL_PROXY": offline_proxy,
            "http_proxy": offline_proxy,
            "https_proxy": offline_proxy,
            "all_proxy": offline_proxy,
            "NO_PROXY": "",
            "no_proxy": "",
        }
    )
    if deepseek_runtime_policy == DEEPSEEK_RUNTIME_REQUIRED:
        environment.update(
            {
                "YICHEN_ENABLE_DEEPSEEK_OCR_GPU": "1",
                "YICHEN_DEEPSEEK_OCR_MODEL_DIR": str(deepseek_model),
                "YICHEN_OCR_DEPENDENCY_VERSIONS_JSON": json.dumps(
                    EXPECTED_RUNTIME_VERSIONS,
                    sort_keys=True,
                    separators=(",", ":"),
                ),
            }
        )
    elif deepseek_runtime_policy == DEEPSEEK_RUNTIME_DEFERRED:
        environment["YICHEN_ENABLE_DEEPSEEK_OCR_GPU"] = "0"
    else:
        raise RuntimeError("packaged DeepSeek runtime policy is invalid")
    return environment


def _verify_candidate_profile(candidate: Path, package_profile: str) -> None:
    manifest_path = candidate / "yichen-release-manifest.json"
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, TypeError, ValueError) as error:
        raise RuntimeError("candidate release manifest is unavailable or invalid") from error
    if not isinstance(manifest, dict) or manifest.get("package_profile") != package_profile:
        raise RuntimeError(
            "packaged OCR verification profile does not match the candidate manifest"
        )


def _verify_runtime_manifest(
    candidate: Path,
    deepseek_runtime_policy: Literal["required", "deferred"],
) -> dict[str, object]:
    manifest_path = candidate / "runtime" / "ocr-runtime-manifest.json"
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, TypeError, ValueError) as error:
        raise RuntimeError("packaged OCR runtime manifest is unavailable or invalid") from error
    if (
        not isinstance(manifest, dict)
        or manifest.get("schema_version") != 1
        or manifest.get("runtime_id") != "yichen-ocr-runtime"
        or manifest.get("pp_ocr_runtime") != "required"
    ):
        raise RuntimeError("packaged OCR runtime manifest identity is invalid")
    if deepseek_runtime_policy == DEEPSEEK_RUNTIME_REQUIRED:
        if manifest.get("deepseek_ocr_runtime") != "required":
            raise RuntimeError("packaged OCR runtime manifest does not require DeepSeek")
    elif deepseek_runtime_policy == DEEPSEEK_RUNTIME_DEFERRED:
        excluded = manifest.get("deepseek_ocr_excluded_entries")
        if (
            manifest.get("deepseek_ocr_runtime") != "deferred_not_packaged"
            or excluded != list(DEFERRED_DEEPSEEK_ENTRIES)
        ):
            raise RuntimeError("packaged OCR runtime manifest does not defer DeepSeek")
    else:
        raise RuntimeError("packaged DeepSeek runtime policy is invalid")
    return manifest


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--candidate-root", required=True)
    parser.add_argument("--workbench-bundle-root")
    parser.add_argument(
        "--package-profile", choices=("test", "official", "internal"), default="test"
    )
    parser.add_argument(
        "--deepseek-runtime-policy",
        choices=(DEEPSEEK_RUNTIME_REQUIRED, DEEPSEEK_RUNTIME_DEFERRED),
        default=DEEPSEEK_RUNTIME_REQUIRED,
    )
    arguments = parser.parse_args()
    package_profile: Literal["test", "official", "internal"] = arguments.package_profile
    deepseek_runtime_policy: Literal["required", "deferred"] = (
        arguments.deepseek_runtime_policy
    )
    candidate = Path(arguments.candidate_root).resolve(strict=True)
    _verify_candidate_profile(candidate, package_profile)
    runtime_manifest = _verify_runtime_manifest(candidate, deepseek_runtime_policy)
    workbench_bundle = (
        Path(arguments.workbench_bundle_root)
        if arguments.workbench_bundle_root
        else candidate / "runtime" / "llm-workbench-sidecar"
    ).resolve(strict=True)
    executable = (workbench_bundle / "llm-workbench-sidecar.exe").resolve(
        strict=True
    )
    ocr_runtime_root = (candidate / "runtime" / "ocr-runtime").resolve(strict=True)
    runtime_identity = _verify_runtime_identity(
        ocr_runtime_root, deepseek_runtime_policy
    )
    model_root = (candidate / "runtime" / "model-assets").resolve(strict=True)
    detector = (model_root / "models" / "ocr" / "pp-ocrv5" / "det").resolve(
        strict=True
    )
    recognizer = (model_root / "models" / "ocr" / "pp-ocrv5" / "rec").resolve(
        strict=True
    )
    deepseek_model_path = model_root / "models" / "ocr" / "deepseek-ocr"
    deepseek_model = deepseek_model_path.resolve(
        strict=deepseek_runtime_policy == DEEPSEEK_RUNTIME_REQUIRED
    )
    font = (
        ocr_runtime_root / "assets" / "fonts" / "NotoSansSC-VF.ttf"
    ).resolve(strict=True)
    environment = _controlled_environment(
        detector,
        recognizer,
        deepseek_model,
        font,
        deepseek_runtime_policy,
    )
    pp_limits = _limits(180_000, PP_MAX_RSS_BYTES)
    deepseek_limits = _limits(20 * 60 * 1000, DEEPSEEK_MAX_RSS_BYTES)

    pp_probe, pp_probe_stderr = _probe(
        executable,
        ocr_runtime_root,
        environment,
        PP_ENGINE,
        pp_limits,
        timeout_seconds=180,
    )
    pp_capability = _verify_pp_capability(pp_probe, deepseek_runtime_policy)

    with tempfile.TemporaryDirectory(prefix="yichen-packaged-ocr-deployment-") as root:
        fixture = Path(root) / "fixture.png"
        _fixture(candidate, fixture)
        pp_execution, pp_execute_stderr = _execute(
            executable,
            ocr_runtime_root,
            environment,
            PP_ENGINE,
            PP_ENGINE_ID,
            pp_capability,
            fixture,
            pp_limits,
            experiment_id="packaged-pp-ocr-deployment-smoke",
            timeout_seconds=300,
        )

        deepseek_probe_stderr = ""
        deepseek_execute_stderr = ""
        if deepseek_runtime_policy == DEEPSEEK_RUNTIME_REQUIRED:
            deepseek_probe, deepseek_probe_stderr = _probe(
                executable,
                ocr_runtime_root,
                environment,
                DEEPSEEK_ENGINE,
                deepseek_limits,
                timeout_seconds=180,
            )
            disposition, deepseek_capability = _deepseek_probe_disposition(
                deepseek_probe, package_profile
            )
            if disposition == "execute":
                deepseek_execution, deepseek_execute_stderr = _execute(
                    executable,
                    ocr_runtime_root,
                    environment,
                    DEEPSEEK_ENGINE,
                    DEEPSEEK_ENGINE_ID,
                    deepseek_capability,
                    fixture,
                    deepseek_limits,
                    experiment_id="packaged-deepseek-ocr-deployment-smoke",
                    timeout_seconds=21 * 60,
                )
                deepseek_summary: dict[str, Any] = {
                    "status": "executed",
                    "cuda_available": True,
                    "bf16_supported": True,
                    **deepseek_execution,
                }
            else:
                hardware_reasons = _unavailable_reasons(deepseek_capability)
                deepseek_summary = {
                    "status": "skipped_hardware_unavailable",
                    "cuda_available": "cuda_runtime_unavailable"
                    not in hardware_reasons,
                    "bf16_supported": "cuda_bf16_unavailable"
                    not in hardware_reasons,
                    "reason_code": deepseek_capability.get("reason_code"),
                    "detail": deepseek_capability.get("detail"),
                }
        else:
            deepseek_summary = {
                "status": "deferred_not_packaged",
                "cuda_available": False,
                "bf16_supported": False,
                "reason_code": "llm.workbench.ocr.runtime_deferred_not_packaged",
                "detail": (
                    "DeepSeek-OCR Python, CUDA, and PyTorch runtimes are not "
                    "part of this package."
                ),
            }

    print(
        json.dumps(
            {
                "operation": "probe+execute",
                "package_profile": package_profile,
                "deepseek_runtime_policy": deepseek_runtime_policy,
                "runtime_manifest": {
                    "pp_ocr_runtime": runtime_manifest["pp_ocr_runtime"],
                    "deepseek_ocr_runtime": runtime_manifest[
                        "deepseek_ocr_runtime"
                    ],
                },
                "runtime_identity": runtime_identity,
                "pp_ocr": pp_execution,
                "deepseek_ocr": deepseek_summary,
                "network_policy": "offline_env_unreachable_proxy_no_fallback",
                "stderr_tails": {
                    "pp_probe": pp_probe_stderr,
                    "pp_execute": pp_execute_stderr,
                    "deepseek_probe": deepseek_probe_stderr,
                    "deepseek_execute": deepseek_execute_stderr,
                },
            },
            ensure_ascii=True,
            separators=(",", ":"),
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
