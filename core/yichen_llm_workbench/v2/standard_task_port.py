from __future__ import annotations

import threading
from collections import OrderedDict
from collections.abc import Callable, Mapping
from typing import Any

from pydantic import ValidationError

from .admission import AdmissionController
from .contracts import (
    FinalLedgerRecord,
    TaskCancelDisposition,
    TaskLifecycleState,
    TaskLookupDisposition,
    TaskOriginEnvelope,
    TaskSubmitDisposition,
    TaskSubmitRequest,
    canonical_json_bytes,
    canonical_sha256,
)
from .control_settings import ControlSettingsService
from .lifecycle import LifecycleConflictError, LifecycleController
from .standard_port_contracts import (
    MAX_PUBLIC_RESULT_REFS,
    StandardArtifactProjection,
    StandardPortAuthorizationError,
    StandardPortError,
    StandardPortProtocolError,
    StandardProvenanceProjection,
    StandardTaskCancelRequest,
    StandardTaskCancelResponse,
    StandardTaskDisplaySnapshot,
    StandardTaskGetRequest,
    StandardTaskGetResponse,
    StandardTaskListRequest,
    StandardTaskListResponse,
    StandardTaskRequest,
    StandardTaskResponse,
    StandardTaskCallerGrant,
    StandardTaskSubmitRequest,
    StandardTaskSubmitResponse,
    StandardTaskSummary,
    StandardTaskTerminalReportAckRequest,
    StandardTaskTerminalReportAckResponse,
    StandardTaskTerminalReportPullRequest,
    StandardTaskTerminalReportPullResponse,
    StandardTerminalErrorProjection,
)
from .standard_task_refs import (
    final_public_task_ref as _final_public_task_ref,
    public_task_ref as _public_task_ref,
)
from .store.final_records import FinalLedgerConflictError, FinalLedgerStore
from .store.projections import TaskProjection
from .store.store import LedgerConflictError, TaskExecutionStore
from .terminal_reports import (
    derive_terminal_report,
    terminal_report_recipient_scope_sha256,
)


_TASK_REQUEST_TYPES = {
    "llm.task.submit": StandardTaskSubmitRequest,
    "llm.task.get": StandardTaskGetRequest,
    "llm.task.list": StandardTaskListRequest,
    "llm.task.cancel": StandardTaskCancelRequest,
    "llm.task.terminal-report.pull": StandardTaskTerminalReportPullRequest,
    "llm.task.terminal-report.ack": StandardTaskTerminalReportAckRequest,
}

_MAX_TASK_RESOLUTION_HINTS = 4096
_HINT_NOT_VISIBLE = object()


class _StandardTaskResolutionHints:
    """Bounded process-local public-ref locators; never authority or state."""

    __slots__ = ("_entries", "_limit", "_lock")

    def __init__(self, *, limit: int = _MAX_TASK_RESOLUTION_HINTS) -> None:
        if type(limit) is not int or limit < 1:
            raise ValueError("Task resolution hint limit must be positive")
        self._entries: OrderedDict[str, str] = OrderedDict()
        self._limit = limit
        self._lock = threading.Lock()

    def execution_id_for(self, execution_ref: str) -> str | None:
        with self._lock:
            execution_id = self._entries.get(execution_ref)
            if execution_id is not None:
                self._entries.move_to_end(execution_ref)
            return execution_id

    def remember(self, execution_ref: str, execution_id: str) -> None:
        if (
            type(execution_ref) is not str
            or not execution_ref
            or type(execution_id) is not str
            or not execution_id
        ):
            raise ValueError("Task resolution hint identity is invalid")
        with self._lock:
            self._entries[execution_ref] = execution_id
            self._entries.move_to_end(execution_ref)
            while len(self._entries) > self._limit:
                self._entries.popitem(last=False)

    def forget(self, execution_ref: str, execution_id: str) -> None:
        with self._lock:
            if self._entries.get(execution_ref) == execution_id:
                self._entries.pop(execution_ref, None)


def _public_error(code: str, message: str, *, retryable: bool = False) -> StandardPortError:
    return StandardPortError(code=code, message=message, retryable=retryable)


def _protocol_failure(message: str) -> StandardPortProtocolError:
    return StandardPortProtocolError(
        _public_error("task_port_request_invalid", message)
    )


