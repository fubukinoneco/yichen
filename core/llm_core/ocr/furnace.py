"""The model owner's OCR adapter; inference uses the ordinary per-channel queue."""

from __future__ import annotations

import base64
from dataclasses import dataclass
import os
from pathlib import Path
from tempfile import NamedTemporaryFile
import threading
import time

from ..contracts import ChannelConfig, ErrorInfo, LLMRequest, MediaSourceType, ModelSpec, Operation
from ..remote_call.base import ProviderAdapter, ProviderError, ProviderResult
from ..remote_call.http_transport import current_provider_cancellation_check, current_provider_request_budget
from .registry import (
    DEEPSEEK_OCR_MODEL_ID, PP_OCR_MODEL_ID, OcrExecuteRequest, OcrWorkerDispatchState,
    OcrWorkerMaterializationLease, WorkbenchOcrError, WorkbenchOcrRegistry, builtin_ocr_channel_id,
    default_ocr_execution_policy, registered_ocr_channel_rows,
)


ADAPTER_ID = "furnace_ocr"
MODEL_IDS = (PP_OCR_MODEL_ID, DEEPSEEK_OCR_MODEL_ID)


class FurnaceOcrOwner:
    def __init__(self, registry: WorkbenchOcrRegistry) -> None:
        self.registry = registry
        self.registry.seal_for_production()
        self.channels = tuple(
            ChannelConfig.model_construct(
                channel_id=builtin_ocr_channel_id(model_id), provider_id="beichen-ocr", adapter=ADAPTER_ID,
                enabled=True, activation_explicit=True,
                models=[ModelSpec(model_id=model_id, provider_model=model_id, operations={Operation.OCR})],
            )
            for model_id in MODEL_IDS
        )
        self._lock = threading.Lock()
        self._stop = threading.Event()
        self._prepared = threading.Event()
        self._preparer: threading.Thread | None = None
        self._unreaped: dict[str, tuple[str, str]] = {}
        self._gpu_enabled = os.environ.get("YICHEN_ENABLE_DEEPSEEK_OCR_GPU") == "1"

    def start(self) -> None:
        with self._lock:
            if self._preparer is None and not self._stop.is_set():
                self._preparer = threading.Thread(
                    target=self._prepare, name="furnace-ocr-catalog", daemon=True,
                )
                self._preparer.start()

    def _prepare(self) -> None:
        pins = set()
        try:
            for model_id in MODEL_IDS if self._gpu_enabled else (PP_OCR_MODEL_ID,):
                if self._stop.is_set():
                    break
                descriptor = self.registry.freeze_model_for_management(
                    model_id, policy=default_ocr_execution_policy(model_id),
                    checked_at_unix_ms=max(1, time.time_ns() // 1_000_000), cancelled=self._stop,
                )
                if descriptor.availability == "available" and descriptor.model_digest_sha256:
                    pins.add((model_id, descriptor.model_digest_sha256))
            self.registry.update_snapshot_pins(pins)
        finally:
            self._prepared.set()

    def stop(self) -> None:
        self._stop.set()
        self.registry.stop()
        if self._preparer is not None:
            self._preparer.join(timeout=5)

    def catalog(self, *, missing_reason: str | None = None) -> dict:
        catalog = self.registry.catalog(frozen_only=True)
        for model in catalog["models"]:
            if model["model_id"] == DEEPSEEK_OCR_MODEL_ID and not self._gpu_enabled:
                model["reason_code"] = "llm.workbench.ocr.gpu_disabled"
            elif (self._prepared.is_set() and model["reason_code"] == "llm.workbench.ocr.model_preparing"):
                model["reason_code"] = missing_reason or "llm.workbench.ocr.model_unavailable"
        return catalog

    def channel_rows(self) -> tuple[dict, ...]:
        return registered_ocr_channel_rows(self.catalog()["models"])

    def reaped(self, request_id: str, fence: str) -> bool:
        self.registry.reconcile_execution(request_id=request_id, attempt_fence_sha256=fence)
        return not self.registry.execution_active(request_id, fence)

    def execute(self, request: OcrExecuteRequest, fence: str,
                lease: OcrWorkerMaterializationLease | None = None) -> dict:
        if self._stop.is_set() or (request.model_id == DEEPSEEK_OCR_MODEL_ID and not self._gpu_enabled):
            raise WorkbenchOcrError("llm.workbench.ocr.model_unavailable")
        prior = self._unreaped.get(request.model_id)
        if prior is not None and not self.reaped(*prior):
            raise WorkbenchOcrError("llm.workbench.ocr.worker_busy")
        self._unreaped.pop(request.model_id, None)
        cancellation = _Cancellation(self._stop, current_provider_cancellation_check())
        if cancellation.is_set():
            raise WorkbenchOcrError("llm.workbench.ocr.cancelled")
        budget = current_provider_request_budget()
        if budget is not None:
            remaining = int((budget.deadline - time.monotonic()) * 1000)
            if remaining <= 0:
                raise WorkbenchOcrError("llm.workbench.ocr.worker_timed_out")
            request = request.model_copy(update={"timeout_ms": min(remaining, request.timeout_ms)})
        try:
            return self.registry.execute(
                request.model_dump(mode="json"), frozen_only=True,
                cancelled=cancellation, attempt_fence_sha256=fence, materialization_lease=lease,
            )
        except WorkbenchOcrError as error:
            if error.worker_dispatch_state is OcrWorkerDispatchState.UNKNOWN:
                self._unreaped[request.model_id] = (request.request_id, fence)
            raise


@dataclass(frozen=True)
class _Cancellation:
    stopped: threading.Event
    task: object

    def is_set(self) -> bool:
        return self.stopped.is_set() or (self.task is not None and self.task())


class FurnaceOcrAdapter(ProviderAdapter):
    provider_id = "beichen-ocr"
    operations = frozenset({Operation.OCR})

    def __init__(self, channel, runtime, artifacts, owner: FurnaceOcrOwner) -> None:
        super().__init__(channel, runtime, artifacts)
        self.owner = owner

    def execute(self, request: LLMRequest, progress=None, resume_state=None) -> ProviderResult:
        payload = request.metadata.get("furnace_ocr")
        image = request.input.media
        if (not isinstance(payload, dict) or set(payload) != {"request", "fence"}
                or image is None or len(image.sources) != 1):
            raise ProviderError(ErrorInfo(
                code="llm.workbench.ocr.worker_request_invalid", module="OCR",
                message="The OCR invocation lacks an owner-issued source.",
            ))
        lease = None
        try:
            source = image.sources[0]
            path = source.value
            if source.kind is MediaSourceType.BASE64:
                # Native TOOL input is transferred to the same owner before the
                # worker sees it. On an unknown outcome, its lease survives.
                bound = payload["request"]["max_input_bytes"]
                if len(path) > 4 * ((bound + 2) // 3):
                    raise WorkbenchOcrError("llm.workbench.ocr.input_size_invalid")
                data = base64.b64decode(path, validate=True)
                if not data or len(data) > bound:
                    raise WorkbenchOcrError("llm.workbench.ocr.input_size_invalid")
                with NamedTemporaryFile(dir=self.artifacts.artifact_dir, prefix=".ocr-native-", delete=False) as handle:
                    owned_path = Path(handle.name)
                    lease = OcrWorkerMaterializationLease(lambda: owned_path.unlink(missing_ok=True))
                    handle.write(data)
                path = str(owned_path)
            elif source.kind is not MediaSourceType.LOCAL_PATH:
                raise WorkbenchOcrError("llm.workbench.ocr.worker_request_invalid")
            spec = OcrExecuteRequest.model_validate({**payload["request"], "input_path": path})
            if spec.model_id != request.route.model_id:
                raise WorkbenchOcrError("llm.workbench.ocr.worker_request_invalid")
            return ProviderResult(data={"ocr": self.owner.execute(spec, payload["fence"], lease)})
        except WorkbenchOcrError as error:
            details = {"worker_dispatch_state": error.worker_dispatch_state.value}
            raise ProviderError(ErrorInfo(
                code=error.code, module="OCR", message="The managed OCR invocation did not complete.",
                details=details,
            )) from None
        except (OSError, ValueError, TypeError, KeyError):
            raise ProviderError(ErrorInfo(
                code="llm.workbench.ocr.worker_request_invalid", module="OCR",
                message="The OCR invocation cannot materialize a bounded source.",
            )) from None
        finally:
            if lease is not None and not lease.registry_owned:
                lease.release_from_adapter()

    def reconnect(self) -> None:
        pass

    def close(self) -> None:
        # The application, not one channel version, owns the registry.
        pass
