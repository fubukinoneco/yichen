from __future__ import annotations

import json
import sqlite3
import threading
import time
from typing import Any, Callable, Literal

from pydantic import BaseModel, ConfigDict, Field

from ..sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError

LIBRARY_CAPTURE_OPERATION = "beichen.xingshi.migration.library_capture"
LIBRARY_CHECK_OPERATION = "xingshi.migration.library_capture.check"
LIBRARY_STATUS_OPERATION = "beichen.xingshi.migration.library_capture.status"


def capture_owned_json(application: Any, kind: str) -> tuple[bytes, str]:
    if application is None:
        raise SidecarHostGatewayError("xingshi.migration.source_unavailable")
    if kind == "design_workspace":
        snapshot = application.xingshi_design_workspace.migration_snapshot()
        revision = str(snapshot["revision"])
    elif kind == "persona_static":
        snapshot, revision = application.persona_store.migration_static_snapshot()
    else:
        raise SidecarHostGatewayError("xingshi.migration.source_unavailable")
    raw = json.dumps(
        snapshot, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False
    ).encode("utf-8")
    if len(raw) > 4_194_304:
        raise SidecarHostGatewayError("xingshi.migration.capture_budget_exceeded")
    return raw, revision


class _NativeLibraryCapture(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    operation_id: str = Field(pattern=r"^[0-9a-f]{64}$")
    event_id: str = Field(pattern=r"^evt_[0-9a-f]{32}$")
    run_id: str = Field(min_length=1, max_length=160)
    captured_scope_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    ticket: str = Field(pattern=r"^[0-9a-f]{64}$")
    source_kind: Literal["notebook_sqlite", "m01_journal_sqlite"]
    destination: str = Field(min_length=1, max_length=32_768)
    maximum_bytes: int = Field(ge=1, le=2_147_483_647)
    deadline_seconds: int = Field(ge=1, le=170)


class _NativeLibraryProof(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)
    operation_id: str = Field(pattern=r"^[0-9a-f]{64}$")
    event_id: str = Field(pattern=r"^evt_[0-9a-f]{32}$")
    run_id: str = Field(min_length=1, max_length=160)
    captured_scope_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    ticket: str = Field(pattern=r"^[0-9a-f]{64}$")


class NativeLibraryCaptures:
    """Bounded physical captures under native authority, not a task registry."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._jobs: dict[str, tuple[dict, threading.Event, threading.Thread, dict]] = {}
        self._closed = False
        self._retired: dict[str, float] = {}

    def begin(self, *, application, gateway, request_id, payload) -> dict:
        request = _NativeLibraryCapture.model_validate(payload)
        proof = _NativeLibraryProof.model_validate({key: payload[key]
            for key in _NativeLibraryProof.model_fields}).model_dump()
        # Registration happens only after an exact current native check. The
        # fixed parent route remains registered after this short RPC returns.
        checked = gateway.request(parent_request_id=request_id, operation=LIBRARY_CHECK_OPERATION,
            payload=proof, timeout_seconds=5.0)
        if checked.get("allowed") is not True:
            raise SidecarHostGatewayError("xingshi.migration.scope_changed")
        with self._lock:
            now = time.monotonic()
            self._retired = {ticket: expiry for ticket, expiry in self._retired.items() if expiry > now}
            if self._closed or len(self._jobs) >= 32:
                raise SidecarHostGatewayError("xingshi.migration.capture_busy")
            if request.ticket in self._jobs or request.ticket in self._retired:
                raise SidecarHostGatewayError("xingshi.migration.capture_already_registered")
            if any(job[3]["state"] == "capturing" for job in self._jobs.values()):
                raise SidecarHostGatewayError("xingshi.migration.capture_busy")
            cancelled = threading.Event()
            state: dict = {"state": "capturing"}

            def capture() -> None:
                try:
                    result = capture_native_library(application=application, gateway=gateway,
                        request_id=request_id, payload=request.model_dump(), cancelled=cancelled)
                    terminal = {"state": "captured", "result": result}
                except SidecarHostGatewayError as error:
                    terminal = {"state": "failed", "error_code": error.code}
                except Exception:
                    terminal = {"state": "failed", "error_code": "xingshi.migration.capture_failed"}
                with self._lock:
                    state.clear()
                    state.update(terminal)

            worker = threading.Thread(target=capture, name="xingshi-native-library", daemon=True)
            self._jobs[request.ticket] = (proof, cancelled, worker, state)
            try:
                worker.start()
            except Exception:
                self._jobs.pop(request.ticket)
                raise SidecarHostGatewayError("xingshi.migration.capture_busy")
        return {"accepted": True, "ticket": request.ticket}

    def status(self, payload: dict) -> dict:
        body = dict(payload)
        action = body.pop("action", "read")
        if action not in {"read", "cancel", "release"}:
            raise SidecarHostGatewayError("xingshi.migration.source_invalid")
        proof = _NativeLibraryProof.model_validate(body).model_dump()
        with self._lock:
            job = self._jobs.get(proof["ticket"])
            if job is None or job[0] != proof:
                raise SidecarHostGatewayError("xingshi.migration.capture_unbound")
            if action == "cancel":
                job[1].set()
            result = {"ticket": proof["ticket"], **job[3]}
            if action == "release" and job[3]["state"] != "capturing":
                if len(self._retired) >= 256:
                    raise SidecarHostGatewayError("xingshi.migration.capture_busy")
                self._retired[proof["ticket"]] = time.monotonic() + 3_600
                self._jobs.pop(proof["ticket"])
            return result

    def close(self) -> None:
        with self._lock:
            self._closed = True
            jobs = tuple(self._jobs.values())
            for _, cancelled, _, _ in jobs:
                cancelled.set()
        for _, _, worker, _ in jobs:
            worker.join(timeout=5.0)


def capture_native_library(
    *,
    application: Any,
    gateway: SidecarHostGateway,
    request_id: str,
    payload: dict[str, object],
    cancelled: threading.Event,
    destination_factory: Callable[..., sqlite3.Connection] = sqlite3.connect,
) -> dict[str, object]:
    """Only the fixed native RPC can provide a destination. No capability DTO does.

    Native holds the target entity and all ancestors throughout this call, then
    independently proves every library connection closed before sealing it.
    """
    request = _NativeLibraryCapture.model_validate(payload)
    if application is None:
        raise SidecarHostGatewayError("xingshi.migration.source_unavailable")
    proof = {
        "operation_id": request.operation_id,
        "event_id": request.event_id,
        "run_id": request.run_id,
        "captured_scope_sha256": request.captured_scope_sha256,
        "ticket": request.ticket,
    }
    next_check = 0.0

    def check_scope(force: bool = False) -> None:
        nonlocal next_check
        if cancelled.is_set():
            raise SidecarHostGatewayError("xingshi.migration.capture_cancelled")
        now = time.monotonic()
        if force or now >= next_check:
            result = gateway.request(
                parent_request_id=request_id,
                operation=LIBRARY_CHECK_OPERATION,
                payload=proof,
                timeout_seconds=5.0,
            )
            if result.get("allowed") is not True:
                raise SidecarHostGatewayError("xingshi.migration.scope_changed")
            next_check = now + 0.1

    check_scope(True)
    backup = (
        application.xingshi_graph.notebook_v3_repository.database.online_backup_into
        if request.source_kind == "notebook_sqlite"
        else application.experience_journal.migration_online_backup_into
    )
    # The native target is already created, empty, held and inaccessible to
    # model-selected paths. The source is its actual live connection owner.
    destination = destination_factory(request.destination, timeout=5.0)
    try:
        receipt = backup(
            destination,
            maximum_bytes=request.maximum_bytes,
            deadline_seconds=request.deadline_seconds,
            check_scope=check_scope,
        )
        if destination.execute("PRAGMA quick_check").fetchone() != ("ok",):
            raise SidecarHostGatewayError("xingshi.migration.capture_invalid")
        check_scope(True)
    finally:
        destination.close()
    return {"captured": True, "source_kind": request.source_kind, "receipt": receipt}
