"""Isolated local worker for Workbench-owned OCR models.

The worker never downloads models. It receives one JSON request on stdin and
returns one bounded JSON response on stdout. OCR output is ephemeral and this
module has no database, candidate, review, or corpus integration.
"""

from __future__ import annotations

import contextlib
import ctypes
import hashlib
from importlib import metadata
import importlib
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import time
from typing import Any


PROTOCOL = "yichen.llm-workbench-ocr-worker.v1"
PP_ENGINE = "pp_ocr_v5_mobile_cpu"
DEEPSEEK_ENGINE = "deep_seek_ocr_gpu"
PP_ENGINE_ID = "pp-ocrv5-mobile-cpu"
DEEPSEEK_ENGINE_ID = "deepseek-ocr-nvidia-gpu"
DEEPSEEK_DEPENDENCIES = (
    "torch",
    "torchvision",
    "transformers",
    "PIL",
    "numpy",
    "einops",
    "addict",
    "easydict",
    "requests",
    "tqdm",
    "safetensors",
    "tokenizers",
    "huggingface_hub",
    "accelerate",
    "psutil",
)
_DISTRIBUTION_BY_MODULE = {
    "PIL": "Pillow",
    "huggingface_hub": "huggingface-hub",
}
_WINDOWS_NATIVE_ERROR_MODE = 0x0001 | 0x0002 | 0x8000
_WINDOWS_JOB_HANDLE: Any = None


def _response(payload: dict[str, Any]) -> None:
    # Frozen Windows workers can inherit a legacy console codec even when
    # stdout is a pipe. ASCII JSON escapes keep the wire lossless for every
    # Unicode OCR result without depending on that ambient codec.
    encoded = json.dumps(payload, ensure_ascii=True, separators=(",", ":"))
    sys.stdout.write(encoded)
    sys.stdout.flush()


def _suppress_windows_native_error_dialogs() -> bool:
    """Keep an isolated native OCR crash from opening a desktop dialog."""

    if os.name != "nt":
        return True
    try:
        from ctypes import wintypes

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.GetErrorMode.argtypes = []
        kernel32.GetErrorMode.restype = wintypes.UINT
        kernel32.SetErrorMode.argtypes = [wintypes.UINT]
        kernel32.SetErrorMode.restype = wintypes.UINT
        current = int(kernel32.GetErrorMode())
        kernel32.SetErrorMode(current | _WINDOWS_NATIVE_ERROR_MODE)
        return (int(kernel32.GetErrorMode()) & _WINDOWS_NATIVE_ERROR_MODE) == (
            _WINDOWS_NATIVE_ERROR_MODE
        )
    except Exception:
        return False


def _failure(code: str, detail: str) -> dict[str, Any]:
    return {"ok": False, "code": code, "detail": detail[:4096]}


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _managed_content_digest(name: str) -> str | None:
    value = os.environ.get(name, "").strip().lower()
    return (
        value
        if len(value) == 64
        and all(character in "0123456789abcdef" for character in value)
        else None
    )


def _credential_dependency_versions() -> tuple[dict[str, str], bool]:
    raw = os.environ.get("YICHEN_OCR_DEPENDENCY_VERSIONS_JSON", "").strip()
    if not raw:
        return {}, True
    try:
        expected = json.loads(raw)
    except (TypeError, ValueError):
        return {}, False
    if not isinstance(expected, dict) or len(expected) > 32:
        return {}, False
    observed: dict[str, str] = {}
    for name, expected_version in expected.items():
        if not isinstance(name, str) or not isinstance(expected_version, str):
            return {}, False
        try:
            observed[name] = metadata.version(name)
        except metadata.PackageNotFoundError:
            return observed, False
    return observed, observed == expected


def _module_version(name: str) -> str | None:
    try:
        with contextlib.redirect_stdout(sys.stderr):
            module = importlib.import_module(name)
        distribution = _DISTRIBUTION_BY_MODULE.get(name, name)
        try:
            return metadata.version(distribution)
        except metadata.PackageNotFoundError:
            version = getattr(module, "__version__", None)
            return str(version) if version else None
    except Exception:
        return None


