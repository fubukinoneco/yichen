"""Closed, non-authoritative metadata for the isolated migration handler."""
from __future__ import annotations

import json
import re
import threading
from pathlib import Path


_STAGES = frozenset({
    "controller_dispatch", "runtime_gate", "migration_task_submit",
    "migration_receipt_store", "runtime_response", "runtime_failure_response",
})
_KINDS = frozenset({
    "AttributeError", "AssertionError", "TypeError", "ValueError", "RuntimeError",
    "ValidationError", "PydanticUserError", "SidecarHostGatewayError",
    "SidecarProtocolViolation", "HubRuntimeError", "IntegrityError", "OperationalError", "OSError",
})
_CODE = re.compile(r"[a-z0-9_]+(?:\.[a-z0-9_]+)+")


def fixture_failure_code(error: Exception) -> str:
    code = _protocol_code(error)
    return code if code is not None else "fixture.operation_failed"


def _protocol_code(error: Exception) -> str | None:
    try:
        code = getattr(error, "code", None)
    except Exception:
        return None
    if isinstance(code, str) and len(code) <= 128 and _CODE.fullmatch(code) is not None:
        return code
    return None


class FixtureAdmissionDiagnostics:
    def __init__(self, path: Path) -> None:
        self._path = path
        self._lock = threading.Lock()
        self._stage = "controller_dispatch"
        self._failures: list[dict[str, str | None]] = []

    def enter(self, stage: str) -> None:
        if stage not in _STAGES:
            raise ValueError("fixture diagnostic stage is not fixed")
        with self._lock:
            self._stage = stage

    def record(self, error: Exception, *, boundary: str) -> None:
        if boundary not in {"runtime", "controller"}:
            raise ValueError("fixture diagnostic boundary is not fixed")
        kind = type(error).__name__
        code = _protocol_code(error)
        with self._lock:
            if len(self._failures) < 4:
                self._failures.append({
                    "boundary": boundary, "stage": self._stage,
                    "exception_kind": kind if kind in _KINDS else "Other",
                    "failure_code": code,
                })
            try:
                self._path.write_text(json.dumps(self._failures), encoding="ascii")
            except OSError:
                pass

    def wrap_controller(self, handler, *, operation: str):
        def observed(request, responder, cancelled):
            migration = request.operation == operation
            if migration:
                self.enter("controller_dispatch")
            try:
                return handler(request, responder, cancelled)
            except Exception as error:
                if migration:
                    self.record(error, boundary="controller")
                raise
        return observed
