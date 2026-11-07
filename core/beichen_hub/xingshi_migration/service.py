from __future__ import annotations

import threading
import time
from collections.abc import Callable
from dataclasses import dataclass
from typing import Protocol

from ..contracts import InboundEvent, SubmissionResult
from ..sidecar_protocol import SidecarHostGatewayError
from .request import MigrationTaskRequest, build_migration_request_event, trusted_migration_request


class MigrationIngressBridge(Protocol):
    def submit_connector_event(
        self,
        event: InboundEvent,
        submit_event: Callable[..., SubmissionResult],
    ) -> SubmissionResult: ...


class MigrationTaskRuntime(Protocol):
    def submit_event_with_acceptance(
        self,
        event: InboundEvent,
        on_accepted: Callable[[SubmissionResult], None] | None = None,
    ) -> SubmissionResult: ...


@dataclass(slots=True)
class _Submission:
    request: MigrationTaskRequest
    result: SubmissionResult | None = None
    admitting: bool = True


class MigrationTaskService:
    """One native-registered operation uses one real acceptance-chain run."""

    def __init__(self, bridge: MigrationIngressBridge, runtime: MigrationTaskRuntime) -> None:
        self._bridge = bridge
        self._runtime = runtime
        self._lock = threading.Lock()
        self._submissions: dict[str, _Submission] = {}

    def submit(self, payload: object) -> dict[str, object]:
        try:
            request = MigrationTaskRequest.model_validate(payload)
        except (ValueError, TypeError) as error:
            raise SidecarHostGatewayError("xingshi.migration.request_invalid") from error
        if request.kind != "export":
            raise SidecarHostGatewayError("xingshi.migration.automatic_import_retired")
        now_ms = time.time_ns() // 1_000_000
        if not request.created_at_unix_ms <= now_ms < request.expires_at_unix_ms:
            raise SidecarHostGatewayError("xingshi.migration.operation_expired")
        with self._lock:
            existing = self._submissions.get(request.operation_id)
            if existing is not None:
                if existing.request != request:
                    raise SidecarHostGatewayError("xingshi.migration.request_conflict")
                if existing.result is not None or existing.admitting:
                    return self._receipt(existing, duplicate=True)
            else:
                # Expired cache entries do not authorize replay; native operation
                # state and the runtime's durable event dedup remain authoritative.
                self._submissions = {
                    key: value
                    for key, value in self._submissions.items()
                    if value.request.expires_at_unix_ms > now_ms or value.admitting
                }
                if len(self._submissions) >= 256:
                    raise SidecarHostGatewayError("xingshi.migration.operation_capacity")
                existing = _Submission(request)
                self._submissions[request.operation_id] = existing
            existing.admitting = True

        def admit(
            event: InboundEvent,
            bind_native_authority: Callable[[SubmissionResult], None],
        ) -> SubmissionResult:
            # This validates the whole canonical request and the host-injected
            # scope. It is not itself a grant: AUTH_BIND verifies the registered
            # operation and binds the actual allocated run before queue activation.
            if trusted_migration_request(event) != request:
                raise SidecarHostGatewayError("xingshi.migration.request_scope_mismatch")
            def bind_checked(result: SubmissionResult) -> None:
                if result.event_id != event.event_id or not (result.scheduled or result.duplicate):
                    raise SidecarHostGatewayError("xingshi.migration.run_not_admitted")
                bind_native_authority(result)

            return self._runtime.submit_event_with_acceptance(event, bind_checked)

        try:
            result = self._bridge.submit_connector_event(build_migration_request_event(request), admit)
        except Exception:
            with self._lock:
                existing.admitting = False
            raise
        with self._lock:
            existing.result = result
            existing.admitting = False
            return self._receipt(existing, duplicate=result.duplicate)

    @staticmethod
    def _receipt(submission: _Submission, *, duplicate: bool) -> dict[str, object]:
        result = submission.result
        return {
            "schema_version": 1,
            "operation_id": submission.request.operation_id,
            "request_id": submission.request.request_id,
            "state": "admitting" if result is None else "accepted",
            "run_id": None if result is None else str(result.run_id),
            "duplicate": duplicate,
            "completed": False,
        }
