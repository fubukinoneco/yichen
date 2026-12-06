"""OCR lifecycle adapter: source and report stay local; the model belongs to Furnace."""

from __future__ import annotations

import hashlib
from pathlib import Path
import os
import stat
import threading
import time

from core.llm_core.ocr.registry import (
    OcrCatalogRequest, OcrCatalogSnapshot, OcrExecuteRequest, OcrModelDescriptor,
    WorkbenchOcrError, unavailable_ocr_catalog,
)

from .furnace_client import FurnaceTransport, FurnaceTransportError


_UNAVAILABLE = "llm.workbench.ocr.model_owner_unavailable"


class FurnaceOcrRegistry:
    """Recognized production adapter with no model paths, credentials or child process."""

    __slots__ = ("_transport", "_closed", "_lock", "_active")

    def __init__(self, transport: FurnaceTransport) -> None:
        if type(transport) is not FurnaceTransport:
            raise TypeError("OCR needs the authenticated Furnace transport")
        self._transport = transport
        self._closed = threading.Event()
        self._lock = threading.Lock()
        self._active = 0

    def __setattr__(self, name, value) -> None:
        if name == "_transport" and hasattr(self, "_transport"):
            raise AttributeError("the OCR transport cannot be rebound")
        object.__setattr__(self, name, value)

    @property
    def transport(self) -> FurnaceTransport:
        return self._transport

    def seal_for_production(self) -> None:
        if self._closed.is_set():
            raise WorkbenchOcrError(_UNAVAILABLE)

    @property
    def active_worker_count(self) -> int:
        with self._lock:
            return self._active

    def stop(self) -> None:
        self._closed.set()

    def _observe_catalog(self) -> tuple[OcrCatalogSnapshot, tuple[int, int] | None]:
        try:
            if self._closed.is_set():
                raise FurnaceTransportError(_UNAVAILABLE)
            reply = self._transport.ocr_catalog()
            revision = reply["catalog_generation"], reply["furnace_generation"]
            if any(type(value) is not int or value < 1 for value in revision):
                raise ValueError("invalid Furnace catalog generation")
            return OcrCatalogSnapshot.model_validate(reply["ocr"]), revision
        except (FurnaceTransportError, KeyError, TypeError, ValueError):
            return OcrCatalogSnapshot.model_validate(unavailable_ocr_catalog(_UNAVAILABLE)), None

    def catalog(self, payload=None, *, policies=None, frozen_only=True) -> dict:
        request = OcrCatalogRequest.model_validate(payload or {})
        checked_at = request.checked_at_unix_ms or max(1, time.time_ns() // 1_000_000)
        snapshot, _ = self._observe_catalog()
        return OcrCatalogSnapshot(
            checked_at_unix_ms=checked_at,
            models=[
                model.model_copy(update={
                    "checked_at_unix_ms": checked_at, "policy": (policies or {}).get(model.model_id, model.policy),
                })
                for model in snapshot.models
            ],
        ).model_dump(mode="json")

    def probe(self, model_id, *, policy, checked_at_unix_ms=None, frozen_only=True) -> OcrModelDescriptor:
        return self.probe_for_execution(model_id, policy=policy, checked_at_unix_ms=checked_at_unix_ms)[0]

    def probe_for_execution(self, model_id, *, policy, checked_at_unix_ms=None):
        snapshot, revision = self._observe_catalog()
        for model in snapshot.models:
            if model.model_id == model_id:
                return model.model_copy(update={
                    "policy": policy, "checked_at_unix_ms": checked_at_unix_ms or snapshot.checked_at_unix_ms,
                }), revision
        raise WorkbenchOcrError("llm.workbench.ocr.model_unknown")

    def update_snapshot_pins(self, pins) -> None:
        # The model owner pins its sealed generation; no local snapshot can be
        # deleted by a caller or requires an additional on-disk lease.
        pass

    def reconcile_execution(self, *, request_id, attempt_fence_sha256) -> None:
        # Ordinary Furnace release retains the original input and reaps the
        # original worker. A Workbench retry cannot recover or reissue it.
        pass

    def execute(
        self, payload, *, cancelled=None, frozen_only=True, attempt_fence_sha256=None, materialization_lease=None,
        owner_revision=None,
    ) -> dict:
        spec = OcrExecuteRequest.model_validate(payload)
        path = Path(spec.input_path)
        try:
            before = path.lstat()
            if (not path.is_absolute() or not stat.S_ISREG(before.st_mode)
                    or getattr(before, "st_file_attributes", 0) & 0x400):
                raise ValueError("the OCR source must be a managed regular file")
            with path.open("rb") as handle:
                opened = os.fstat(handle.fileno())
                if (opened.st_dev, opened.st_ino) != (before.st_dev, before.st_ino):
                    raise ValueError("the OCR source changed before it opened")
                content = handle.read(spec.max_input_bytes + 1)
        except (OSError, ValueError):
            raise WorkbenchOcrError("llm.workbench.ocr.input_unreadable") from None
        if not content or len(content) > spec.max_input_bytes:
            raise WorkbenchOcrError("llm.workbench.ocr.input_size_invalid")
        if hashlib.sha256(content).hexdigest() != spec.source_sha256:
            raise WorkbenchOcrError("llm.workbench.ocr.source_changed")
        cancellation = _Cancellation(self._closed, cancelled)
        with self._lock:
            if cancellation.is_set():
                raise WorkbenchOcrError("llm.workbench.ocr.cancelled")
            self._active += 1
        try:
            return self._transport.recognize_ocr(
                spec=spec, source=content, cancellation=cancellation, owner_revision=owner_revision,
            )
        finally:
            with self._lock:
                self._active -= 1


class _Cancellation:
    def __init__(self, closed, cancelled):
        self._closed = closed
        self._cancelled = cancelled

    def is_set(self):
        return self._closed.is_set() or (self._cancelled is not None and self._cancelled.is_set())