def _cuda_runtime() -> tuple[dict[str, Any], bool]:
    observed: dict[str, Any] = {
        "cuda_build_version": None,
        "cuda_device_name": None,
        "cuda_total_memory_bytes": None,
        "cuda_bf16_supported": False,
    }
    try:
        with contextlib.redirect_stdout(sys.stderr):
            import torch

        observed["cuda_build_version"] = torch.version.cuda
        if not torch.cuda.is_available() or torch.cuda.device_count() < 1:
            return observed, False
        properties = torch.cuda.get_device_properties(0)
        observed["cuda_device_name"] = str(properties.name)
        observed["cuda_total_memory_bytes"] = int(properties.total_memory)
        observed["cuda_bf16_supported"] = bool(torch.cuda.is_bf16_supported())
        return observed, bool(torch.version.cuda)
    except Exception:
        return observed, False


def _set_torch_inference_mode(
    model: Any,
    torch_module_type: type[Any],
) -> Any:
    if not isinstance(model, torch_module_type):
        raise RuntimeError("DeepSeek-OCR AutoModel is not a Torch module")
    model.train(False)
    return model


_DEEPSEEK_GROUNDING_PATTERN = re.compile(
    r"(<\|ref\|>(.*?)<\|/ref\|><\|det\|>(.*?)<\|/det\|>)",
    re.DOTALL,
)


def _normalize_deepseek_markdown(value: str) -> str:
    image_index = 0

    def replace(match: re.Match[str]) -> str:
        nonlocal image_index
        label = match.group(2).strip().casefold()
        if label != "image":
            return ""
        replacement = f"\n[image {image_index + 1}]\n"
        image_index += 1
        return replacement

    return (
        _DEEPSEEK_GROUNDING_PATTERN.sub(replace, value)
        .replace("\\coloneqq", ":=")
        .replace("\\eqqcolon", "=:")
        .strip()
    )


def _is_cuda_out_of_memory(error: BaseException) -> bool:
    try:
        import torch

        candidates = [getattr(torch, "OutOfMemoryError", None)]
        candidates.append(getattr(getattr(torch, "cuda", None), "OutOfMemoryError", None))
        types = tuple(item for item in candidates if isinstance(item, type))
        return bool(types) and isinstance(error, types)
    except Exception:
        return False