def _authorization_failure(message: str) -> StandardPortAuthorizationError:
    return StandardPortAuthorizationError(
        _public_error("task_port_unauthorized", message)
    )


def parse_standard_task_request(payload: Mapping[str, Any]) -> StandardTaskRequest:
    if not isinstance(payload, Mapping):
        raise _protocol_failure("Task-port request must be a JSON object.")
    operation = payload.get("operation")
    model = _TASK_REQUEST_TYPES.get(operation) if isinstance(operation, str) else None
    if model is None:
        raise _protocol_failure("Task-port operation is not recognized.")
    try:
        return model.model_validate_json(canonical_json_bytes(dict(payload)))
    except (TypeError, ValueError, ValidationError) as error:
        raise _protocol_failure(
            "Task-port request failed strict contract validation."
        ) from error


def _scope_digest(caller: StandardTaskCallerGrant) -> str:
    return canonical_sha256(
        {
            "kind": "workbench-standard-task-list-scope.v1",
            "owner_namespace": caller.origin.owner.owner_namespace,
            "owner_id": caller.origin.owner.owner_id,
            "origin_kind": caller.origin.origin_kind.value,
            "caller_ref": caller.origin.caller_ref,
            "task_port_refs": list(caller.allowed_task_port_refs),
        }
    )


def _cursor(caller: StandardTaskCallerGrant, execution_ref: str) -> str:
    return f"cursor:{_scope_digest(caller)}:{execution_ref.removeprefix('task:')}"


def _cursor_start(
    request: StandardTaskListRequest,
    caller: StandardTaskCallerGrant,
    tasks: tuple[StandardTaskSummary, ...],
) -> int:
    if request.cursor is None:
        return 0
    _prefix, scope_sha256, task_sha256 = request.cursor.split(":", maxsplit=2)
    if scope_sha256 != _scope_digest(caller):
        raise _protocol_failure("Task-list cursor does not belong to this caller scope.")
    expected_ref = f"task:{task_sha256}"
    for index, task in enumerate(tasks):
        if task.execution_ref == expected_ref:
            return index + 1
    raise _protocol_failure("Task-list cursor no longer identifies a visible task.")


