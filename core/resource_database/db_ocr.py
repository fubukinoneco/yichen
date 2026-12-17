"""Database image-page client for the existing Workbench OCR port."""

from __future__ import annotations

import hashlib
import re
import secrets
import stat
from contextlib import suppress
from pathlib import Path

from core.yichen_llm_workbench.ocr import (
    OCR_TASK_CANCEL_OPERATION,
    OCR_TASK_RESULT_OPERATION,
    OCR_TASK_START_OPERATION,
    OCR_TASK_STATUS_OPERATION,
)

from .storage import atomic_json, load_json, ordinary
from .db_material_common import MaterialError
from .db_ocr_document import DocumentOcr, OcrDocumentIncomplete, OcrPageImageError
from .task_receipt import ModuleTaskError


_ACTIVE_STATES = {"queued", "running", "cancelling"}
_TERMINAL_FAILURES = {"failed", "cancelled"}
_RESULT_INVALID = "resource_manager.database_ocr_result_invalid"
_ORIGINAL_UNCONFIRMED = "resource_manager.database_ocr_original_unconfirmed"
RECOVER_OPERATION = "resource.database_index.ocr_recover"
_TASK_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}\Z")
_START_REFUSED = {
    "resource.database_index.ocr_input_invalid",
    "resource.database_index.ocr_port_unavailable",
    "resource.database_index.ocr_request_invalid",
    "resource.database_index.ocr_route_changed",
    "resource_manager.database_ocr_input_invalid",
    "llm.workbench.v2.vision_model_unavailable",
    "llm.workbench.ocr.chat_route_unavailable",
    "llm.workbench.ocr.gpu_disabled",
    "llm.workbench.ocr.input_path_invalid",
    "llm.workbench.ocr.input_size_invalid",
    "llm.workbench.ocr.input_unreadable",
    "llm.workbench.ocr.model_owner_unavailable",
    "llm.workbench.ocr.model_unavailable",
    "llm.workbench.ocr.model_unknown",
    "llm.workbench.ocr.production_registry_invalid",
    "llm.workbench.ocr.source_changed",
    "llm.workbench.ocr.task_capacity_full",
    "llm.workbench.ocr.worker_unavailable",
}


class DbOcrError(RuntimeError):
    def __init__(self, code: str, *, page: int | None, task_id: str | None = None, cause_code: str | None = None,
                 outcome_unknown: bool = False):
        super().__init__(code)
        self.code = code
        self.page = page
        self.task_id = task_id
        self.cause_code = cause_code
        self.outcome_unknown = outcome_unknown