def _dependency_digest(names: tuple[str, ...]) -> tuple[dict[str, str | None], str]:
    versions = {name: _module_version(name) for name in names}
    encoded = json.dumps(
        versions,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    return versions, _sha256(encoded)


def _model_manifest_digest(
    roots: tuple[Path | None, ...],
    revision: str | None,
) -> str | None:
    if not roots or any(root is None for root in roots):
        return None
    digest = hashlib.sha256()
    digest.update(f"revision:{revision or ''}\n".encode("utf-8"))
    try:
        for root_index, optional_root in enumerate(roots):
            assert optional_root is not None
            root = optional_root.resolve(strict=True)
            entries = sorted(root.rglob("*"), key=lambda item: item.as_posix())
            if len(entries) > 100_000:
                return None
            file_count = 0
            for entry in entries:
                if entry.is_symlink():
                    return None
                if not entry.is_file():
                    continue
                file_count += 1
                relative = entry.relative_to(root).as_posix()
                metadata = entry.stat()
                digest.update(
                    f"{root_index}:{relative}:{metadata.st_size}:{metadata.st_mtime_ns}\n".encode(
                        "utf-8"
                    )
                )
            if file_count == 0:
                return None
    except OSError:
        return None
    return digest.hexdigest()


def _path_from_env(name: str) -> Path | None:
    raw = os.environ.get(name, "").strip()
    if not raw:
        return None
    path = Path(raw).expanduser().resolve()
    return path if path.is_dir() else None


def _apply_unix_memory_limit(max_rss_bytes: int) -> bool:
    try:
        import resource

        soft, hard = resource.getrlimit(resource.RLIMIT_AS)
        desired = max_rss_bytes if hard < 0 else min(max_rss_bytes, hard)
        resource.setrlimit(resource.RLIMIT_AS, (desired, desired))
        return True
    except Exception:
        return False


def _apply_windows_memory_limit(max_rss_bytes: int) -> bool:
    # A worker-owned Job Object keeps the limit in the OS even while native OCR
    # libraries execute. The handle is retained globally for process lifetime.
    global _WINDOWS_JOB_HANDLE
    try:
        from ctypes import wintypes

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

        class IO_COUNTERS(ctypes.Structure):
            _fields_ = [
                ("ReadOperationCount", ctypes.c_ulonglong),
                ("WriteOperationCount", ctypes.c_ulonglong),
                ("OtherOperationCount", ctypes.c_ulonglong),
                ("ReadTransferCount", ctypes.c_ulonglong),
                ("WriteTransferCount", ctypes.c_ulonglong),
                ("OtherTransferCount", ctypes.c_ulonglong),
            ]

        class BASIC_LIMIT_INFORMATION(ctypes.Structure):
            _fields_ = [
                ("PerProcessUserTimeLimit", ctypes.c_longlong),
                ("PerJobUserTimeLimit", ctypes.c_longlong),
                ("LimitFlags", wintypes.DWORD),
                ("MinimumWorkingSetSize", ctypes.c_size_t),
                ("MaximumWorkingSetSize", ctypes.c_size_t),
                ("ActiveProcessLimit", wintypes.DWORD),
                ("Affinity", ctypes.c_size_t),
                ("PriorityClass", wintypes.DWORD),
                ("SchedulingClass", wintypes.DWORD),
            ]

        class EXTENDED_LIMIT_INFORMATION(ctypes.Structure):
            _fields_ = [
                ("BasicLimitInformation", BASIC_LIMIT_INFORMATION),
                ("IoInfo", IO_COUNTERS),
                ("ProcessMemoryLimit", ctypes.c_size_t),
                ("JobMemoryLimit", ctypes.c_size_t),
                ("PeakProcessMemoryUsed", ctypes.c_size_t),
                ("PeakJobMemoryUsed", ctypes.c_size_t),
            ]

        JOB_OBJECT_LIMIT_PROCESS_MEMORY = 0x00000100
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x00002000
        JOB_OBJECT_EXTENDED_LIMIT_INFORMATION = 9
        kernel32.CreateJobObjectW.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR]
        kernel32.CreateJobObjectW.restype = wintypes.HANDLE
        kernel32.SetInformationJobObject.argtypes = [
            wintypes.HANDLE,
            ctypes.c_int,
            ctypes.c_void_p,
            wintypes.DWORD,
        ]
        kernel32.SetInformationJobObject.restype = wintypes.BOOL
        kernel32.GetCurrentProcess.restype = wintypes.HANDLE
        kernel32.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
        kernel32.AssignProcessToJobObject.restype = wintypes.BOOL
        kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
        job = kernel32.CreateJobObjectW(None, None)
        if not job:
            return False
        info = EXTENDED_LIMIT_INFORMATION()
        info.BasicLimitInformation.LimitFlags = (
            JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        )
        info.ProcessMemoryLimit = max_rss_bytes
        if not kernel32.SetInformationJobObject(
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            ctypes.byref(info),
            ctypes.sizeof(info),
        ):
            kernel32.CloseHandle(job)
            return False
        if not kernel32.AssignProcessToJobObject(job, kernel32.GetCurrentProcess()):
            kernel32.CloseHandle(job)
            return False
        _WINDOWS_JOB_HANDLE = job
        return True
    except Exception:
        return False


def _apply_memory_limit(max_rss_bytes: int) -> bool:
    if os.name == "nt":
        return _apply_windows_memory_limit(max_rss_bytes)
    return _apply_unix_memory_limit(max_rss_bytes)


