"""Beichen channel registry and isolated runtime for local OCR models."""

from __future__ import annotations

from dataclasses import dataclass, field
from enum import StrEnum
import hashlib
import json
import os
from pathlib import Path
import queue
import shutil
import subprocess
import sys
import threading
import time
from typing import Any, Callable, Literal

from pydantic import BaseModel, ConfigDict, Field, ValidationError, model_validator

from .credentials import (
    OcrCancellationSignal,
    OcrContentCredentialStore,
    OcrCredentialError,
    OcrCredentialSpec,
    OcrCredentialView,
)


OCR_PROTOCOL = "yichen.llm-workbench.ocr.v1"
OCR_WORKER_PROTOCOL = "yichen.llm-workbench-ocr-worker.v1"
OCR_CATALOG_OPERATION = "llm.ocr.catalog"
OCR_TASK_START_OPERATION = "llm.ocr.task.start"
OCR_TASK_STATUS_OPERATION = "llm.ocr.task.status"
OCR_TASK_LIST_OPERATION = "llm.ocr.task.list"
OCR_TASK_CANCEL_OPERATION = "llm.ocr.task.cancel"
OCR_TASK_RESULT_OPERATION = "llm.ocr.task.result"
OCR_POLICY_UPDATE_OPERATION = "llm.ocr.policy.update"
OCR_SETTINGS_GET_OPERATION = "llm.ocr.settings.get"
OCR_SETTINGS_UPDATE_OPERATION = "llm.ocr.settings.update"
OCR_LOCAL_CHANNEL_ID = "workbench.local_ocr"
PP_OCR_MODEL_ID = "pp-ocrv5-mobile-cpu"
DEEPSEEK_OCR_MODEL_ID = "deepseek-ocr-nvidia-gpu"
DEEPSEEK_OCR_DEPENDENCY_MODULES = (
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

DEFAULT_TIMEOUT_MS = 120_000
MAX_TIMEOUT_MS = 30 * 60 * 1_000
DEFAULT_MAX_INPUT_BYTES = 64 * 1024 * 1024
DEFAULT_MAX_OUTPUT_BYTES = 3 * 1024 * 1024
DEFAULT_MAX_RSS_BYTES = 4 * 1024 * 1024 * 1024
DEEPSEEK_DEFAULT_MAX_RSS_BYTES = 16 * 1024 * 1024 * 1024
MIN_MAX_RSS_BYTES = 256 * 1024 * 1024
MAX_MAX_RSS_BYTES = 32 * 1024 * 1024 * 1024
DEEPSEEK_PROBE_TIMEOUT_MS = 60_000

_IDENTIFIER_PATTERN = r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$"
_SHA256_PATTERN = r"^[0-9a-f]{64}$"


def builtin_ocr_channel_id(model_id: str) -> str:
    return "managed-ocr-" + model_id


class OcrModelConfig(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    config_schema_version: Literal[1] = 1
    offline_only: Literal[True] = True
    downloads_allowed: Literal[False] = False
    default_timeout_ms: int = Field(gt=0, le=MAX_TIMEOUT_MS)
    max_timeout_ms: int = Field(gt=0, le=MAX_TIMEOUT_MS)
    max_input_bytes: int = Field(gt=0, le=DEFAULT_MAX_INPUT_BYTES)
    max_output_bytes: int = Field(gt=0, le=DEFAULT_MAX_OUTPUT_BYTES)
    default_max_rss_bytes: int = Field(ge=MIN_MAX_RSS_BYTES, le=MAX_MAX_RSS_BYTES)

    @model_validator(mode="after")
    def validate_config(self) -> "OcrModelConfig":
        if self.default_timeout_ms > self.max_timeout_ms:
            raise ValueError("default timeout exceeds maximum")
        return self


class OcrExecutionPolicy(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    policy_revision: int = Field(gt=0)
    timeout_ms: int = Field(gt=0, le=MAX_TIMEOUT_MS)
    max_input_bytes: int = Field(gt=0, le=DEFAULT_MAX_INPUT_BYTES)
    max_output_bytes: int = Field(gt=0, le=DEFAULT_MAX_OUTPUT_BYTES)
    max_rss_bytes: int = Field(ge=MIN_MAX_RSS_BYTES, le=MAX_MAX_RSS_BYTES)


class OcrModelDescriptor(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    model_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    display_name: str = Field(min_length=1, max_length=256)
    channel_id: Literal[OCR_LOCAL_CHANNEL_ID] = OCR_LOCAL_CHANNEL_ID
    model_kind: Literal["lightweight_cpu", "vision_model"]
    availability: Literal["available", "degraded", "unavailable"]
    device: Literal["cpu", "cuda"] = "cpu"
    engine_version: str | None = Field(default=None, max_length=128)
    model_revision: str | None = Field(default=None, max_length=256)
    model_digest_sha256: str | None = Field(default=None, pattern=_SHA256_PATTERN)
    dependency_digest_sha256: str | None = Field(default=None, pattern=_SHA256_PATTERN)
    license_spdx: str = Field(min_length=1, max_length=64)
    supports_images: Literal[True] = True
    supports_pdf: bool = False
    reason_code: str | None = Field(default=None, max_length=128)
    detail: str = Field(min_length=1, max_length=4_096)
    config: OcrModelConfig
    policy: OcrExecutionPolicy
    checked_at_unix_ms: int = Field(gt=0)

    @model_validator(mode="after")
    def validate_availability(self) -> "OcrModelDescriptor":
        if (self.availability == "available") == (self.reason_code is not None):
            raise ValueError("degraded and unavailable OCR models require a reason code")
        if self.reason_code is not None and not _stable_code(self.reason_code):
            raise ValueError("OCR reason code is invalid")
        if self.availability != "unavailable" and (
            self.engine_version is None
            or self.model_digest_sha256 is None
            or self.dependency_digest_sha256 is None
        ):
            raise ValueError("runnable OCR models require a frozen capability snapshot")
        if (
            self.policy.timeout_ms > self.config.max_timeout_ms
            or self.policy.max_input_bytes > self.config.max_input_bytes
            or self.policy.max_output_bytes > self.config.max_output_bytes
        ):
            raise ValueError("OCR execution policy exceeds the registered envelope")
        return self


class OcrCatalogRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    checked_at_unix_ms: int | None = Field(default=None, gt=0)


class OcrCatalogSnapshot(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    protocol: Literal[OCR_PROTOCOL] = OCR_PROTOCOL
    models: list[OcrModelDescriptor] = Field(min_length=2, max_length=2)
    checked_at_unix_ms: int = Field(gt=0)

    @model_validator(mode="after")
    def validate_registry(self) -> "OcrCatalogSnapshot":
        ids = {model.model_id for model in self.models}
        if ids != {PP_OCR_MODEL_ID, DEEPSEEK_OCR_MODEL_ID}:
            raise ValueError("OCR catalog must contain both standard models")
        if any(model.checked_at_unix_ms != self.checked_at_unix_ms for model in self.models):
            raise ValueError("OCR catalog observation time is inconsistent")
        return self


class OcrExecuteRequest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    request_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    model_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    input_path: str = Field(min_length=1, max_length=32_768)
    source_sha256: str = Field(pattern=_SHA256_PATTERN)
    expected_engine_version: str = Field(min_length=1, max_length=128)
    expected_model_revision: str | None = Field(default=None, max_length=256)
    model_digest_sha256: str = Field(pattern=_SHA256_PATTERN)
    dependency_digest_sha256: str = Field(pattern=_SHA256_PATTERN)
    policy_revision: int = Field(gt=0)
    timeout_ms: int = Field(gt=0, le=MAX_TIMEOUT_MS)
    max_input_bytes: int = Field(gt=0, le=DEFAULT_MAX_INPUT_BYTES)
    max_output_bytes: int = Field(gt=0, le=DEFAULT_MAX_OUTPUT_BYTES)
    max_rss_bytes: int = Field(ge=MIN_MAX_RSS_BYTES, le=MAX_MAX_RSS_BYTES)
    continuation_hint: str | None = Field(default=None, max_length=40)


class OcrPoint(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    x: int = Field(ge=0, le=2**32 - 1)
    y: int = Field(ge=0, le=2**32 - 1)


class OcrRegion(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    region_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    order: int = Field(ge=0, le=2**32 - 1)
    polygon: list[OcrPoint] = Field(min_length=3, max_length=64)
    text: str = Field(max_length=2 * 1024 * 1024)
    confidence: float | None = Field(default=None, ge=0.0, le=1.0)


class OcrPage(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    page_index: int = Field(ge=0, le=2**32 - 1)
    width: int = Field(gt=0, le=2**32 - 1)
    height: int = Field(gt=0, le=2**32 - 1)
    source_sha256: str = Field(pattern=_SHA256_PATTERN)
    text: str = Field(max_length=2 * 1024 * 1024)
    regions: list[OcrRegion] = Field(max_length=100_000)
    warnings: list[str] = Field(max_length=128)

    @model_validator(mode="after")
    def validate_page(self) -> "OcrPage":
        if any(region.order != index for index, region in enumerate(self.regions)):
            raise ValueError("OCR region order is not canonical")
        if any(not _stable_code(warning) for warning in self.warnings):
            raise ValueError("OCR warning code is invalid")
        return self


class OcrExecutionResult(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    request_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    source_sha256: str = Field(pattern=_SHA256_PATTERN)
    model_id: str = Field(pattern=_IDENTIFIER_PATTERN)
    execution_kind: Literal["local_ocr", "chat_forward"] = "local_ocr"
    engine_version: str = Field(min_length=1, max_length=128)
    model_revision: str | None = Field(default=None, max_length=256)
    model_digest_sha256: str | None = Field(default=None, pattern=_SHA256_PATTERN)
    dependency_digest_sha256: str | None = Field(default=None, pattern=_SHA256_PATTERN)
    pages: list[OcrPage] = Field(min_length=1, max_length=4_096)
    wall_time_ms: int = Field(gt=0)
    peak_rss_bytes: int | None = Field(default=None, ge=0, le=MAX_MAX_RSS_BYTES)
    resource_limit_enforced: Literal[True] | None = None

    @model_validator(mode="after")
    def validate_result(self) -> "OcrExecutionResult":
        if self.execution_kind == "local_ocr" and (
            self.model_digest_sha256 is None
            or self.dependency_digest_sha256 is None
            or self.resource_limit_enforced is not True
        ):
            raise ValueError("local OCR results require frozen execution evidence")
        if self.execution_kind == "chat_forward" and (
            self.model_digest_sha256 is not None
            or self.dependency_digest_sha256 is not None
        ):
            raise ValueError("chat-forward OCR results cannot claim local model digests")
        if any(page.page_index != index for index, page in enumerate(self.pages)):
            raise ValueError("OCR page order is not canonical")
        if any(page.source_sha256 != self.source_sha256 for page in self.pages):
            raise ValueError("OCR page source fence does not match")
        encoded = json.dumps(
            self.model_dump(mode="json"),
            # Sidecar frames use ensure_ascii=True; validate the actual wire
            # expansion rather than only the UTF-8 result-store encoding.
            ensure_ascii=True,
            separators=(",", ":"),
        ).encode("utf-8")
        if len(encoded) > DEFAULT_MAX_OUTPUT_BYTES:
            raise ValueError("OCR result exceeds the sidecar response envelope")
        return self


class OcrWorkerDispatchState(StrEnum):
    NOT_STARTED = "not_started"
    STARTED = "started"
    UNKNOWN = "unknown"


class WorkbenchOcrError(RuntimeError):
    def __init__(
        self,
        code: str,
        *,
        worker_dispatch_state: OcrWorkerDispatchState = (
            OcrWorkerDispatchState.NOT_STARTED
        ),
    ) -> None:
        if not _stable_code(code):
            code = "llm.workbench.ocr.operation_failed"
        super().__init__(code)
        self.code = code
        self.worker_dispatch_state = worker_dispatch_state


class OcrWorkerMaterializationLease:
    """One opaque Task-source release capability owned by an OCR worker."""

    __slots__ = ("_lock", "_owner", "_release")

    def __init__(self, release: Callable[[], None]) -> None:
        self._lock = threading.RLock()
        self._owner: Literal["adapter", "registry", "released"] = "adapter"
        self._release = release

    @property
    def registry_owned(self) -> bool:
        with self._lock:
            return self._owner == "registry"

    @property
    def released(self) -> bool:
        with self._lock:
            return self._owner == "released"

    def transfer_to_registry(self) -> None:
        with self._lock:
            if self._owner != "adapter":
                raise WorkbenchOcrError(
                    "llm.workbench.ocr.materialization_lease_conflict"
                )
            self._owner = "registry"

    def release_from_adapter(self) -> None:
        self._release_from("adapter")

    def release_from_registry(self) -> None:
        self._release_from("registry")

    def _release_from(self, expected_owner: Literal["adapter", "registry"]) -> None:
        with self._lock:
            if self._owner == "released":
                return
            if self._owner != expected_owner:
                return
            try:
                self._release()
            except Exception as error:
                raise WorkbenchOcrError(
                    "llm.workbench.ocr.materialization_cleanup_failed",
                    worker_dispatch_state=OcrWorkerDispatchState.UNKNOWN,
                ) from error
            self._owner = "released"


@dataclass(slots=True)
class _TrackedOcrWorker:
    """Volatile ownership of one possibly-unsettled OCR child process."""

    request: OcrExecuteRequest
    attempt_fence_sha256: str
    credential: Any
    materialization_lease: OcrWorkerMaterializationLease | None
    started_monotonic_ns: int
    process: Any | None = None
    stream_threads: list[threading.Thread] = field(default_factory=list)


@dataclass(frozen=True, slots=True)
class _Registration:
    model_id: str
    worker_engine: str
    display_name: str
    model_kind: Literal["lightweight_cpu", "vision_model"]
    device: Literal["cpu", "cuda"]
    license_spdx: str
    model_paths: tuple[str, ...]
    revision_environment: str
    dependency_modules: tuple[str, ...]
    default_max_rss_bytes: int = DEFAULT_MAX_RSS_BYTES

    def config(self) -> OcrModelConfig:
        return OcrModelConfig(
            default_timeout_ms=DEFAULT_TIMEOUT_MS,
            max_timeout_ms=MAX_TIMEOUT_MS,
            max_input_bytes=DEFAULT_MAX_INPUT_BYTES,
            max_output_bytes=DEFAULT_MAX_OUTPUT_BYTES,
            default_max_rss_bytes=self.default_max_rss_bytes,
        )

    def default_policy(self) -> OcrExecutionPolicy:
        config = self.config()
        return OcrExecutionPolicy(
            policy_revision=1,
            timeout_ms=config.default_timeout_ms,
            max_input_bytes=config.max_input_bytes,
            max_output_bytes=config.max_output_bytes,
            max_rss_bytes=config.default_max_rss_bytes,
        )

    def probe_timeout_ms(self) -> int:
        # PP-OCR imports Paddle and inspects its packaged runtime during a cold
        # probe, so it needs the same bounded budget as normal execution. The
        # experimental DeepSeek entry remains a short capability-only probe;
        # probing never loads or executes the model itself.
        if self.model_id == PP_OCR_MODEL_ID:
            return self.config().default_timeout_ms
        return min(DEEPSEEK_PROBE_TIMEOUT_MS, self.config().default_timeout_ms)


_REGISTRATIONS = (
    _Registration(
        model_id=PP_OCR_MODEL_ID,
        worker_engine="pp_ocr_v5_mobile_cpu",
        display_name="PP-OCRv5 mobile CPU",
        model_kind="lightweight_cpu",
        device="cpu",
        license_spdx="Apache-2.0",
        model_paths=("YICHEN_PP_OCRV5_DET_MODEL_DIR", "YICHEN_PP_OCRV5_REC_MODEL_DIR"),
        revision_environment="YICHEN_PP_OCRV5_MODEL_REVISION",
        dependency_modules=("paddle", "paddleocr", "PIL"),
    ),
    _Registration(
        model_id=DEEPSEEK_OCR_MODEL_ID,
        worker_engine="deep_seek_ocr_gpu",
        display_name="DeepSeek-OCR NVIDIA GPU",
        model_kind="vision_model",
        device="cuda",
        license_spdx="MIT",
        model_paths=("YICHEN_DEEPSEEK_OCR_MODEL_DIR",),
        revision_environment="YICHEN_DEEPSEEK_OCR_MODEL_REVISION",
        dependency_modules=DEEPSEEK_OCR_DEPENDENCY_MODULES,
        default_max_rss_bytes=DEEPSEEK_DEFAULT_MAX_RSS_BYTES,
    ),
)


def unavailable_ocr_catalog(code: str) -> dict:
    checked_at = max(1, time.time_ns() // 1_000_000)
    return OcrCatalogSnapshot(
        models=[
            OcrModelDescriptor(
                model_id=model.model_id, display_name=model.display_name, model_kind=model.model_kind,
                availability="unavailable", device=model.device, license_spdx=model.license_spdx,
                reason_code=code, detail="The managed OCR model is unavailable.",
                config=model.config(), policy=model.default_policy(), checked_at_unix_ms=checked_at,
            )
            for model in _REGISTRATIONS
        ],
        checked_at_unix_ms=checked_at,
    ).model_dump(mode="json")


def registered_ocr_channel_rows(models=()) -> tuple[dict, ...]:
    """Expose actual registrations separately from model and runtime readiness."""
    by_id = {model["model_id"]: model for model in models}
    rows = []
    for registration in _REGISTRATIONS:
        model = by_id.get(registration.model_id, {})
        deferred = registration.model_id == DEEPSEEK_OCR_MODEL_ID and model.get("availability") != "available"
        ready = not deferred and model.get("availability") == "available"
        rows.append({
            "channel": {
                "channel_id": "managed-ocr-" + registration.model_id,
                "provider_id": "beichen-ocr",
                "adapter": registration.worker_engine,
                "channel_role": "ocr",
                "system_managed": True,
                "enabled": ready,
                "native_web_search_enabled": False,
                "base_url": "",
                "auth_kind": "none",
                "max_concurrent": 1,
                "headers": {},
                "models": [{
                    "model_id": registration.model_id, "provider_model": registration.display_name,
                    "operations": ["ocr"], "capabilities": [], "default_parameters": {},
                }],
                "options": {
                    "device": registration.device,
                    "required_runtime": not deferred,
                    "model_presence": "verified" if model.get("model_digest_sha256") else "not_checked",
                    "deployment_state": "deferred" if deferred else "ready" if ready else "not_ready",
                },
            },
            "credential": None,
            "routable": ready,
            "unavailable_reason": ("deployment-deferred" if deferred else None if ready
                                   else model.get("reason_code") or "llm.workbench.ocr.probe_required"),
        })
    return tuple(rows)


class WorkbenchOcrRegistry:
    """One registry truth for the settings UI and protected OCR execution."""

    def __init__(
        self,
        resource_root: str | Path,
        *,
        ocr_runtime_root: str | Path | None = None,
        model_asset_root: str | Path | None = None,
        worker_program: str | Path | None = None,
        worker_script: str | Path | None = None,
        credential_root: str | Path | None = None,
        credential_store: OcrContentCredentialStore | None = None,
        use_host_worker: bool = False,
    ) -> None:
        self.resource_root = Path(resource_root).resolve()
        self.ocr_runtime_root = (
            Path(ocr_runtime_root).resolve(strict=True)
            if ocr_runtime_root is not None
            else None
        )
        self.model_asset_root = (
            Path(model_asset_root).resolve()
            if model_asset_root is not None
            else None
        )
        if use_host_worker and (worker_program is not None or worker_script is not None):
            raise ValueError("the packaged host owns the OCR worker program")
        configured_program = ("" if use_host_worker else
                              os.environ.get("YICHEN_LLM_WORKBENCH_OCR_PYTHON", "").strip())
        worker_program_value = str(
            worker_program or configured_program or sys.executable
        )
        located_program = shutil.which(worker_program_value)
        self.worker_program = str(
            Path(located_program or worker_program_value)
            .expanduser()
            .resolve()
        )
        configured_script = ("" if use_host_worker else
                             os.environ.get("YICHEN_LLM_WORKBENCH_OCR_WORKER", "").strip())
        use_embedded_worker = bool(getattr(sys, "frozen", False)) and not any(
            (worker_program, worker_script, configured_program, configured_script)
        )
        if use_embedded_worker:
            self.worker_script: Path | None = None
            self.worker_command = (self.worker_program, "--ocr-worker")
            if self.ocr_runtime_root is not None:
                self.worker_command += (
                    "--ocr-runtime-root",
                    str(self.ocr_runtime_root),
                )
            runtime_paths: tuple[str | Path, ...] = (self.worker_program,)
        else:
            self.worker_script = Path(
                worker_script
                or configured_script
                or self.resource_root
                / "core"
                / "llm_core"
                / "ocr"
                / "worker.py"
            ).resolve()
            self.worker_command = (self.worker_program, str(self.worker_script))
            runtime_paths = (self.worker_program, self.worker_script)
        if credential_store is not None and credential_root is not None:
            raise ValueError("credential_root and credential_store are mutually exclusive")
        self._credentials = credential_store or OcrContentCredentialStore(
            credential_root or self.resource_root / ".ocr_credentials",
            tuple(
                OcrCredentialSpec(
                    model_id=registration.model_id,
                    model_path_environments=registration.model_paths,
                    revision_environment=registration.revision_environment,
                    dependency_modules=registration.dependency_modules,
                    configured_model_roots=self._packaged_model_roots(
                        registration.model_id
                    ),
                )
                for registration in _REGISTRATIONS
            ),
            runtime_paths=runtime_paths,
            dependency_sys_paths=(
                (self.ocr_runtime_root / "python-runtime",)
                if self.ocr_runtime_root is not None
                else ()
            ),
        )
        self._worker_lock = threading.RLock()
        self._probe_snapshot_lock = threading.RLock()
        self._probe_snapshots: dict[str, tuple[OcrCredentialView, OcrModelDescriptor]] = {}
        self._tracked_workers: dict[tuple[str, str], _TrackedOcrWorker] = {}
        # Production owners seal this one registry instance before serving work.
        # The sealed instance never reopens admission after shutdown begins.
        self._production_sealed = False
        self._worker_admission_open = True
        self._worker_stopping = False

    def _packaged_model_roots(self, model_id: str) -> tuple[Path, ...] | None:
        if self.model_asset_root is None:
            return None
        if model_id == PP_OCR_MODEL_ID:
            return (
                self.model_asset_root / "models" / "ocr" / "pp-ocrv5" / "det",
                self.model_asset_root / "models" / "ocr" / "pp-ocrv5" / "rec",
            )
        if model_id == DEEPSEEK_OCR_MODEL_ID:
            return (
                self.model_asset_root / "models" / "ocr" / "deepseek-ocr",
            )
        return None

    def start(self) -> None:
        with self._worker_lock:
            if self._production_sealed and (
                not self._worker_admission_open or self._worker_stopping
            ):
                raise WorkbenchOcrError("llm.workbench.ocr.worker_admission_closed")
        self._credentials.start()

    def seal_for_production(self) -> None:
        """Make this registry a one-way production owner dependency."""

        with self._worker_lock:
            if self._production_sealed or self._tracked_workers:
                raise WorkbenchOcrError("llm.workbench.ocr.production_registry_invalid")
            self._production_sealed = True

    def stop(self) -> None:
        with self._worker_lock:
            if self._production_sealed:
                # Once a production owner begins stopping, only exact recovery of
                # already-admitted workers may proceed. New work can never enter.
                self._worker_admission_open = False
                self._worker_stopping = True
            unresolved = False
            for worker in tuple(self._tracked_workers.values()):
                if not self._reap_tracked_worker_locked(worker):
                    unresolved = True
                    continue
                try:
                    self._release_tracked_worker_locked(worker)
                except WorkbenchOcrError:
                    unresolved = True
            if unresolved or self._tracked_workers:
                raise WorkbenchOcrError(
                    "llm.workbench.ocr.worker_outcome_unknown",
                    worker_dispatch_state=OcrWorkerDispatchState.UNKNOWN,
                )
        self._credentials.stop()

    @property
    def active_worker_count(self) -> int:
        """Count volatile worker/Task-source leases still owned by this registry."""

        with self._worker_lock:
            return len(self._tracked_workers)

    def reconcile_execution(
        self,
        *,
        request_id: str,
        attempt_fence_sha256: str,
    ) -> None:
        """Reap one exact existing worker without dispatching or recovering output."""

        identity = self._worker_identity(request_id, attempt_fence_sha256)
        with self._worker_lock:
            worker = self._tracked_workers.get(identity)
            if worker is None or not self._reap_tracked_worker_locked(worker):
                return
            try:
                self._release_tracked_worker_locked(worker)
            except WorkbenchOcrError:
                return

    def execution_active(self, request_id: str, fence: str) -> bool:
        with self._worker_lock:
            return self._worker_identity(request_id, fence) in self._tracked_workers

    def _begin_tracked_worker(
        self,
        *,
        request: OcrExecuteRequest,
        credential: Any,
        attempt_fence_sha256: str | None,
        materialization_lease: OcrWorkerMaterializationLease | None,
    ) -> _TrackedOcrWorker:
        fence = attempt_fence_sha256 or _ocr_request_fence_sha256(request)
        identity = self._worker_identity(request.request_id, fence)
        with self._worker_lock:
            if self._production_sealed and (
                not self._worker_admission_open or self._worker_stopping
            ):
                raise WorkbenchOcrError("llm.workbench.ocr.worker_admission_closed")
            for existing_identity, existing in self._tracked_workers.items():
                if existing.request.request_id != request.request_id:
                    continue
                if existing_identity != identity:
                    raise WorkbenchOcrError(
                        "llm.workbench.ocr.worker_identity_conflict"
                    )
                raise WorkbenchOcrError(
                    "llm.workbench.ocr.worker_outcome_unknown",
                    worker_dispatch_state=OcrWorkerDispatchState.UNKNOWN,
                )
            if materialization_lease is not None:
                materialization_lease.transfer_to_registry()
            worker = _TrackedOcrWorker(
                request=request,
                attempt_fence_sha256=fence,
                credential=credential,
                materialization_lease=materialization_lease,
                started_monotonic_ns=time.monotonic_ns(),
            )
            self._tracked_workers[identity] = worker
            return worker

    def _attach_tracked_process(
        self,
        worker: _TrackedOcrWorker,
        process: Any,
    ) -> None:
        with self._worker_lock:
            identity = (worker.request.request_id, worker.attempt_fence_sha256)
            if self._tracked_workers.get(identity) is not worker or worker.process is not None:
                raise WorkbenchOcrError(
                    "llm.workbench.ocr.worker_outcome_unknown",
                    worker_dispatch_state=OcrWorkerDispatchState.UNKNOWN,
                )
            worker.process = process

    def _record_tracked_streams(
        self,
        worker: _TrackedOcrWorker,
        *,
        stream_threads: list[threading.Thread],
    ) -> None:
        with self._worker_lock:
            worker.stream_threads = stream_threads

    def _release_tracked_worker(
        self,
        worker: _TrackedOcrWorker,
        *,
        allow_not_started: bool = False,
    ) -> None:
        with self._worker_lock:
            self._release_tracked_worker_locked(
                worker,
                allow_not_started=allow_not_started,
            )

    def _release_tracked_worker_locked(
        self,
        worker: _TrackedOcrWorker,
        *,
        allow_not_started: bool = False,
    ) -> None:
        identity = (worker.request.request_id, worker.attempt_fence_sha256)
        if self._tracked_workers.get(identity) is not worker:
            raise WorkbenchOcrError(
                "llm.workbench.ocr.worker_outcome_unknown",
                worker_dispatch_state=OcrWorkerDispatchState.UNKNOWN,
            )
        if worker.process is None and not allow_not_started:
            raise WorkbenchOcrError(
                "llm.workbench.ocr.worker_outcome_unknown",
                worker_dispatch_state=OcrWorkerDispatchState.UNKNOWN,
            )
        if worker.process is not None and worker.process.poll() is None:
            raise WorkbenchOcrError(
                "llm.workbench.ocr.worker_outcome_unknown",
                worker_dispatch_state=OcrWorkerDispatchState.UNKNOWN,
            )
        if worker.materialization_lease is not None:
            worker.materialization_lease.release_from_registry()
        del self._tracked_workers[identity]

    def _reap_tracked_worker_locked(self, worker: _TrackedOcrWorker) -> bool:
        if worker.process is None:
            return False
        return _terminate_and_reap_ocr_worker(
            worker.process,
            stream_threads=tuple(worker.stream_threads),
        )

    @staticmethod
    def _worker_identity(request_id: str, attempt_fence_sha256: str) -> tuple[str, str]:
        if (
            not isinstance(request_id, str)
            or not request_id
            or not isinstance(attempt_fence_sha256, str)
            or len(attempt_fence_sha256) != 64
            or any(character not in "0123456789abcdef" for character in attempt_fence_sha256)
        ):
            raise WorkbenchOcrError("llm.workbench.ocr.worker_identity_invalid")
        return request_id, attempt_fence_sha256

    def prepare_model_now(self, model_id: str):
        """Management-only preparation used before a registry snapshot is sealed."""

        return self._credentials.prepare_now(model_id)

    def freeze_model_for_management(
        self,
        model_id: str,
        *,
        policy: OcrExecutionPolicy,
        checked_at_unix_ms: int,
        cancelled: OcrCancellationSignal | None = None,
    ) -> OcrModelDescriptor:
        """Synchronously freeze one model without starting a preparer thread."""

        self._credentials.prepare_frozen_now(model_id)
        return self._probe(
            _registration(model_id),
            checked_at_unix_ms,
            policy,
            cancelled=cancelled,
            frozen_only=True,
        )

    def update_snapshot_pins(
        self, pins: set[tuple[str, str]]
    ) -> None:
        self._credentials.update_snapshot_pins(pins)

    def catalog(
        self,
        payload: dict[str, Any] | None = None,
        *,
        policies: dict[str, OcrExecutionPolicy] | None = None,
        frozen_only: bool = False,
    ) -> dict[str, Any]:
        request = OcrCatalogRequest.model_validate(payload or {})
        checked_at = request.checked_at_unix_ms or max(1, int(time.time() * 1_000))
        snapshot = OcrCatalogSnapshot(
            models=[
                self._catalog_model(
                    registration,
                    checked_at,
                    (policies or {}).get(registration.model_id)
                    or registration.default_policy(),
                    frozen_only=frozen_only,
                )
                for registration in _REGISTRATIONS
            ],
            checked_at_unix_ms=checked_at,
        )
        return snapshot.model_dump(mode="json")

    def channel_rows(self) -> tuple[dict, ...]:
        """Project real frozen registrations without triggering worker probes."""
        return registered_ocr_channel_rows(self.catalog(frozen_only=True)["models"])

    def _catalog_model(
        self,
        registration: _Registration,
        checked_at_unix_ms: int,
        policy: OcrExecutionPolicy,
        *,
        frozen_only: bool,
    ) -> OcrModelDescriptor:
        if not frozen_only:
            return self._probe(registration, checked_at_unix_ms, policy)
        view = self._credentials.view_frozen(registration.model_id)
        with self._probe_snapshot_lock:
            cached = self._probe_snapshots.get(registration.model_id)
        if cached is not None and cached[0] == view:
            probed_at = time.strftime(
                "%Y-%m-%d %H:%M:%S UTC",
                time.gmtime(cached[1].checked_at_unix_ms / 1_000),
            )
            # The catalog timestamp observes this projection, not a new probe.
            detail = f"最近能力检测：{probed_at}。{cached[1].detail}"
            return OcrModelDescriptor.model_validate({
                **cached[1].model_dump(), "policy": policy,
                "checked_at_unix_ms": checked_at_unix_ms,
                "detail": detail[:4096],
            })
        reason = (
            view.reason_code or "llm.workbench.ocr.model_preparing"
            if view.state != "ready" or view.credential is None
            else "llm.workbench.ocr.probe_required"
        )
        return OcrModelDescriptor(
            model_id=registration.model_id,
            display_name=registration.display_name,
            model_kind=registration.model_kind,
            availability="unavailable",
            device=registration.device,
            license_spdx=registration.license_spdx,
            reason_code=reason,
            detail="当前模型快照尚未完成能力检测；目录读取不会启动模型。",
            config=registration.config(),
            policy=policy,
            checked_at_unix_ms=checked_at_unix_ms,
        )

    def probe(
        self,
        model_id: str,
        *,
        policy: OcrExecutionPolicy,
        checked_at_unix_ms: int | None = None,
        frozen_only: bool = False,
    ) -> OcrModelDescriptor:
        return self._probe(
            _registration(model_id),
            checked_at_unix_ms or max(1, int(time.time() * 1_000)),
            policy,
            frozen_only=frozen_only,
        )

    def execute(
        self,
        payload: dict[str, Any],
        *,
        cancelled: OcrCancellationSignal | None = None,
        frozen_only: bool = False,
        attempt_fence_sha256: str | None = None,
        materialization_lease: OcrWorkerMaterializationLease | None = None,
    ) -> dict[str, Any]:
        request = OcrExecuteRequest.model_validate(payload)
        registration = _registration(request.model_id)
        input_path = Path(request.input_path)
        if not input_path.is_absolute():
            raise WorkbenchOcrError("llm.workbench.ocr.input_path_invalid")
        try:
            input_path = input_path.resolve(strict=True)
            if not input_path.is_file():
                raise OSError("OCR input is not a file")
            with input_path.open("rb") as handle:
                source = handle.read(request.max_input_bytes + 1)
        except OSError as error:
            raise WorkbenchOcrError("llm.workbench.ocr.input_unreadable") from error
        if not source or len(source) > request.max_input_bytes:
            raise WorkbenchOcrError("llm.workbench.ocr.input_size_invalid")
        if _sha256(source) != request.source_sha256:
            raise WorkbenchOcrError("llm.workbench.ocr.source_changed")

        try:
            resolver = (
                self._credentials.credential_for_frozen_execution
                if frozen_only
                else self._credentials.credential_for_execution
            )
            credential = resolver(
                registration.model_id,
                request.model_digest_sha256,
                request.dependency_digest_sha256,
            )
            self._credentials.verify_execution_content(
                credential,
                cancelled=cancelled,
            )
            environment = self._credentials.execution_environment(credential)
        except OcrCredentialError as error:
            raise WorkbenchOcrError(error.code) from error
        if credential.source_revision != request.expected_model_revision:
            raise WorkbenchOcrError("llm.workbench.ocr.model_snapshot_changed")
        worker = self._begin_tracked_worker(
            request=request,
            credential=credential,
            attempt_fence_sha256=attempt_fence_sha256,
            materialization_lease=materialization_lease,
        )
        try:
            response = self._exchange(
                {
                    "protocol": OCR_WORKER_PROTOCOL,
                    "operation": "execute",
                    "engine": registration.worker_engine,
                    "limits": {
                        "timeout_ms": request.timeout_ms,
                        "max_input_bytes": request.max_input_bytes,
                        "max_output_bytes": request.max_output_bytes,
                        "max_rss_bytes": request.max_rss_bytes,
                        "continuation_hint": request.continuation_hint,
                    },
                    "invocation": {
                        "experiment_id": request.request_id,
                        "input_path": str(input_path),
                        "source_sha256": request.source_sha256,
                        "expected_engine_version": request.expected_engine_version,
                        "expected_model_revision": request.expected_model_revision,
                        "model_digest_sha256": request.model_digest_sha256,
                        "dependency_digest_sha256": request.dependency_digest_sha256,
                        "policy_revision": request.policy_revision,
                        "timeout_ms": request.timeout_ms,
                        "max_input_bytes": request.max_input_bytes,
                        "max_output_bytes": request.max_output_bytes,
                        "max_rss_bytes": request.max_rss_bytes,
                        "continuation_hint": request.continuation_hint,
                    },
                },
                timeout_ms=request.timeout_ms,
                max_output_bytes=min(
                    DEFAULT_MAX_OUTPUT_BYTES + 64 * 1024,
                    request.max_output_bytes + 64 * 1024,
                ),
                cancelled=cancelled,
                environment_overrides=environment,
                tracked_worker=worker,
            )
        except WorkbenchOcrError as error:
            if error.worker_dispatch_state is OcrWorkerDispatchState.UNKNOWN:
                raise
            try:
                self._release_tracked_worker(
                    worker,
                    allow_not_started=(
                        error.worker_dispatch_state
                        is OcrWorkerDispatchState.NOT_STARTED
                    ),
                )
            except WorkbenchOcrError as cleanup_error:
                raise cleanup_error from error
            raise
        except BaseException as error:
            # A non-typed failure after admission cannot prove whether the child
            # process was started, so preserve the owner and its source lease.
            raise WorkbenchOcrError(
                "llm.workbench.ocr.worker_outcome_unknown",
                worker_dispatch_state=OcrWorkerDispatchState.UNKNOWN,
            ) from error
        try:
            self._credentials.verify_execution_content(
                credential,
                cancelled=cancelled,
            )
        except OcrCredentialError as error:
            failure = WorkbenchOcrError(
                error.code,
                worker_dispatch_state=OcrWorkerDispatchState.STARTED,
            )
            try:
                self._release_tracked_worker(worker)
            except WorkbenchOcrError as cleanup_error:
                raise cleanup_error from error
            raise failure from error
        try:
            result = self._execution_result_from_response(request, response)
        except WorkbenchOcrError as error:
            try:
                self._release_tracked_worker(worker)
            except WorkbenchOcrError as cleanup_error:
                raise cleanup_error from error
            raise
        try:
            self._release_tracked_worker(worker)
        except WorkbenchOcrError:
            raise
        return result

    def _execution_result_from_response(
        self,
        request: OcrExecuteRequest,
        response: dict[str, Any],
    ) -> dict[str, Any]:
        if not response.get("ok"):
            raise WorkbenchOcrError(
                str(response.get("code") or "llm.workbench.ocr.worker_failed"),
                worker_dispatch_state=OcrWorkerDispatchState.STARTED,
            )
        if response.get("resource_limit_enforced") is not True:
            raise WorkbenchOcrError(
                "llm.workbench.ocr.resource_limit_not_enforced",
                worker_dispatch_state=OcrWorkerDispatchState.STARTED,
            )
        raw_result = response.get("result")
        if not isinstance(raw_result, dict):
            raise WorkbenchOcrError(
                "llm.workbench.ocr.worker_response_invalid",
                worker_dispatch_state=OcrWorkerDispatchState.STARTED,
            )
        if (
            raw_result.get("experiment_id") != request.request_id
            or raw_result.get("engine_id") != request.model_id
            or raw_result.get("source_sha256") != request.source_sha256
            or raw_result.get("engine_version") != request.expected_engine_version
            or raw_result.get("model_revision") != request.expected_model_revision
            or raw_result.get("model_digest_sha256") != request.model_digest_sha256
            or raw_result.get("dependency_digest_sha256")
            != request.dependency_digest_sha256
        ):
            raise WorkbenchOcrError(
                "llm.workbench.ocr.result_fence_mismatch",
                worker_dispatch_state=OcrWorkerDispatchState.STARTED,
            )
        result_payload = {
            "request_id": raw_result.get("experiment_id"),
            "source_sha256": raw_result.get("source_sha256"),
            "model_id": raw_result.get("engine_id"),
            "execution_kind": "local_ocr",
            "engine_version": raw_result.get("engine_version"),
            "model_revision": raw_result.get("model_revision"),
            "model_digest_sha256": raw_result.get("model_digest_sha256"),
            "dependency_digest_sha256": raw_result.get(
                "dependency_digest_sha256"
            ),
            "pages": raw_result.get("pages"),
            "wall_time_ms": raw_result.get("wall_time_ms"),
            "peak_rss_bytes": raw_result.get("peak_rss_bytes"),
            "resource_limit_enforced": True,
        }
        if (
            len(
                json.dumps(
                    result_payload,
                    ensure_ascii=True,
                    separators=(",", ":"),
                ).encode("utf-8")
            )
            > request.max_output_bytes
        ):
            raise WorkbenchOcrError(
                "llm.workbench.ocr.worker_output_too_large",
                worker_dispatch_state=OcrWorkerDispatchState.STARTED,
            )
        try:
            result = OcrExecutionResult.model_validate(result_payload)
        except ValidationError as error:
            raise WorkbenchOcrError(
                "llm.workbench.ocr.worker_response_invalid",
                worker_dispatch_state=OcrWorkerDispatchState.STARTED,
            ) from error
        if result.peak_rss_bytes is not None and result.peak_rss_bytes > request.max_rss_bytes:
            raise WorkbenchOcrError(
                "llm.workbench.ocr.resource_limit_exceeded",
                worker_dispatch_state=OcrWorkerDispatchState.STARTED,
            )
        return result.model_dump(mode="json")

    def _probe(
        self,
        registration: _Registration,
        checked_at_unix_ms: int,
        policy: OcrExecutionPolicy,
        *,
        cancelled: OcrCancellationSignal | None = None,
        frozen_only: bool = False,
    ) -> OcrModelDescriptor:
        before = self._credentials.view_frozen(registration.model_id)
        result = self._probe_uncached(
            registration, checked_at_unix_ms, policy,
            cancelled=cancelled, frozen_only=frozen_only,
        )
        after = self._credentials.view_frozen(registration.model_id)
        if before == after:
            with self._probe_snapshot_lock:
                self._probe_snapshots[registration.model_id] = (after, result.model_copy(deep=True))
        return result

    def _probe_uncached(
        self,
        registration: _Registration,
        checked_at_unix_ms: int,
        policy: OcrExecutionPolicy,
        *,
        cancelled: OcrCancellationSignal | None = None,
        frozen_only: bool = False,
    ) -> OcrModelDescriptor:
        config = registration.config()
        credential_view = (
            self._credentials.view_frozen(registration.model_id)
            if frozen_only
            else self._credentials.view(registration.model_id)
        )
        credential = credential_view.credential
        if credential_view.state != "ready" or credential is None:
            reason = credential_view.reason_code or "llm.workbench.ocr.model_preparing"
            return OcrModelDescriptor(
                model_id=registration.model_id,
                display_name=registration.display_name,
                model_kind=registration.model_kind,
                availability="unavailable",
                device=registration.device,
                license_spdx=registration.license_spdx,
                reason_code=reason,
                detail=(
                    "Workbench is preparing a managed content snapshot for this model."
                    if reason == "llm.workbench.ocr.model_preparing"
                    else "The Workbench-managed OCR content credential is unavailable."
                ),
                config=config,
                policy=policy,
                checked_at_unix_ms=checked_at_unix_ms,
            )
        try:
            resolver = (
                self._credentials.credential_for_frozen_execution
                if frozen_only
                else self._credentials.credential_for_execution
            )
            credential = resolver(
                registration.model_id,
                credential.model_digest_sha256,
                credential.dependency_digest_sha256,
            )
            environment = self._credentials.execution_environment(credential)
            response = self._exchange(
                {
                    "protocol": OCR_WORKER_PROTOCOL,
                    "operation": "probe",
                    "engine": registration.worker_engine,
                    "checked_at_unix_ms": checked_at_unix_ms,
                    "limits": {
                        "timeout_ms": config.default_timeout_ms,
                        "max_input_bytes": config.max_input_bytes,
                        "max_output_bytes": config.max_output_bytes,
                        "max_rss_bytes": config.default_max_rss_bytes,
                    },
                },
                timeout_ms=registration.probe_timeout_ms(),
                max_output_bytes=1024 * 1024,
                cancelled=cancelled,
                environment_overrides=environment,
            )
            capability = response.get("capability")
            if not response.get("ok") or not isinstance(capability, dict):
                raise WorkbenchOcrError(
                    str(response.get("code") or "llm.workbench.ocr.probe_failed")
                )
            if (
                capability.get("engine_id") != registration.model_id
                or capability.get("device") != registration.device
            ):
                raise WorkbenchOcrError("llm.workbench.ocr.probe_identity_mismatch")
            if (
                capability.get("model_digest_sha256")
                != credential.model_digest_sha256
                or capability.get("dependency_digest_sha256")
                != credential.dependency_digest_sha256
                or capability.get("model_revision") != credential.source_revision
                or capability.get("credential_dependency_versions")
                != credential.dependency_versions
            ):
                raise WorkbenchOcrError("llm.workbench.ocr.model_snapshot_changed")
            availability = str(capability.get("availability") or "unavailable")
            if availability not in {"available", "degraded", "unavailable"}:
                raise WorkbenchOcrError("llm.workbench.ocr.probe_response_invalid")
            reason_code = capability.get("reason_code")
            if availability in {"unavailable", "degraded"} and not isinstance(reason_code, str):
                reason_code = "llm.workbench.ocr.model_unavailable"
            if availability == "available":
                reason_code = None
            return OcrModelDescriptor(
                model_id=registration.model_id,
                display_name=registration.display_name,
                model_kind=registration.model_kind,
                availability=availability,
                device=registration.device,
                engine_version=capability.get("engine_version"),
                model_revision=capability.get("model_revision"),
                model_digest_sha256=credential.model_digest_sha256,
                dependency_digest_sha256=credential.dependency_digest_sha256,
                license_spdx=registration.license_spdx,
                supports_pdf=bool(capability.get("supports_pdf", False)),
                reason_code=reason_code,
                detail=str(capability.get("detail") or "Local OCR capability probe completed."),
                config=config,
                policy=policy,
                checked_at_unix_ms=checked_at_unix_ms,
            )
        except OcrCredentialError as error:
            return OcrModelDescriptor(
                model_id=registration.model_id,
                display_name=registration.display_name,
                model_kind=registration.model_kind,
                availability="unavailable",
                device=registration.device,
                license_spdx=registration.license_spdx,
                reason_code=error.code,
                detail="The Workbench-managed OCR credential changed and is being prepared again.",
                config=config,
                policy=policy,
                checked_at_unix_ms=checked_at_unix_ms,
            )
        except WorkbenchOcrError as error:
            return OcrModelDescriptor(
                model_id=registration.model_id,
                display_name=registration.display_name,
                model_kind=registration.model_kind,
                availability="unavailable",
                device=registration.device,
                license_spdx=registration.license_spdx,
                reason_code=error.code,
                detail=f"The bounded local OCR capability probe failed ({error.code}).",
                config=config,
                policy=policy,
                checked_at_unix_ms=checked_at_unix_ms,
            )
        except OSError:
            return OcrModelDescriptor(
                model_id=registration.model_id,
                display_name=registration.display_name,
                model_kind=registration.model_kind,
                availability="unavailable",
                device=registration.device,
                license_spdx=registration.license_spdx,
                reason_code="llm.workbench.ocr.worker_unavailable",
                detail="The local OCR worker process is unavailable.",
                config=config,
                policy=policy,
                checked_at_unix_ms=checked_at_unix_ms,
            )
        except (ValueError, TypeError):
            return OcrModelDescriptor(
                model_id=registration.model_id,
                display_name=registration.display_name,
                model_kind=registration.model_kind,
                availability="unavailable",
                device=registration.device,
                license_spdx=registration.license_spdx,
                reason_code="llm.workbench.ocr.probe_response_invalid",
                detail="The local OCR worker returned an invalid capability response.",
                config=config,
                policy=policy,
                checked_at_unix_ms=checked_at_unix_ms,
            )

    def _exchange(
        self,
        payload: dict[str, Any],
        *,
        timeout_ms: int,
        max_output_bytes: int,
        cancelled: OcrCancellationSignal | None = None,
        environment_overrides: dict[str, str] | None = None,
        tracked_worker: _TrackedOcrWorker | None = None,
    ) -> dict[str, Any]:
        if self.worker_script is not None and not self.worker_script.is_file():
            raise WorkbenchOcrError("llm.workbench.ocr.worker_unavailable")
        encoded = json.dumps(payload, separators=(",", ":")).encode("utf-8")
        environment = dict(os.environ)
        environment.update(
            {
                "HF_HUB_OFFLINE": "1",
                "TRANSFORMERS_OFFLINE": "1",
                "PADDLE_PDX_DISABLE_MODEL_SOURCE_CHECK": "True",
            }
        )
        if self.ocr_runtime_root is not None:
            python_runtime = self.ocr_runtime_root / "python-runtime"
            if not python_runtime.is_dir():
                raise WorkbenchOcrError(
                    "llm.workbench.ocr.worker_unavailable"
                )
            # The management probe and the physical worker must resolve the
            # same packaged dependencies.  Replace, rather than extend, any
            # caller PYTHONPATH so host packages cannot shadow that snapshot.
            environment["PYTHONPATH"] = str(python_runtime)
            environment["PYTHONNOUSERSITE"] = "1"
            font_manifest = self.ocr_runtime_root / "assets" / "fonts" / "font-manifest.json"
            packaged_font: Path | None = None
            try:
                manifest = json.loads(font_manifest.read_text(encoding="utf-8"))
                relative_font = manifest.get("font_file") if isinstance(manifest, dict) else None
                license_file = manifest.get("license_file") if isinstance(manifest, dict) else None
                license_spdx = manifest.get("license_spdx") if isinstance(manifest, dict) else None
                candidate = (
                    (font_manifest.parent / relative_font).resolve(strict=True)
                    if isinstance(relative_font, str)
                    else None
                )
                license_path = (
                    (font_manifest.parent / license_file).resolve(strict=True)
                    if isinstance(license_file, str)
                    else None
                )
                font_root = font_manifest.parent.resolve()
                if (
                    candidate is not None
                    and license_path is not None
                    and candidate.parent == font_root
                    and license_path.parent == font_root
                    and license_path.is_file()
                    and license_spdx == "OFL-1.1"
                ):
                    packaged_font = candidate
            except (OSError, TypeError, ValueError):
                packaged_font = None
            if packaged_font is not None and packaged_font.is_file():
                environment["PADDLE_PDX_LOCAL_FONT_FILE_PATH"] = str(packaged_font)
        if environment_overrides:
            environment.update(environment_overrides)
        creation_flags = getattr(subprocess, "CREATE_NO_WINDOW", 0) if os.name == "nt" else 0
        if cancelled is not None and cancelled.is_set():
            raise WorkbenchOcrError("llm.workbench.ocr.cancelled")
        try:
            process = subprocess.Popen(
                list(self.worker_command),
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                env=environment,
                creationflags=creation_flags,
            )
        except Exception as error:
            raise WorkbenchOcrError(
                "llm.workbench.ocr.worker_unavailable",
                worker_dispatch_state=OcrWorkerDispatchState.UNKNOWN,
            ) from error

        if tracked_worker is not None:
            try:
                self._attach_tracked_process(tracked_worker, process)
            except WorkbenchOcrError:
                _terminate_and_reap_ocr_worker(process, stream_threads=())
                raise

        stream_threads: list[threading.Thread] = []

        def dispatched_error(code: str) -> WorkbenchOcrError:
            closed = _terminate_and_reap_ocr_worker(
                process,
                stream_threads=tuple(stream_threads),
            )
            return WorkbenchOcrError(
                code if closed else "llm.workbench.ocr.worker_outcome_unknown",
                worker_dispatch_state=(
                    OcrWorkerDispatchState.STARTED
                    if closed
                    else OcrWorkerDispatchState.UNKNOWN
                ),
            )

        if process.stdin is None or process.stdout is None or process.stderr is None:
            raise dispatched_error("llm.workbench.ocr.worker_failed")

        try:
            process.stdin.write(encoded)
            process.stdin.close()
        except (OSError, ValueError) as error:
            raise dispatched_error("llm.workbench.ocr.worker_failed") from error

        stdout_queue: queue.Queue[tuple[bytes, bool, BaseException | None]] = queue.Queue(maxsize=1)
        stderr_queue: queue.Queue[tuple[bytes, bool, BaseException | None]] = queue.Queue(maxsize=1)
        if tracked_worker is not None:
            self._record_tracked_streams(
                tracked_worker,
                stream_threads=stream_threads,
            )
        stdout_thread = threading.Thread(
            target=_capture_stream,
            args=(process.stdout, max_output_bytes, stdout_queue),
            daemon=True,
        )
        stderr_thread = threading.Thread(
            target=_capture_stream,
            args=(process.stderr, 64 * 1024, stderr_queue),
            daemon=True,
        )
        try:
            stdout_thread.start()
            stream_threads.append(stdout_thread)
            stderr_thread.start()
            stream_threads.append(stderr_thread)
        except RuntimeError as error:
            raise dispatched_error("llm.workbench.ocr.worker_failed") from error
        deadline = time.monotonic() + timeout_ms / 1_000
        while process.poll() is None and time.monotonic() < deadline:
            if cancelled is not None and cancelled.is_set():
                raise dispatched_error("llm.workbench.ocr.cancelled")
            time.sleep(0.02)
        if process.poll() is None:
            raise dispatched_error("llm.workbench.ocr.worker_timed_out")
        try:
            stdout, stdout_exceeded, stdout_error = stdout_queue.get(timeout=2)
            stderr, _, stderr_error = stderr_queue.get(timeout=2)
        except queue.Empty as error:
            raise dispatched_error("llm.workbench.ocr.worker_failed") from error
        for stream_thread in stream_threads:
            stream_thread.join(timeout=2)
        if any(stream_thread.is_alive() for stream_thread in stream_threads):
            raise dispatched_error("llm.workbench.ocr.worker_failed")
        if not _terminate_and_reap_ocr_worker(
            process,
            stream_threads=tuple(stream_threads),
        ):
            raise WorkbenchOcrError(
                "llm.workbench.ocr.worker_outcome_unknown",
                worker_dispatch_state=OcrWorkerDispatchState.UNKNOWN,
            )
        if stdout_error is not None or stderr_error is not None:
            raise dispatched_error("llm.workbench.ocr.worker_failed")
        if stdout_exceeded:
            raise dispatched_error("llm.workbench.ocr.worker_output_too_large")
        if process.returncode != 0:
            exit_code = _worker_exit_error_code(process.returncode)
            del stderr
            raise dispatched_error(exit_code)
        try:
            response = json.loads(stdout)
        except (TypeError, ValueError) as error:
            raise dispatched_error(
                "llm.workbench.ocr.worker_response_invalid"
            ) from error
        if not isinstance(response, dict):
            raise dispatched_error("llm.workbench.ocr.worker_response_invalid")
        return response


def _registration(model_id: str) -> _Registration:
    for registration in _REGISTRATIONS:
        if registration.model_id == model_id:
            return registration
    raise WorkbenchOcrError("llm.workbench.ocr.model_unknown")


def default_ocr_execution_policy(model_id: str) -> OcrExecutionPolicy:
    return _registration(model_id).default_policy()


def _capture_stream(
    stream: Any,
    limit: int,
    result_queue: queue.Queue[tuple[bytes, bool, BaseException | None]],
) -> None:
    captured = bytearray()
    exceeded = False
    try:
        while True:
            chunk = stream.read(8 * 1024)
            if not chunk:
                break
            if len(captured) + len(chunk) > limit:
                exceeded = True
                continue
            captured.extend(chunk)
        result_queue.put((bytes(captured), exceeded, None))
    except BaseException as error:
        result_queue.put((bytes(captured), exceeded, error))


def _terminate_and_reap_ocr_worker(
    process: Any,
    *,
    stream_threads: tuple[threading.Thread, ...],
) -> bool:
    """Close one spawned worker before its outcome becomes known."""

    try:
        if process.poll() is None:
            process.kill()
    except Exception:
        pass
    reaped = False
    try:
        process.wait(timeout=2)
        reaped = process.poll() is not None
    except Exception:
        reaped = False
    for stream_name in ("stdin", "stdout", "stderr"):
        stream = getattr(process, stream_name, None)
        if stream is None:
            continue
        try:
            stream.close()
        except Exception:
            reaped = False
    for stream_thread in stream_threads:
        stream_thread.join(timeout=2)
        if stream_thread.is_alive():
            reaped = False
    return reaped


def _worker_exit_error_code(returncode: int) -> str:
    windows_status = returncode & 0xFFFF_FFFF
    if windows_status in {0xC000_0017, 0xC000_012D}:
        return "llm.workbench.ocr.resource_limit_exceeded"
    if windows_status in {0xC000_0005, 0xC000_0374, 0xC000_0409}:
        return "llm.workbench.ocr.worker_native_crash"
    return "llm.workbench.ocr.worker_failed"


def _ocr_request_fence_sha256(request: OcrExecuteRequest) -> str:
    return _sha256(
        json.dumps(
            request.model_dump(mode="json"),
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
    )


def _sha256(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def _stable_code(value: str) -> bool:
    return (
        1 <= len(value) <= 128
        and value.count(".") >= 1
        and all(
            part
            and all(character.isalnum() or character == "_" for character in part)
            for part in value.split(".")
        )
    )


__all__ = [
    "DEEPSEEK_OCR_MODEL_ID",
    "OCR_CATALOG_OPERATION",
    "OCR_POLICY_UPDATE_OPERATION",
    "OCR_SETTINGS_GET_OPERATION",
    "OCR_SETTINGS_UPDATE_OPERATION",
    "OCR_TASK_CANCEL_OPERATION",
    "OCR_TASK_LIST_OPERATION",
    "OCR_TASK_RESULT_OPERATION",
    "OCR_TASK_START_OPERATION",
    "OCR_TASK_STATUS_OPERATION",
    "OCR_LOCAL_CHANNEL_ID",
    "OCR_PROTOCOL",
    "OcrCatalogRequest",
    "OcrCatalogSnapshot",
    "OcrExecutionPolicy",
    "OcrExecuteRequest",
    "OcrExecutionResult",
    "OcrModelDescriptor",
    "OcrWorkerMaterializationLease",
    "OcrWorkerDispatchState",
    "PP_OCR_MODEL_ID",
    "WorkbenchOcrError",
    "WorkbenchOcrRegistry",
    "default_ocr_execution_policy",
]