class WorkbenchPageOcr:
    def __init__(self, workbench_session, *, material_root: Path, stop_event, cancel=None, replacement=None):
        self._workbench = workbench_session
        self._root = material_root.resolve()
        self._stop = stop_event
        self._cancel_event = cancel if cancel is not None else stop_event
        self._pending = None
        self._document = None
        self._local = None
        self._replacement = replacement

    def bind_pdf(self, scan_image, pending_pages):
        # Created by one prepare operation. No settings query for all-text PDFs.
        self._scan_image = scan_image
        self._pending = pending_pages

    def _scans(self, source, first):
        yield first, source.read_bytes()
        for page in self._pending:
            if self._stopped():
                raise DbOcrError("resource_manager.database_cancelled", page=page)
            if page <= first or self._receipt(source.parent, page).exists():
                continue
            try:
                png = self._scan_image(page - 1)
            except (MaterialError, OSError, ValueError) as error:
                raise OcrPageImageError(page) from error
            if png is not None:
                yield page, png

    def _document_result(self, source, page, digest):
        try:
            if self._document is None:
                self._document = DocumentOcr(self._workbench, source.parent, self._stop, self._cancel_event)
                self._document.reconcile(replacement=self._replacement)
                self._local = self._workbench.local_ocr_enabled()
                if self._replacement is not None and self._local is True:
                    raise DbOcrError("resource.database_index.ocr_route_changed", page=page)
                if self._local is False:
                    self._document.transcribe(self._scans(source, page))
            result = self._document.result(page, digest)
            if result is not None or self._local is True:
                return result
            raise DbOcrError(_RESULT_INVALID, page=page)
        except OcrDocumentIncomplete:
            raise
        except ModuleTaskError as error:
            code = _ORIGINAL_UNCONFIRMED if error.outcome_unknown else error.code
            raise DbOcrError(code, page=getattr(error, "page", None), cause_code=error.code,
                             outcome_unknown=error.outcome_unknown) from error

    def _stopped(self):
        return self._stop.is_set() or self._cancel_event.is_set()

    @staticmethod
    def _receipt(material: Path, page: int) -> Path:
        return material / f".ocr-receipt-{page}.json"

    def committed(self, material: Path, page: int) -> None:
        # Receipt retention ends at the material checkpoint, not on OCR success.
        with suppress(OSError):
            self._receipt(material, page).unlink(missing_ok=True)

    def _cancel(self, reference: dict, receipt: Path, snapshot: dict, page: int) -> None:
        try:
            result = self._workbench.ocr_task(OCR_TASK_CANCEL_OPERATION, reference)
            if (isinstance(result, dict) and result.get("state") in _TERMINAL_FAILURES
                    and all(result.get(key) == snapshot[key] for key in ("task_id", "request_id", "source_sha256"))):
                receipt.unlink(missing_ok=True)
        except (OSError, RuntimeError):
            pass  # Leave the original reference for read-only reconciliation.
        raise DbOcrError("resource_manager.database_cancelled", page=page, task_id=reference["task_id"])

    def __call__(self, image_path: Path, *, page: int) -> dict:
        if self._stopped():
            raise DbOcrError("resource_manager.database_cancelled", page=page)
        try:
            source = image_path.resolve(strict=True)
            if not source.is_relative_to(self._root) or source.suffix.lower() != ".png":
                raise DbOcrError("resource_manager.database_ocr_input_invalid", page=page)
            with source.open("rb") as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
        except OSError as error:
            raise DbOcrError("resource_manager.database_ocr_input_unreadable", page=page) from error

        if self._stopped():
            raise DbOcrError("resource_manager.database_cancelled", page=page)
        receipt = self._receipt(source.parent, page)
        try:
            info = ordinary(receipt)
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or not 0 < info.st_size <= 512:
                raise ValueError("invalid OCR receipt file")
            saved = load_json(receipt)
            if (not isinstance(saved, dict) or saved.keys() != {"request_id", "source_sha256", "task_id"}
                    or saved["source_sha256"] != digest or not isinstance(saved["request_id"], str)
                    or not re.fullmatch(rf"db-ocr-{page}-[a-f0-9]{{32}}", saved["request_id"])
                    or (saved["task_id"] is not None and (not isinstance(saved["task_id"], str)
                                                        or not _TASK_ID.fullmatch(saved["task_id"])))):
                raise ValueError("invalid OCR receipt")
        except FileNotFoundError:
            saved = None
        except (OSError, ValueError) as error:
            raise DbOcrError(_ORIGINAL_UNCONFIRMED, page=page) from error

        if saved is None:
            if self._pending is not None:
                document_result = self._document_result(source, page, digest)
                if document_result is not None:
                    return document_result
            snapshot = {"request_id": f"db-ocr-{page}-{secrets.token_hex(16)}", "source_sha256": digest, "task_id": None}
            if self._stopped():
                raise DbOcrError("resource_manager.database_cancelled", page=page)
            atomic_json(receipt, snapshot)
        else:
            snapshot = saved
        request_id = snapshot["request_id"]
        request = {"request_id": request_id, "input_path": str(source), "source_sha256": digest}
        if self._stopped():
            if saved is None:
                receipt.unlink(missing_ok=True)
            raise DbOcrError("resource_manager.database_cancelled", page=page, task_id=snapshot["task_id"])
        try:
            # Recovery is read-only, even when start never returned a task ID.
            task = (self._workbench.ocr_task(OCR_TASK_START_OPERATION, request) if saved is None else
                    self._workbench.recover_ocr_task(request, task_id=saved["task_id"]))
        except RuntimeError as error:
            code = getattr(error, "code", None)
            if saved is None and code in _START_REFUSED and not getattr(error, "outcome_unknown", False):
                receipt.unlink(missing_ok=True)
                raise DbOcrError(code, page=page) from error
            raise DbOcrError(_ORIGINAL_UNCONFIRMED, page=page, task_id=snapshot["task_id"], cause_code=code) from error

        task_id = task.get("task_id") if isinstance(task, dict) else None
        if (not isinstance(task_id, str) or not _TASK_ID.fullmatch(task_id)
                or (snapshot["task_id"] is not None and task_id != snapshot["task_id"])):
            raise DbOcrError(_RESULT_INVALID, page=page)
        reference = {"task_id": task_id}
        while True:
            if (not isinstance(task, dict) or task.get("task_id") != task_id or task.get("request_id") != request_id
                    or task.get("source_sha256") != digest):
                raise DbOcrError(_RESULT_INVALID, page=page, task_id=task_id)
            if snapshot["task_id"] is None:
                snapshot["task_id"] = task_id
                atomic_json(receipt, snapshot)
            state = task.get("state")
            if not isinstance(state, str):
                raise DbOcrError(_RESULT_INVALID, page=page, task_id=task_id)
            if state in _TERMINAL_FAILURES:
                code = task.get("error_code") or "resource_manager.database_ocr_failed"
                receipt.unlink(missing_ok=True)
                raise DbOcrError(code, page=page, task_id=task_id)
            if state == "succeeded":
                if self._stopped():
                    raise DbOcrError("resource_manager.database_cancelled", page=page, task_id=task_id)
                break
            if state not in _ACTIVE_STATES:
                raise DbOcrError(_RESULT_INVALID, page=page, task_id=task_id)
            if self._stop.is_set() or self._cancel_event.wait(1.0):
                self._cancel(reference, receipt, snapshot, page)
            task = self._read(OCR_TASK_STATUS_OPERATION, reference, page=page)

        result = self._read(OCR_TASK_RESULT_OPERATION, reference, page=page)
        if self._stopped():
            raise DbOcrError("resource_manager.database_cancelled", page=page, task_id=task_id)
        pages = result.get("pages") if isinstance(result, dict) else None
        kind = task.get("execution_kind")
        if (not isinstance(pages, list) or len(pages) != 1 or not isinstance(pages[0], dict)
                or result.get("request_id") != request_id or result.get("source_sha256") != digest
                or result.get("model_id") != task.get("model_id") or kind not in {"local_ocr", "chat_forward"}
                or result.get("execution_kind") != kind or pages[0].get("page_index") != 0
                or pages[0].get("source_sha256") != digest or not isinstance(pages[0].get("text"), str)
                or not isinstance(pages[0].get("regions"), list) or not isinstance(pages[0].get("warnings"), list)):
            raise DbOcrError(_RESULT_INVALID, page=page, task_id=task_id)
        recognized = pages[0]
        return {
            "task_id": task_id,
            "request_id": request_id,
            "source_sha256": digest,
            "kind": kind,
            "text": recognized["text"],
            "regions": recognized["regions"],
            "warnings": recognized["warnings"],
        }

    def _read(self, operation, reference, *, page):
        try:
            return self._workbench.ocr_task(operation, reference)
        except RuntimeError as error:
            raise DbOcrError(_ORIGINAL_UNCONFIRMED, page=page, task_id=reference["task_id"],
                             cause_code=getattr(error, "code", None)) from error