def _peak_rss_bytes() -> int | None:
    try:
        if os.name == "nt":
            from ctypes import wintypes

            class PROCESS_MEMORY_COUNTERS(ctypes.Structure):
                _fields_ = [
                    ("cb", wintypes.DWORD),
                    ("PageFaultCount", wintypes.DWORD),
                    ("PeakWorkingSetSize", ctypes.c_size_t),
                    ("WorkingSetSize", ctypes.c_size_t),
                    ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
                    ("PagefileUsage", ctypes.c_size_t),
                    ("PeakPagefileUsage", ctypes.c_size_t),
                ]

            counters = PROCESS_MEMORY_COUNTERS()
            counters.cb = ctypes.sizeof(counters)
            psapi = ctypes.WinDLL("psapi", use_last_error=True)
            kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
            kernel32.GetCurrentProcess.argtypes = []
            kernel32.GetCurrentProcess.restype = wintypes.HANDLE
            psapi.GetProcessMemoryInfo.argtypes = [
                wintypes.HANDLE,
                ctypes.POINTER(PROCESS_MEMORY_COUNTERS),
                wintypes.DWORD,
            ]
            psapi.GetProcessMemoryInfo.restype = wintypes.BOOL
            if psapi.GetProcessMemoryInfo(
                kernel32.GetCurrentProcess(), ctypes.byref(counters), counters.cb
            ):
                return int(counters.PeakWorkingSetSize)
            return None
        import resource

        peak = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
        return int(peak if sys.platform == "darwin" else peak * 1024)
    except Exception:
        return None