class StandardTaskPortService:
    """Scope-filtered projection over the one canonical Workbench kernel."""

    __slots__ = (
        "_admission",
        "_clock",
        "_control_settings",
        "_final_store",
        "_lifecycle",
        "_resolution_hints",
        "_task_store",
    )

    def __init__(
        self,
        *,
        admission: AdmissionController,
        task_store: TaskExecutionStore,
        final_store: FinalLedgerStore,
        lifecycle: LifecycleController,
        control_settings: ControlSettingsService,
        clock: Callable[[], int],
        resolution_hints: _StandardTaskResolutionHints | None = None,
    ) -> None:
        self._admission = admission
        self._task_store = task_store
        self._final_store = final_store
        self._lifecycle = lifecycle
        self._control_settings = control_settings
        self._clock = clock
        self._resolution_hints = (
            resolution_hints
            if resolution_hints is not None
            else _StandardTaskResolutionHints()
        )

    def dispatch(
        self,
        payload: Mapping[str, Any],
        *,
        caller: StandardTaskCallerGrant,
    ) -> StandardTaskResponse:
        if type(caller) is not StandardTaskCallerGrant:
            raise _authorization_failure(
                "Task-port caller context was not issued by a trusted adapter."
            )
        trusted_origin = self._admission.authenticate_origin(caller.origin)
        request = parse_standard_task_request(payload)
        if isinstance(request, StandardTaskSubmitRequest):
            return self._submit(request, caller=caller, origin=trusted_origin)
        if isinstance(request, StandardTaskGetRequest):
            return self._get(request, caller=caller, origin=trusted_origin)
        if isinstance(request, StandardTaskListRequest):
            return self._list(request, caller=caller, origin=trusted_origin)
        if isinstance(request, StandardTaskCancelRequest):
            return self._cancel(request, caller=caller, origin=trusted_origin)
        if isinstance(request, StandardTaskTerminalReportPullRequest):
            return self._pull_terminal_reports(
                request,
                caller=caller,
                origin=trusted_origin,
            )
        if isinstance(request, StandardTaskTerminalReportAckRequest):
            return self._ack_terminal_report(
                request,
                caller=caller,
                origin=trusted_origin,
            )
        raise _protocol_failure("Task-port request type is not supported.")

    def _require_task_port(
        self,
        task_port_ref: str,
        caller: StandardTaskCallerGrant,
    ) -> None:
        if task_port_ref not in caller.allowed_task_port_refs:
            raise _authorization_failure(
                "Caller is not entitled to the requested registered Task port."
            )

    def _display_locale(self):
        return self._control_settings.snapshot().settings.agent_name_display_locale

    @staticmethod
    def _display(name_snapshot, title_snapshot, locale) -> StandardTaskDisplaySnapshot:
        return StandardTaskDisplaySnapshot(
            display_locale=locale,
            display_name=name_snapshot.display_name(locale),
            display_title=title_snapshot.render(name_snapshot, locale),
        )

    @staticmethod
    def _scope_matches_active(
        projection: TaskProjection,
        *,
        origin: TaskOriginEnvelope,
        allowed_task_port_refs: tuple[str, ...],
    ) -> bool:
        task = projection.task_execution
        return bool(
            task is not None
            and task.owner == origin.owner
            and task.origin.origin_kind is origin.origin_kind
            and task.origin.caller_ref == origin.caller_ref
            and task.task_port_ref in allowed_task_port_refs
        )

    @staticmethod
    def _scope_matches_final(
        record: FinalLedgerRecord,
        *,
        origin: TaskOriginEnvelope,
        allowed_task_port_refs: tuple[str, ...],
    ) -> bool:
        return bool(
            record.owner == origin.owner
            and record.origin_kind is origin.origin_kind
            and record.caller_ref == origin.caller_ref
            and record.task_port_ref in allowed_task_port_refs
        )

    def _submit(
        self,
        request: StandardTaskSubmitRequest,
        *,
        caller: StandardTaskCallerGrant,
        origin: TaskOriginEnvelope,
    ) -> StandardTaskSubmitResponse:
        self._require_task_port(request.task_port_ref, caller)
        internal_request = TaskSubmitRequest(
            schema_version=request.schema_version,
            operation=request.operation,
            caller_idempotency_key=request.caller_idempotency_key,
            external_task_ref=request.external_task_ref,
            task_port_ref=request.task_port_ref,
            goal=request.goal,
            acceptance_contract=request.acceptance_contract,
            context=dict(request.context),
            task_files=request.task_files,
            asset_bindings=request.asset_bindings,
            business_input=dict(request.business_input),
        )
        result = self._admission.submit(internal_request, origin=origin)
        if result.disposition is TaskSubmitDisposition.ADMITTED:
            assert result.execution_id is not None
            assert result.main_name_snapshot is not None
            assert result.title_snapshot is not None
            execution_ref = _public_task_ref(
                origin=origin,
                task_port_ref=result.task_port_ref,
                execution_id=result.execution_id,
            )
            self._resolution_hints.remember(execution_ref, result.execution_id)
            return StandardTaskSubmitResponse(
                caller_idempotency_key=result.caller_idempotency_key,
                task_port_ref=result.task_port_ref,
                disposition=result.disposition,
                admitted=True,
                retryable=False,
                retry_after_unix_ms=None,
                execution_ref=execution_ref,
                lifecycle_state=TaskLifecycleState.QUEUED,
                display=self._display(
                    result.main_name_snapshot,
                    result.title_snapshot,
                    self._display_locale(),
                ),
                error=None,
            )
        assert result.error is not None
        return StandardTaskSubmitResponse(
            caller_idempotency_key=result.caller_idempotency_key,
            task_port_ref=result.task_port_ref,
            disposition=result.disposition,
            admitted=False,
            retryable=result.retryable,
            retry_after_unix_ms=result.retry_after_unix_ms,
            execution_ref=None,
            lifecycle_state=None,
            display=None,
            error=StandardPortError.from_internal(result.error),
        )

    def _visible_internal_records(
        self,
        *,
        caller: StandardTaskCallerGrant,
        origin: TaskOriginEnvelope,
    ) -> tuple[
        tuple[TaskProjection, ...],
        tuple[FinalLedgerRecord, ...],
    ]:
        final_records = self._visible_final_records(caller=caller, origin=origin)
        final_ids = {record.task_execution_id for record in final_records}
        active: list[TaskProjection] = []
        for execution_id in self._task_store.list_live_execution_ids():
            if execution_id in final_ids:
                continue
            projection, _inbox = self._task_store.read_projections(execution_id)
            if self._scope_matches_active(
                projection,
                origin=origin,
                allowed_task_port_refs=caller.allowed_task_port_refs,
            ):
                active.append(projection)
                task = projection.task_execution
                assert task is not None
                self._resolution_hints.remember(
                    _public_task_ref(
                        origin=task.origin,
                        task_port_ref=task.task_port_ref,
                        execution_id=task.execution_id,
                    ),
                    task.execution_id,
                )
        return tuple(active), final_records

    def _visible_final_records(
        self,
        *,
        caller: StandardTaskCallerGrant,
        origin: TaskOriginEnvelope,
    ) -> tuple[FinalLedgerRecord, ...]:
        final_records = tuple(
            record
            for record in self._final_store.list_records()
            if self._scope_matches_final(
                record,
                origin=origin,
                allowed_task_port_refs=caller.allowed_task_port_refs,
            )
        )
        for record in final_records:
            self._resolution_hints.remember(
                _final_public_task_ref(record),
                record.task_execution_id,
            )
        return final_records

    def _resolve_from_hint(
        self,
        execution_ref: str,
        execution_id: str,
        *,
        caller: StandardTaskCallerGrant,
        origin: TaskOriginEnvelope,
    ) -> tuple[str, TaskProjection | FinalLedgerRecord] | object | None:
        final_record = self._final_store.load_record(execution_id)
        if final_record is not None:
            if (
                final_record.task_execution_id != execution_id
                or _final_public_task_ref(final_record) != execution_ref
            ):
                self._resolution_hints.forget(execution_ref, execution_id)
                return None
            if not self._scope_matches_final(
                final_record,
                origin=origin,
                allowed_task_port_refs=caller.allowed_task_port_refs,
            ):
                return _HINT_NOT_VISIBLE
            return "final", final_record

        if not self._task_store.has_live_task(execution_id):
            self._resolution_hints.forget(execution_ref, execution_id)
            return None
        try:
            projection, _inbox = self._task_store.read_projections(execution_id)
        except LedgerConflictError:
            # Final publication may race the live Task cleanup. Only a proven
            # final record or proven live absence converts that race to a miss.
            final_record = self._final_store.load_record(execution_id)
            if final_record is not None:
                if (
                    final_record.task_execution_id != execution_id
                    or _final_public_task_ref(final_record) != execution_ref
                ):
                    self._resolution_hints.forget(execution_ref, execution_id)
                    return None
                if not self._scope_matches_final(
                    final_record,
                    origin=origin,
                    allowed_task_port_refs=caller.allowed_task_port_refs,
                ):
                    return _HINT_NOT_VISIBLE
                return "final", final_record
            if self._task_store.has_live_task(execution_id):
                raise
            self._resolution_hints.forget(execution_ref, execution_id)
            return None

        # Prefer a FinalLedger record that was published during the live read.
        final_record = self._final_store.load_record(execution_id)
        if final_record is not None:
            if (
                final_record.task_execution_id != execution_id
                or _final_public_task_ref(final_record) != execution_ref
            ):
                self._resolution_hints.forget(execution_ref, execution_id)
                return None
            if not self._scope_matches_final(
                final_record,
                origin=origin,
                allowed_task_port_refs=caller.allowed_task_port_refs,
            ):
                return _HINT_NOT_VISIBLE
            return "final", final_record

        task = projection.task_execution
        if task is None or task.execution_id != execution_id:
            self._resolution_hints.forget(execution_ref, execution_id)
            return None
        if (
            _public_task_ref(
                origin=task.origin,
                task_port_ref=task.task_port_ref,
                execution_id=task.execution_id,
            )
            != execution_ref
        ):
            self._resolution_hints.forget(execution_ref, execution_id)
            return None
        if not self._scope_matches_active(
            projection,
            origin=origin,
            allowed_task_port_refs=caller.allowed_task_port_refs,
        ):
            return _HINT_NOT_VISIBLE
        return "active", projection

    def _resolve(
        self,
        execution_ref: str,
        *,
        caller: StandardTaskCallerGrant,
        origin: TaskOriginEnvelope,
    ) -> tuple[str, TaskProjection | FinalLedgerRecord] | None:
        hinted_execution_id = self._resolution_hints.execution_id_for(execution_ref)
        if hinted_execution_id is not None:
            hinted = self._resolve_from_hint(
                execution_ref,
                hinted_execution_id,
                caller=caller,
                origin=origin,
            )
            if hinted is _HINT_NOT_VISIBLE:
                return None
            if hinted is not None:
                assert isinstance(hinted, tuple)
                return hinted
        active, final = self._visible_internal_records(caller=caller, origin=origin)
        for record in final:
            if _final_public_task_ref(record) == execution_ref:
                return "final", record
        for projection in active:
            task = projection.task_execution
            assert task is not None
            if (
                _public_task_ref(
                    origin=task.origin,
                    task_port_ref=task.task_port_ref,
                    execution_id=task.execution_id,
                )
                == execution_ref
            ):
                return "active", projection
        return None

    @classmethod
    def project_active_summary(cls, projection: TaskProjection, locale) -> StandardTaskSummary:
        task = projection.task_execution
        main = projection.main_agent
        if task is None or main is None:
            raise RuntimeError("canonical active task projection is incomplete")
        lifecycle_state = task.lifecycle_state
        if lifecycle_state is TaskLifecycleState.TERMINAL:
            # The durable terminal transition precedes FinalLedger publication.
            # Keep callers polling a nonterminal view until that record exists.
            lifecycle_state = TaskLifecycleState.FINALIZING
        return StandardTaskSummary(
            execution_ref=_public_task_ref(
                origin=task.origin,
                task_port_ref=task.task_port_ref,
                execution_id=task.execution_id,
            ),
            task_port_ref=task.task_port_ref,
            lifecycle_state=lifecycle_state,
            phase=task.phase,
            terminal_disposition=None,
            display=cls._display(
                main.name_lease.name_snapshot,
                main.title_snapshot,
                locale,
            ),
            created_at_unix_ms=task.created_at_unix_ms,
            updated_at_unix_ms=task.updated_at_unix_ms,
            finalized_at_unix_ms=None,
        )

    @staticmethod
    def _bounded(values: tuple[Any, ...]) -> tuple[tuple[Any, ...], int, bool]:
        visible = values[:MAX_PUBLIC_RESULT_REFS]
        return visible, len(values), len(values) > len(visible)

    @classmethod
    def project_final_summary(cls, record: FinalLedgerRecord, locale) -> StandardTaskSummary:
        execution_ref = _final_public_task_ref(record)
        artifacts = tuple(
            StandardArtifactProjection(
                artifact_ref="artifact:"
                + canonical_sha256(
                    {
                        "kind": "workbench-standard-artifact-ref.v1",
                        "execution_ref": execution_ref,
                        "internal_ref": item.artifact_ref,
                        "sha256": item.sha256,
                    }
                ),
                sha256=item.sha256,
                media_type=item.media_type,
                size_bytes=item.size_bytes,
            )
            for item in record.artifacts
        )
        provenance = tuple(
            StandardProvenanceProjection(
                provenance_ref="provenance:"
                + canonical_sha256(
                    {
                        "kind": "workbench-standard-provenance-ref.v1",
                        "execution_ref": execution_ref,
                        "internal_ref": item.provenance_ref,
                        "content_sha256": item.content_sha256,
                    }
                ),
                source_kind=item.source_kind.value,
                content_sha256=item.content_sha256,
                acquired_at_unix_ms=item.acquired_at_unix_ms,
            )
            for item in record.evidence
        )
        errors = tuple(
            StandardTerminalErrorProjection(
                code=item.code,
                sanitized_summary=item.sanitized_summary,
                retryable=item.retryable,
            )
            for item in record.errors
        )
        public_artifacts, artifact_count, artifacts_truncated = cls._bounded(artifacts)
        public_provenance, provenance_count, provenance_truncated = cls._bounded(
            provenance
        )
        public_errors, error_count, errors_truncated = cls._bounded(errors)
        return StandardTaskSummary(
            execution_ref=execution_ref,
            task_port_ref=record.task_port_ref,
            lifecycle_state=TaskLifecycleState.TERMINAL,
            phase=None,
            terminal_disposition=record.terminal_disposition,
            display=cls._display(
                record.main_agent.name_snapshot,
                record.main_agent.title_snapshot,
                locale,
            ),
            created_at_unix_ms=record.created_at_unix_ms,
            updated_at_unix_ms=record.finalized_at_unix_ms,
            finalized_at_unix_ms=record.finalized_at_unix_ms,
            artifacts=public_artifacts,
            artifact_count=artifact_count,
            artifacts_truncated=artifacts_truncated,
            provenance=public_provenance,
            provenance_count=provenance_count,
            provenance_truncated=provenance_truncated,
            errors=public_errors,
            error_count=error_count,
            errors_truncated=errors_truncated,
        )

    def _get(
        self,
        request: StandardTaskGetRequest,
        *,
        caller: StandardTaskCallerGrant,
        origin: TaskOriginEnvelope,
    ) -> StandardTaskGetResponse:
        resolved = self._resolve(
            request.execution_ref,
            caller=caller,
            origin=origin,
        )
        if resolved is None:
            return StandardTaskGetResponse(
                execution_ref=request.execution_ref,
                disposition=TaskLookupDisposition.NOT_FOUND,
                task=None,
                error=_public_error(
                    "task_not_found",
                    "No task is visible in the authenticated caller scope.",
                ),
            )
        kind, value = resolved
        locale = self._display_locale()
        if kind == "final":
            assert isinstance(value, FinalLedgerRecord)
            return StandardTaskGetResponse(
                execution_ref=request.execution_ref,
                disposition=TaskLookupDisposition.FINAL,
                task=self.project_final_summary(value, locale),
                error=None,
            )
        assert isinstance(value, TaskProjection)
        return StandardTaskGetResponse(
            execution_ref=request.execution_ref,
            disposition=TaskLookupDisposition.ACTIVE,
            task=self.project_active_summary(value, locale),
            error=None,
        )

    def _list(
        self,
        request: StandardTaskListRequest,
        *,
        caller: StandardTaskCallerGrant,
        origin: TaskOriginEnvelope,
    ) -> StandardTaskListResponse:
        active, final = self._visible_internal_records(caller=caller, origin=origin)
        locale = self._display_locale()
        projected = tuple(
            [self.project_active_summary(item, locale) for item in active]
            + [self.project_final_summary(item, locale) for item in final]
        )
        filtered = tuple(
            item
            for item in projected
            if (
                not request.lifecycle_states
                or item.lifecycle_state in request.lifecycle_states
            )
            and (
                not request.terminal_dispositions
                or item.terminal_disposition in request.terminal_dispositions
            )
        )
        ordered = tuple(
            sorted(
                filtered,
                key=lambda item: (item.created_at_unix_ms, item.execution_ref),
                reverse=True,
            )
        )
        start = _cursor_start(request, caller, ordered)
        page = ordered[start : start + request.limit]
        has_more = start + len(page) < len(ordered)
        return StandardTaskListResponse(
            tasks=page,
            next_cursor=(
                _cursor(caller, page[-1].execution_ref)
                if has_more and page
                else None
            ),
        )

    def _cancel(
        self,
        request: StandardTaskCancelRequest,
        *,
        caller: StandardTaskCallerGrant,
        origin: TaskOriginEnvelope,
    ) -> StandardTaskCancelResponse:
        resolved = self._resolve(
            request.execution_ref,
            caller=caller,
            origin=origin,
        )
        if resolved is None:
            return StandardTaskCancelResponse(
                caller_idempotency_key=request.caller_idempotency_key,
                execution_ref=request.execution_ref,
                disposition=TaskCancelDisposition.NOT_FOUND,
                lifecycle_state=None,
                error=_public_error(
                    "task_not_found",
                    "No task is visible in the authenticated caller scope.",
                ),
            )
        kind, value = resolved
        if kind == "final":
            return StandardTaskCancelResponse(
                caller_idempotency_key=request.caller_idempotency_key,
                execution_ref=request.execution_ref,
                disposition=TaskCancelDisposition.ALREADY_TERMINAL,
                lifecycle_state=TaskLifecycleState.TERMINAL,
                error=None,
            )
        assert isinstance(value, TaskProjection)
        task = value.task_execution
        if task is None:
            raise RuntimeError("canonical active task projection is incomplete")
        if task.lifecycle_state is TaskLifecycleState.TERMINAL:
            return StandardTaskCancelResponse(
                caller_idempotency_key=request.caller_idempotency_key,
                execution_ref=request.execution_ref,
                disposition=TaskCancelDisposition.ALREADY_TERMINAL,
                lifecycle_state=TaskLifecycleState.TERMINAL,
                error=None,
            )
        if task.lifecycle_state is TaskLifecycleState.CANCELLING:
            return StandardTaskCancelResponse(
                caller_idempotency_key=request.caller_idempotency_key,
                execution_ref=request.execution_ref,
                disposition=TaskCancelDisposition.ALREADY_CANCELLING,
                lifecycle_state=task.lifecycle_state,
                error=None,
            )
        at = max(int(self._clock()), task.updated_at_unix_ms)
        command_id = "task-port-cancel:" + canonical_sha256(
            {
                "owner_namespace": origin.owner.owner_namespace,
                "owner_id": origin.owner.owner_id,
                "origin_kind": origin.origin_kind.value,
                "caller_ref": origin.caller_ref,
                "task_port_ref": task.task_port_ref,
                "execution_id": task.execution_id,
                "caller_idempotency_key": request.caller_idempotency_key,
            }
        )
        try:
            cancelled = self._lifecycle.request_cancel(
                task.execution_id,
                command_id=command_id,
                reason=request.reason,
                requested_by=(
                    f"task-port:{origin.origin_kind.value}:"
                    f"{origin.owner.owner_id}:{origin.caller_ref}"
                ),
                occurred_at_unix_ms=at,
            )
        except LifecycleConflictError:
            refreshed = self._resolve(
                request.execution_ref,
                caller=caller,
                origin=origin,
            )
            if refreshed is not None:
                refreshed_kind, refreshed_value = refreshed
                if refreshed_kind == "final":
                    return StandardTaskCancelResponse(
                        caller_idempotency_key=request.caller_idempotency_key,
                        execution_ref=request.execution_ref,
                        disposition=TaskCancelDisposition.ALREADY_TERMINAL,
                        lifecycle_state=TaskLifecycleState.TERMINAL,
                        error=None,
                    )
                assert isinstance(refreshed_value, TaskProjection)
                refreshed_task = refreshed_value.task_execution
                if (
                    refreshed_task is not None
                    and refreshed_task.lifecycle_state is TaskLifecycleState.TERMINAL
                ):
                    return StandardTaskCancelResponse(
                        caller_idempotency_key=request.caller_idempotency_key,
                        execution_ref=request.execution_ref,
                        disposition=TaskCancelDisposition.ALREADY_TERMINAL,
                        lifecycle_state=TaskLifecycleState.TERMINAL,
                        error=None,
                    )
            raise
        return StandardTaskCancelResponse(
            caller_idempotency_key=request.caller_idempotency_key,
            execution_ref=request.execution_ref,
            disposition=TaskCancelDisposition.CANCELLING,
            lifecycle_state=cancelled.task_execution.lifecycle_state,
            error=None,
        )

    def _pull_terminal_reports(
        self,
        request: StandardTaskTerminalReportPullRequest,
        *,
        caller: StandardTaskCallerGrant,
        origin: TaskOriginEnvelope,
    ) -> StandardTaskTerminalReportPullResponse:
        if request.execution_ref is not None:
            resolved = self._resolve(
                request.execution_ref,
                caller=caller,
                origin=origin,
            )
            final_records = (
                (resolved[1],)
                if resolved is not None and resolved[0] == "final"
                else ()
            )
        else:
            final_records = self._visible_final_records(
                caller=caller,
                origin=origin,
            )
        pending = []
        for record in final_records:
            if self._final_store.terminal_reports.is_settled(record):
                continue
            report = derive_terminal_report(record)
            self._resolution_hints.remember(report.report_ref, record.task_execution_id)
            pending.append(report)
        reports = tuple(
            sorted(
                pending,
                key=lambda item: (item.finalized_at_unix_ms, item.report_ref),
            )
        )
        return StandardTaskTerminalReportPullResponse(
            reports=reports[: request.limit],
        )

    def _ack_terminal_report(
        self,
        request: StandardTaskTerminalReportAckRequest,
        *,
        caller: StandardTaskCallerGrant,
        origin: TaskOriginEnvelope,
    ) -> StandardTaskTerminalReportAckResponse:
        matched_record: FinalLedgerRecord | None = None
        hinted_execution_id = self._resolution_hints.execution_id_for(
            request.report_ref
        )
        if hinted_execution_id is not None:
            hinted = self._final_store.load_record(hinted_execution_id)
            if (
                hinted is None
                or derive_terminal_report(hinted).report_ref != request.report_ref
            ):
                self._resolution_hints.forget(
                    request.report_ref,
                    hinted_execution_id,
                )
            elif self._scope_matches_final(
                hinted,
                origin=origin,
                allowed_task_port_refs=caller.allowed_task_port_refs,
            ):
                matched_record = hinted
            else:
                return self._terminal_report_not_found(request)
        final_records = (
            ()
            if matched_record is not None
            else self._visible_final_records(caller=caller, origin=origin)
        )
        for record in final_records:
            report = derive_terminal_report(record)
            if report.report_ref == request.report_ref:
                matched_record = record
                break
        if matched_record is None:
            return self._terminal_report_not_found(request)
        try:
            report = derive_terminal_report(matched_record)
            receipt = self._final_store.terminal_reports.acknowledge(
                matched_record,
                report_sha256=report.report_sha256,
                recipient_scope_sha256=terminal_report_recipient_scope_sha256(
                    matched_record
                ),
                disposition=request.disposition,
                reason=request.reason,
                caller_idempotency_key=request.caller_idempotency_key,
                acknowledged_at_unix_ms=max(
                    int(self._clock()),
                    matched_record.finalized_at_unix_ms,
                ),
            )
        except FinalLedgerConflictError:
            # Corruption and availability failures deliberately escape; only an
            # expected immutable-receipt conflict is a public ACK denial.
            return StandardTaskTerminalReportAckResponse(
                caller_idempotency_key=request.caller_idempotency_key,
                report_ref=request.report_ref,
                disposition=request.disposition,
                acknowledged=False,
                acknowledged_at_unix_ms=None,
                error=_public_error(
                    "terminal_report_ack_conflict",
                    "The terminal report acknowledgement could not be accepted.",
                ),
            )
        return StandardTaskTerminalReportAckResponse(
            caller_idempotency_key=request.caller_idempotency_key,
            report_ref=receipt.report_ref,
            disposition=receipt.disposition,
            acknowledged=True,
            acknowledged_at_unix_ms=receipt.acknowledged_at_unix_ms,
            error=None,
        )

    @staticmethod
    def _terminal_report_not_found(
        request: StandardTaskTerminalReportAckRequest,
    ) -> StandardTaskTerminalReportAckResponse:
        return StandardTaskTerminalReportAckResponse(
            caller_idempotency_key=request.caller_idempotency_key,
            report_ref=request.report_ref,
            disposition=request.disposition,
            acknowledged=False,
            acknowledged_at_unix_ms=None,
            error=_public_error(
                "terminal_report_not_found",
                "No terminal report is visible in the authenticated caller scope.",
            ),
        )


def dispatch_standard_task_request(
    payload: Mapping[str, Any],
    *,
    caller: StandardTaskCallerGrant,
    admission: AdmissionController,
    task_store: TaskExecutionStore,
    final_store: FinalLedgerStore,
    lifecycle: LifecycleController,
    control_settings: ControlSettingsService,
    clock: Callable[[], int],
    resolution_hints: _StandardTaskResolutionHints | None = None,
) -> StandardTaskResponse:
    return StandardTaskPortService(
        admission=admission,
        task_store=task_store,
        final_store=final_store,
        lifecycle=lifecycle,
        control_settings=control_settings,
        clock=clock,
        resolution_hints=resolution_hints,
    ).dispatch(payload, caller=caller)


__all__ = [
    "StandardTaskPortService",
    "dispatch_standard_task_request",
    "parse_standard_task_request",
]