def _capability(
    engine: str, checked_at: int, resource_limit_enforced: bool
) -> dict[str, Any]:
    if engine == PP_ENGINE:
        paddle_version = _module_version("paddle")
        paddleocr_version = _module_version("paddleocr")
        detector = _path_from_env("YICHEN_PP_OCRV5_DET_MODEL_DIR")
        recognizer = _path_from_env("YICHEN_PP_OCRV5_REC_MODEL_DIR")
        model_revision = os.environ.get("YICHEN_PP_OCRV5_MODEL_REVISION") or None
        model_digest = _managed_content_digest(
            "YICHEN_OCR_MODEL_CONTENT_SHA256"
        ) or _model_manifest_digest((detector, recognizer), model_revision)
        dependency_versions, observed_dependency_digest = _dependency_digest(
            ("paddle", "paddleocr", "PIL")
        )
        dependency_digest = _managed_content_digest(
            "YICHEN_OCR_DEPENDENCY_CONTENT_SHA256"
        ) or observed_dependency_digest
        credential_dependency_versions, credential_versions_match = (
            _credential_dependency_versions()
        )
        available = all(
            [
                paddle_version,
                paddleocr_version,
                dependency_versions["PIL"],
                detector,
                recognizer,
                model_digest,
                credential_versions_match,
                resource_limit_enforced,
            ]
        )
        reasons = []
        if (
            not paddle_version
            or not paddleocr_version
            or not dependency_versions["PIL"]
        ):
            reasons.append("python_dependency_missing")
        if not detector or not recognizer:
            reasons.append("local_model_missing")
        elif not model_digest:
            reasons.append("model_manifest_unavailable")
        if not credential_versions_match:
            reasons.append("dependency_credential_mismatch")
        if not resource_limit_enforced:
            reasons.append("hard_memory_limit_unavailable")
        return {
            "engine_id": PP_ENGINE_ID,
            "display_name": "PP-OCRv5 mobile CPU",
            "engine_kind": "lightweight_cpu",
            "availability": "available" if available else "unavailable",
            "device": "cpu",
            "engine_version": paddleocr_version if available else None,
            "model_id": "pp-ocrv5-mobile",
            "model_revision": model_revision,
            "model_digest_sha256": model_digest,
            "dependency_digest_sha256": dependency_digest,
            "credential_dependency_versions": credential_dependency_versions,
            "license_spdx": "Apache-2.0",
            "supports_images": True,
            "supports_pdf": False,
            "max_input_bytes": 64 * 1024 * 1024,
            "reason_code": None
            if available
            else "llm.workbench.ocr." + (reasons[0] if reasons else "unavailable"),
            "detail": "Local-only PP-OCRv5 mobile CPU adapter; no model download is permitted."
            if available
            else "Unavailable: " + ", ".join(reasons),
            "checked_at_unix_ms": max(1, checked_at),
        }

    enabled = os.environ.get("YICHEN_ENABLE_DEEPSEEK_OCR_GPU") == "1"
    torch_version = _module_version("torch")
    transformers_version = _module_version("transformers")
    cuda_runtime, cuda_available = _cuda_runtime()
    model_dir = _path_from_env("YICHEN_DEEPSEEK_OCR_MODEL_DIR")
    model_revision = os.environ.get("YICHEN_DEEPSEEK_OCR_MODEL_REVISION") or None
    model_digest = _managed_content_digest(
        "YICHEN_OCR_MODEL_CONTENT_SHA256"
    ) or _model_manifest_digest((model_dir,), model_revision)
    dependency_versions, observed_dependency_digest = _dependency_digest(
        DEEPSEEK_DEPENDENCIES
    )
    dependency_digest = _managed_content_digest(
        "YICHEN_OCR_DEPENDENCY_CONTENT_SHA256"
    ) or observed_dependency_digest
    credential_dependency_versions, credential_versions_match = (
        _credential_dependency_versions()
    )
    bf16_supported = cuda_runtime.get("cuda_bf16_supported") is True
    runnable = all(
        [
            enabled,
            torch_version,
            transformers_version,
            all(dependency_versions.values()),
            model_dir,
            model_digest,
            credential_versions_match,
            resource_limit_enforced,
            cuda_available,
            bf16_supported,
        ]
    )
    reasons = []
    if not enabled:
        reasons.append("runtime_feature_disabled")
    if (
        not all(dependency_versions.values())
    ):
        reasons.append("python_dependency_missing")
    if not model_dir:
        reasons.append("local_model_missing")
    elif not model_digest:
        reasons.append("model_manifest_unavailable")
    if not credential_versions_match:
        reasons.append("dependency_credential_mismatch")
    if not resource_limit_enforced:
        reasons.append("hard_memory_limit_unavailable")
    if not cuda_available:
        reasons.append("cuda_runtime_unavailable")
    if not bf16_supported:
        reasons.append("cuda_bf16_unavailable")
    cuda_version = cuda_runtime.get("cuda_build_version")
    device_name = cuda_runtime.get("cuda_device_name")
    total_memory = cuda_runtime.get("cuda_total_memory_bytes")
    memory_gib = (
        round(int(total_memory) / (1024**3), 1)
        if isinstance(total_memory, int) and total_memory > 0
        else None
    )
    engine_version = (
        f"torch/{torch_version};transformers/{transformers_version};"
        f"accelerate/{dependency_versions['accelerate']};cuda/{cuda_version}"
        if runnable
        else None
    )
    return {
        "engine_id": DEEPSEEK_ENGINE_ID,
        "display_name": "DeepSeek-OCR NVIDIA GPU",
        "engine_kind": "vision_model",
        "availability": "degraded" if runnable else "unavailable",
        "device": "cuda",
        "engine_version": engine_version,
        "model_id": "deepseek-ai/DeepSeek-OCR",
        "model_revision": model_revision,
        "model_digest_sha256": model_digest,
        "dependency_digest_sha256": dependency_digest,
        "credential_dependency_versions": credential_dependency_versions,
        "license_spdx": "MIT",
        "supports_images": True,
        "supports_pdf": False,
        "max_input_bytes": 64 * 1024 * 1024,
        "reason_code": "llm.workbench.ocr.deepseek_gpu_experimental"
        if runnable
        else "llm.workbench.ocr." + (reasons[0] if reasons else "unavailable"),
        "detail": (
            f"Local NVIDIA CUDA BF16 execution is available on {device_name}"
            + (f" with {memory_gib} GiB VRAM." if memory_gib is not None else ".")
        )
        if runnable
        else "Unavailable: " + ", ".join(reasons),
        "checked_at_unix_ms": max(1, checked_at),
    }


def _image_size(path: Path) -> tuple[int, int]:
    from PIL import Image

    with Image.open(path) as image:
        return int(image.width), int(image.height)


def _normalize_polygon(raw: Any) -> list[dict[str, int]]:
    points: list[dict[str, int]] = []
    if not isinstance(raw, (list, tuple)):
        return points
    for item in raw:
        if isinstance(item, (list, tuple)) and len(item) >= 2:
            points.append({"x": max(0, int(item[0])), "y": max(0, int(item[1]))})
    return points


def _extract_pp_regions(raw_result: Any) -> list[dict[str, Any]]:
    regions: list[dict[str, Any]] = []
    # PaddleOCR 2.x: [[box, (text, confidence)], ...], often wrapped per page.
    candidates = raw_result
    if isinstance(candidates, list) and len(candidates) == 1 and isinstance(candidates[0], list):
        candidates = candidates[0]
    if isinstance(candidates, list):
        for item in candidates:
            if not isinstance(item, (list, tuple)) or len(item) < 2:
                continue
            polygon = _normalize_polygon(item[0])
            text_confidence = item[1]
            if len(polygon) < 3 or not isinstance(text_confidence, (list, tuple)):
                continue
            text = str(text_confidence[0]) if text_confidence else ""
            confidence = float(text_confidence[1]) if len(text_confidence) > 1 else None
            regions.append(
                {
                    "region_id": f"region-{len(regions)}",
                    "order": len(regions),
                    "polygon": polygon,
                    "text": text,
                    "confidence": confidence,
                }
            )
    return regions


def _extract_pp_json(raw_result: Any) -> list[dict[str, Any]]:
    payload = raw_result.get("res", raw_result) if isinstance(raw_result, dict) else {}
    polygons = payload.get("rec_polys") or payload.get("dt_polys") or []
    texts = payload.get("rec_texts") or []
    scores = payload.get("rec_scores") or []
    regions: list[dict[str, Any]] = []
    for index, raw_polygon in enumerate(polygons):
        polygon = _normalize_polygon(raw_polygon)
        if len(polygon) < 3:
            continue
        text = str(texts[index]) if index < len(texts) else ""
        confidence = float(scores[index]) if index < len(scores) else None
        regions.append(
            {
                "region_id": f"region-{len(regions)}",
                "order": len(regions),
                "polygon": polygon,
                "text": text,
                "confidence": confidence,
            }
        )
    return regions


def _run_pp(path: Path) -> tuple[int, int, list[dict[str, Any]], list[str]]:
    detector = _path_from_env("YICHEN_PP_OCRV5_DET_MODEL_DIR")
    recognizer = _path_from_env("YICHEN_PP_OCRV5_REC_MODEL_DIR")
    if not detector or not recognizer:
        raise RuntimeError("local PP-OCRv5 model directories are not configured")
    os.environ.setdefault("PADDLE_PDX_DISABLE_MODEL_SOURCE_CHECK", "True")
    os.environ.setdefault("HF_HUB_OFFLINE", "1")
    os.environ.setdefault("TRANSFORMERS_OFFLINE", "1")
    with contextlib.redirect_stdout(sys.stderr):
        from paddleocr import PaddleOCR

        try:
            ocr = PaddleOCR(
                text_detection_model_name="PP-OCRv5_mobile_det",
                text_detection_model_dir=str(detector),
                text_recognition_model_name="PP-OCRv5_mobile_rec",
                text_recognition_model_dir=str(recognizer),
                device="cpu",
                use_doc_orientation_classify=False,
                use_doc_unwarping=False,
                use_textline_orientation=False,
            )
            prediction = list(ocr.predict(str(path)))
            raw = prediction[0].json if prediction else []
            if callable(raw):
                raw = raw()
            if isinstance(raw, dict):
                regions = _extract_pp_json(raw)
            else:
                regions = _extract_pp_regions(raw)
        except TypeError:
            ocr = PaddleOCR(
                det_model_dir=str(detector),
                rec_model_dir=str(recognizer),
                use_angle_cls=False,
                use_gpu=False,
            )
            regions = _extract_pp_regions(ocr.ocr(str(path), cls=False))
    width, height = _image_size(path)
    warnings = [] if regions else ["llm.workbench.ocr.no_text_detected"]
    return width, height, regions, warnings


def _run_deepseek(
    path: Path,
    continuation_hint: str | None = None,
) -> tuple[int, int, list[dict[str, Any]], list[str]]:
    model_dir = _path_from_env("YICHEN_DEEPSEEK_OCR_MODEL_DIR")
    if not model_dir:
        raise RuntimeError("local DeepSeek-OCR model directory is not configured")
    os.environ.setdefault("HF_HUB_OFFLINE", "1")
    os.environ.setdefault("TRANSFORMERS_OFFLINE", "1")
    with contextlib.redirect_stdout(sys.stderr), tempfile.TemporaryDirectory(
        prefix="yichen-stage3-deepseek-ocr-"
    ) as output_dir:
        import torch
        from torch.nn import Module as TorchModule
        from transformers import AutoModel, AutoTokenizer

        if not torch.cuda.is_available() or torch.cuda.device_count() < 1:
            raise RuntimeError("NVIDIA CUDA is unavailable")
        if not torch.cuda.is_bf16_supported():
            raise RuntimeError("NVIDIA CUDA device does not support bfloat16")
        device = torch.device("cuda:0")
        torch.cuda.set_device(device)
        tokenizer = AutoTokenizer.from_pretrained(
            str(model_dir), trust_remote_code=True, local_files_only=True
        )
        model = _set_torch_inference_mode(
            AutoModel.from_pretrained(
                str(model_dir),
                trust_remote_code=True,
                local_files_only=True,
                use_safetensors=True,
                low_cpu_mem_usage=True,
                torch_dtype=torch.bfloat16,
            ),
            TorchModule,
        )
        model = model.to(device=device, dtype=torch.bfloat16)
        if not hasattr(model, "infer"):
            raise RuntimeError("local DeepSeek-OCR model does not expose the expected infer API")
        prompt = "<image>\n<|grounding|>Convert the document to markdown."
        if continuation_hint:
            prompt += (
                "\nThe previous page ends with the following text. Use it only "
                f"to continue the transcription coherently: {continuation_hint}"
            )
        text = model.infer(
            tokenizer,
            prompt=prompt,
            image_file=str(path),
            output_path=output_dir,
            base_size=1024,
            image_size=640,
            crop_mode=True,
            save_results=False,
            eval_mode=True,
        )
    width, height = _image_size(path)
    raw_text = "" if text is None else str(text)
    normalized = _normalize_deepseek_markdown(raw_text)
    polygon = [
        {"x": 0, "y": 0},
        {"x": width, "y": 0},
        {"x": width, "y": height},
        {"x": 0, "y": height},
    ]
    regions = []
    if normalized.strip():
        regions.append(
            {
                "region_id": "region-0",
                "order": 0,
                "polygon": polygon,
                "text": normalized,
                "confidence": None,
            }
        )
    warnings = ["llm.workbench.ocr.deepseek_gpu_experimental"]
    if normalized != raw_text.strip():
        warnings.append("llm.workbench.ocr.deepseek_grounding_normalized")
    if not regions:
        warnings.append("llm.workbench.ocr.no_text_detected")
    return width, height, regions, warnings


def _execute(request: dict[str, Any], resource_limit_enforced: bool) -> dict[str, Any]:
    invocation = request.get("invocation")
    if not isinstance(invocation, dict):
        return _failure("llm.workbench.ocr.worker_request_invalid", "invocation is required")
    path = Path(str(invocation.get("input_path", ""))).resolve()
    if not path.is_file():
        return _failure("llm.workbench.ocr.input_invalid", "input is not a file")
    max_input_bytes = int(invocation.get("max_input_bytes", 0))
    with path.open("rb") as handle:
        data = handle.read(max_input_bytes + 1)
    if not data or len(data) > max_input_bytes:
        return _failure("llm.workbench.ocr.input_size_invalid", "input byte length is invalid")
    source_sha256 = _sha256(data)
    if source_sha256 != invocation.get("source_sha256"):
        return _failure("llm.workbench.ocr.source_changed", "source digest fence changed")

    engine = request.get("engine")
    capability = _capability(engine, max(1, int(time.time() * 1_000)), resource_limit_enforced)
    expected_snapshot = {
        "engine_version": invocation.get("expected_engine_version"),
        "model_revision": invocation.get("expected_model_revision"),
        "model_digest_sha256": invocation.get("model_digest_sha256"),
        "dependency_digest_sha256": invocation.get("dependency_digest_sha256"),
    }
    if capability.get("availability") == "unavailable" or any(
        capability.get(field) != expected
        for field, expected in expected_snapshot.items()
    ):
        return _failure(
            "llm.workbench.ocr.model_snapshot_changed",
            "OCR model or dependency snapshot changed before execution",
        )
    started = time.monotonic()
    try:
        # OCR libraries reopen paths internally. Execute against a worker-owned
        # copy of the exact bytes that passed the source digest fence.
        suffix = path.suffix if path.suffix.isascii() and len(path.suffix) <= 10 else ".bin"
        with tempfile.TemporaryDirectory(prefix="yichen-workbench-ocr-input-") as input_dir:
            stable_path = Path(input_dir) / f"input{suffix}"
            stable_path.write_bytes(data)
            if engine == PP_ENGINE:
                width, height, regions, warnings = _run_pp(stable_path)
                engine_id = PP_ENGINE_ID
            elif engine == DEEPSEEK_ENGINE:
                hint = invocation.get("continuation_hint")
                width, height, regions, warnings = _run_deepseek(
                    stable_path,
                    hint if isinstance(hint, str) else None,
                )
                engine_id = DEEPSEEK_ENGINE_ID
            else:
                return _failure("llm.workbench.ocr.model_unsupported", "unknown OCR model")
    except MemoryError:
        return _failure(
            "llm.workbench.ocr.resource_limit_exceeded", "OCR worker exceeded memory limit"
        )
    except Exception as error:
        if _is_cuda_out_of_memory(error):
            return _failure(
                "llm.workbench.ocr.gpu_memory_exhausted",
                "DeepSeek-OCR exhausted NVIDIA GPU memory",
            )
        return _failure("llm.workbench.ocr.worker_failed", str(error))

    completed_capability = _capability(
        engine,
        max(1, int(time.time() * 1_000)),
        resource_limit_enforced,
    )
    if any(
        completed_capability.get(field) != expected
        for field, expected in expected_snapshot.items()
    ):
        return _failure(
            "llm.workbench.ocr.model_snapshot_changed",
            "OCR model or dependency snapshot changed during execution",
        )

    text = "\n".join(region["text"] for region in regions if region["text"])
    wall_time_ms = max(1, int((time.monotonic() - started) * 1000))
    result = {
        "experiment_id": str(invocation["experiment_id"]),
        "source_sha256": source_sha256,
        "engine_id": engine_id,
        "engine_version": expected_snapshot["engine_version"],
        "model_revision": expected_snapshot["model_revision"],
        "model_digest_sha256": expected_snapshot["model_digest_sha256"],
        "dependency_digest_sha256": expected_snapshot[
            "dependency_digest_sha256"
        ],
        "pages": [
            {
                "page_index": 0,
                "width": width,
                "height": height,
                "source_sha256": source_sha256,
                "text": text,
                "regions": regions,
                "warnings": warnings,
            }
        ],
        "wall_time_ms": wall_time_ms,
        "peak_rss_bytes": _peak_rss_bytes(),
    }
    return {
        "ok": True,
        "resource_limit_enforced": resource_limit_enforced,
        "result": result,
    }


def main() -> int:
    _suppress_windows_native_error_dialogs()
    try:
        request = json.load(sys.stdin)
    except Exception as error:
        _response(_failure("llm.workbench.ocr.worker_request_invalid", str(error)))
        return 0
    if request.get("protocol") != PROTOCOL:
        _response(_failure("llm.workbench.ocr.worker_request_invalid", "protocol mismatch"))
        return 0
    limits = request.get("limits") or {}
    max_rss_bytes = int(limits.get("max_rss_bytes", 0))
    if max_rss_bytes < 256 * 1024 * 1024:
        _response(_failure("llm.workbench.ocr.worker_request_invalid", "memory limit invalid"))
        return 0
    resource_limit_enforced = _apply_memory_limit(max_rss_bytes)
    operation = request.get("operation")
    engine = request.get("engine")
    if engine not in {PP_ENGINE, DEEPSEEK_ENGINE}:
        _response(_failure("llm.workbench.ocr.model_unsupported", "unknown OCR model"))
        return 0
    if operation == "probe":
        checked_at = int(request.get("checked_at_unix_ms") or 1)
        _response(
            {
                "ok": True,
                "resource_limit_enforced": resource_limit_enforced,
                "capability": _capability(engine, checked_at, resource_limit_enforced),
            }
        )
        return 0
    if operation == "execute":
        _response(_execute(request, resource_limit_enforced))
        return 0
    _response(_failure("llm.workbench.ocr.worker_request_invalid", "operation invalid"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
