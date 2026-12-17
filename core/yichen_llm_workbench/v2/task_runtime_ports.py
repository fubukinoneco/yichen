"""Public task/control DTOs projected from current owners and business history.

Historical sessions are passive terminal records supplied by the history port;
they are never admitted into the current registry or used for physical dispatch.
"""
from __future__ import annotations

from datetime import datetime, timezone
import json
import threading
from typing import NamedTuple

from . import standard_port_contracts as p
from .artifacts import _model_safe_json_value, sanitize_projection_text
from .contracts import TaskLifecycleState, TaskLookupDisposition, TaskCancelDisposition, TaskSubmitDisposition, canonical_sha256, canonical_json_bytes
from .standard_task_port import parse_standard_task_request, _cursor, _cursor_start
from .standard_task_refs import public_task_ref
from .terminal_reports import TerminalReport, TerminalReportArtifact, TerminalReportError
from .business_journal import JournalError


def _ms(value):
    if not isinstance(value, datetime) or value.tzinfo is None:
        raise TypeError("Current task times must be timezone-aware datetimes")
    return int(value.timestamp() * 1000)


def _error(code, message):
    return p.StandardPortError(code=code, message=message, retryable=False)


def _unauthorized():
    return p.StandardPortAuthorizationError(_error("task_port_unauthorized", "Caller lacks the required task scope."))


class _ListCandidate(NamedTuple):
    execution_ref: str
    created_at_unix_ms: int
    session: object


class CurrentTaskPortService:
    def __init__(self, *, coordinator, authenticate_origin, history_port=None, clock=None):
        self.coordinator, self.authenticate_origin = coordinator, authenticate_origin
        self.history_port = history_port
        self.clock = clock or (lambda: datetime.now(timezone.utc))
        self._cancel_commands = {}
        self._local_projection_controls = {}
        self._lock = threading.RLock()

    def sessions(self):
        current = tuple(self.coordinator.sessions())
        known = {session.spec.execution_id for session in current}
        history = () if self.history_port is None else tuple(self.history_port.sessions())
        if any(item.lifecycle is not TaskLifecycleState.TERMINAL for item in history):
            raise ValueError("Historical task views must be non-executable terminal records")
        return current + tuple(item for item in history if item.spec.execution_id not in known)

    @staticmethod
    def execution_ref(session):
        spec = session.spec
        return public_task_ref(origin=spec.caller.origin, task_port_ref=spec.request.task_port_ref, execution_id=spec.execution_id)

    @staticmethod
    def visible(session, caller):
        origin, requested = session.spec.caller.origin, caller.origin
        return (origin.owner == requested.owner and origin.origin_kind is requested.origin_kind
                and origin.caller_ref == requested.caller_ref
                and session.spec.request.task_port_ref in caller.allowed_task_port_refs
                and session.spec.parent_execution_id is None)

    def resolve(self, execution_ref, caller):
        return next((item for item in self.sessions() if self.visible(item, caller) and self.execution_ref(item) == execution_ref), None)

    def summary(self, session):
        ref = self.execution_ref(session)
        artifacts = tuple(p.StandardArtifactProjection(
            artifact_ref="artifact:" + canonical_sha256({"kind": "workbench-standard-artifact-ref.v1", "execution_ref": ref, "internal_ref": item.artifact_ref, "sha256": item.sha256}),
            sha256=item.sha256, media_type=item.media_type, size_bytes=item.size_bytes,
        ) for item in session.artifacts)
        errors = tuple(p.StandardTerminalErrorProjection(code=item.code, sanitized_summary=item.sanitized_summary, retryable=item.retryable) for item in session.errors)
        evidence = tuple(getattr(session, "evidence", ()))
        provenance = tuple(p.StandardProvenanceProjection(
            provenance_ref="provenance:" + canonical_sha256({"kind": "workbench-standard-provenance-ref.v1", "execution_ref": ref, "internal_ref": item.provenance_ref, "content_sha256": item.content_sha256}),
            source_kind=item.source_kind.value, content_sha256=item.content_sha256, acquired_at_unix_ms=item.acquired_at_unix_ms,
        ) for item in evidence)
        maximum = p.MAX_PUBLIC_RESULT_REFS
        return p.StandardTaskSummary(
            execution_ref=ref, task_port_ref=session.spec.request.task_port_ref,
            lifecycle_state=session.lifecycle, phase=session.phase,
            terminal_disposition=session.terminal_disposition, display=session.spec.display,
            created_at_unix_ms=_ms(session.created_at), updated_at_unix_ms=_ms(session.updated_at),
            finalized_at_unix_ms=None if session.finalized_at is None else _ms(session.finalized_at),
            artifacts=artifacts[:maximum], artifact_count=len(artifacts), artifacts_truncated=len(artifacts) > maximum,
            errors=errors[:maximum], error_count=len(errors), errors_truncated=len(errors) > maximum,
            provenance=provenance[:maximum], provenance_count=len(provenance), provenance_truncated=len(provenance) > maximum,
        )

    @staticmethod
    def report(session):
        if session.lifecycle is not TaskLifecycleState.TERMINAL:
            return None
        if session.report is not None:
            return session.report
        # This is the digest of the actual terminal business record, not a
        # manufactured FinalLedger transaction or an execution permission.
        digest = session.terminal_business_sha256
        if digest is None:
            return None
        ref = CurrentTaskPortService.execution_ref(session)
        artifacts = tuple(TerminalReportArtifact(
            artifact_ref="artifact:" + canonical_sha256({"kind": "workbench-standard-artifact-ref.v1", "execution_ref": ref, "internal_ref": item.artifact_ref, "sha256": item.sha256}),
            sha256=item.sha256, media_type=item.media_type, size_bytes=item.size_bytes,
        ) for item in session.artifacts)
        errors = tuple(TerminalReportError(code=item.code, sanitized_summary=item.sanitized_summary, retryable=item.retryable) for item in session.errors)
        values = dict(schema_version="terminal-report.v1", report_ref="terminal-report:" + canonical_sha256([ref, digest]),
            execution_ref=ref, external_task_ref=session.spec.request.external_task_ref,
            task_port_ref=session.spec.request.task_port_ref, result_summary=session.summary,
            terminal_disposition=session.terminal_disposition, finalized_at_unix_ms=_ms(session.finalized_at),
            acceptance_coverage_verified=session.acceptance_coverage_verified,
            required_evidence_committed=session.required_evidence_committed,
            structured_self_review_committed=session.structured_self_review_committed,
            artifacts=artifacts[:64], artifact_count=len(artifacts), artifacts_truncated=len(artifacts) > 64,
            errors=errors[:64], error_count=len(errors), errors_truncated=len(errors) > 64,
            final_record_sha256=digest)
        wire_values = {**values, "terminal_disposition": session.terminal_disposition.value,
            "artifacts": [item.model_dump(mode="json") for item in artifacts[:64]],
            "errors": [item.model_dump(mode="json") for item in errors[:64]]}
        session.report = TerminalReport(**values, report_sha256=canonical_sha256(wire_values))
        return session.report

    def dispatch(self, payload, *, caller, tool_attachment=None, plugin_plan=None, beichen_skill_access=None):
        if type(caller) is not p.StandardTaskCallerGrant:
            raise _unauthorized()
        origin = self.authenticate_origin(caller.origin)
        if origin != caller.origin:
            raise _unauthorized()
        if tool_attachment is not None and (not isinstance(payload, dict)
                or payload.get("operation") != "llm.task.submit"):
            raise _unauthorized()
        if plugin_plan is not None and (not isinstance(payload, dict)
                or payload.get("operation") != "llm.task.submit"):
            raise _unauthorized()
        if beichen_skill_access is not None and (plugin_plan is not None
                or not isinstance(payload, dict) or payload.get("operation") != "llm.task.submit"):
            raise _unauthorized()
        from .task_runtime_admission import (
            CurrentTaskAdmissionStatusRequest, CurrentTaskAdmissionUnavailable,
            admission_status_response,
        )
        if isinstance(payload, dict) and payload.get("operation") == "llm.task.admission-status":
            request = CurrentTaskAdmissionStatusRequest.model_validate(payload, strict=False)
            if request.task_port_ref not in caller.allowed_task_port_refs:
                raise _unauthorized()
            return admission_status_response(caller, request, self.coordinator.admission_status(caller, request))
        request = parse_standard_task_request(payload)
        if isinstance(request, p.StandardTaskSubmitRequest):
            if request.task_port_ref not in caller.allowed_task_port_refs:
                raise _unauthorized()
            from .task_runtime_coordinator import CurrentTaskError, IdempotencyConflictError
            from .task_runtime_kernel import CurrentTaskNamePoolExhausted
            try:
                extras = {name: value for name, value in (("tool_attachment", tool_attachment),
                    ("plugin_plan", plugin_plan), ("beichen_skill_access", beichen_skill_access)) if value is not None}
                session = self.coordinator.admit(caller, request, **extras)
            except CurrentTaskAdmissionUnavailable as error:
                raise p.StandardPortProtocolError(_error(error.record.error_code or "task_admission_unknown",
                    "Task admission is unavailable; query the original admission key.")) from error
            except CurrentTaskNamePoolExhausted:
                from .admission import POOL_EXHAUSTION_RETRY_DELAY_MS
                return p.StandardTaskSubmitResponse(caller_idempotency_key=request.caller_idempotency_key,
                    task_port_ref=request.task_port_ref, disposition=TaskSubmitDisposition.AGENT_NAME_POOL_EXHAUSTED,
                    admitted=False, retryable=True, retry_after_unix_ms=_ms(self.clock()) + POOL_EXHAUSTION_RETRY_DELAY_MS,
                    execution_ref=None, lifecycle_state=None, display=None,
                    error=p.StandardPortError(code="agent_name_pool_exhausted", message="No MainAgent name is currently available.", retryable=True))
            except IdempotencyConflictError as error:
                raise p.StandardPortProtocolError(_error("task_idempotency_conflict", "The task idempotency key is bound to a different request.")) from error
            except CurrentTaskError as error:
                if str(error) not in {"task_admission_closed", "task_spec_authority_mismatch"}:
                    raise
                raise p.StandardPortProtocolError(_error(str(error), "Task admission is unavailable.")) from error
            return p.StandardTaskSubmitResponse(caller_idempotency_key=request.caller_idempotency_key,
                task_port_ref=request.task_port_ref, disposition=TaskSubmitDisposition.ADMITTED,
                admitted=True, retryable=False, execution_ref=self.execution_ref(session),
                lifecycle_state=TaskLifecycleState.QUEUED, display=session.spec.display, error=None)
        if isinstance(request, p.StandardTaskGetRequest):
            session = self.resolve(request.execution_ref, caller)
            return p.StandardTaskGetResponse(execution_ref=request.execution_ref,
                disposition=(TaskLookupDisposition.NOT_FOUND if session is None else TaskLookupDisposition.FINAL if session.lifecycle is TaskLifecycleState.TERMINAL else TaskLookupDisposition.ACTIVE),
                task=None if session is None else self.summary(session),
                error=_error("task_not_found", "No task is visible in the caller scope.") if session is None else None)
        if isinstance(request, p.StandardTaskListRequest):
            from .remote_component_task_scope import REMOTE_COMPONENT_TASK_PORT_REF
            if caller.allowed_task_port_refs == (REMOTE_COMPONENT_TASK_PORT_REF,):
                from .remote_component_task_discovery import list_remote_component_admissions
                return list_remote_component_admissions(self, caller, request)
            tasks = tuple(sorted((_ListCandidate(self.execution_ref(item), _ms(item.created_at), item)
                for item in self.sessions() if self.visible(item, caller)
                and (not request.lifecycle_states or item.lifecycle in request.lifecycle_states)
                and (not request.terminal_dispositions or item.terminal_disposition in request.terminal_dispositions)),
                key=lambda item: (item.created_at_unix_ms, item.execution_ref)))
            start = _cursor_start(request, caller, tasks)
            page = tasks[start:start + request.limit]
            return p.StandardTaskListResponse(tasks=tuple(self.summary(item.session) for item in page),
                next_cursor=_cursor(caller, page[-1].execution_ref) if page and start + len(page) < len(tasks) else None)
        if isinstance(request, p.StandardTaskCancelRequest):
            return self._cancel(request, caller)
        if isinstance(request, p.StandardTaskTerminalReportPullRequest):
            # A historical terminal can be inspected, not re-enqueued for delivery.
            reports = tuple(sorted((report for session in self.coordinator.sessions()
                if self.visible(session, caller) and (request.execution_ref is None or self.execution_ref(session) == request.execution_ref)
                for report in (self.report(session),) if report is not None and report.report_ref not in session.acknowledgements),
                key=lambda item: (item.finalized_at_unix_ms, item.report_ref)))
            return p.StandardTaskTerminalReportPullResponse(reports=reports[:request.limit])
        if isinstance(request, p.StandardTaskTerminalReportAckRequest):
            for session in self.sessions():
                if not self.visible(session, caller):
                    continue
                report = self.report(session)
                if report is None or report.report_ref != request.report_ref:
                    continue
                target = self.coordinator if any(item is session for item in self.coordinator.sessions()) else self.history_port
                try:
                    at, _ = target.acknowledge_terminal(session, request, report)
                except (ValueError, RuntimeError) as error:
                    from .store import IdempotencyConflictError
                    from .task_runtime_coordinator import IdempotencyConflictError as CurrentIdempotencyConflictError
                    from .store.final_records import FinalLedgerConflictError
                    if not isinstance(error, (IdempotencyConflictError, CurrentIdempotencyConflictError, FinalLedgerConflictError)):
                        raise
                    return p.StandardTaskTerminalReportAckResponse(caller_idempotency_key=request.caller_idempotency_key, report_ref=request.report_ref,
                        disposition=request.disposition, acknowledged=False, error=_error("terminal_report_ack_conflict", "Terminal report acknowledgement conflicts."))
                if at is None:
                    break  # No original ACK exists, and this runtime may not create one.
                return p.StandardTaskTerminalReportAckResponse(caller_idempotency_key=request.caller_idempotency_key, report_ref=request.report_ref,
                    disposition=request.disposition, acknowledged=True, acknowledged_at_unix_ms=at, error=None)
            return p.StandardTaskTerminalReportAckResponse(caller_idempotency_key=request.caller_idempotency_key, report_ref=request.report_ref,
                disposition=request.disposition, acknowledged=False, error=_error("terminal_report_not_found", "No terminal report is visible in the caller scope."))
        raise p.StandardPortProtocolError(_error("task_port_request_invalid", "Unknown task request."))

    def _cancel(self, request, caller):
        session = self.resolve(request.execution_ref, caller)
        if session is None:
            return p.StandardTaskCancelResponse(caller_idempotency_key=request.caller_idempotency_key, execution_ref=request.execution_ref,
                disposition=TaskCancelDisposition.NOT_FOUND, lifecycle_state=None, error=_error("task_not_found", "No task is visible in the caller scope."))
        key = (caller.origin.owner, caller.origin.origin_kind, caller.origin.caller_ref, request.execution_ref, request.caller_idempotency_key)
        signature = canonical_json_bytes(request)
        with self._lock:
            previous = self._cancel_commands.get(key)
            if previous is not None:
                if previous[0] != signature:
                    from .store import IdempotencyConflictError
                    raise IdempotencyConflictError("Cancellation idempotency key changed")
                return previous[1]
            if session.lifecycle is TaskLifecycleState.TERMINAL:
                disposition = TaskCancelDisposition.ALREADY_TERMINAL
            elif session.lifecycle is TaskLifecycleState.CANCELLING:
                disposition = TaskCancelDisposition.ALREADY_CANCELLING
            else:
                self.coordinator.cancel(session, request.reason)
                disposition = TaskCancelDisposition.CANCELLING
            result = p.StandardTaskCancelResponse(caller_idempotency_key=request.caller_idempotency_key,
                execution_ref=request.execution_ref, disposition=disposition, lifecycle_state=session.lifecycle, error=None)
            self._cancel_commands[key] = (signature, result)
            return result


class CurrentControlPortService:
    def __init__(self, *, coordinator, task_port, settings_port=None, authenticate_caller=None, journal=None,
                 control_settings=None, provider_health=None, timing_capture_arm=None, timing_capture_reader=None):
        self.coordinator, self.task_port = coordinator, task_port
        self.settings_port, self.authenticate_caller, self.journal = settings_port, authenticate_caller, journal
        self.control_settings, self.provider_health = control_settings, provider_health
        self.timing_capture_arm = timing_capture_arm
        self.timing_capture_reader = timing_capture_reader
        self._commands, self._cursors = {}, {}
        self._lock = threading.RLock()

    def _authenticate(self, caller, *, authority, observation=False):
        if (type(caller) is not p.StandardControlCallerGrant or not caller.authenticated
                or self.authenticate_caller is None or self.authenticate_caller(caller) is not True
                or authority not in caller.authority_refs
                or observation and caller.task_scope is not p.ControlTaskScope.WORKBENCH_MANAGEMENT):
            raise p.StandardPortAuthorizationError(_error("control_port_unauthorized", "Control caller lacks command authority."))

    def _visible(self, caller, *, current_only=False):
        sessions = self.coordinator.sessions() if current_only else self.task_port.sessions()
        return tuple(session for session in sessions if
            caller.task_scope is p.ControlTaskScope.WORKBENCH_MANAGEMENT or session.spec.caller.origin.owner == caller.owner)

    def _resolve(self, ref, caller):
        return next((session for session in self._visible(caller) if self.task_port.execution_ref(session) == ref), None)

    def _summary(self, session):
        return p.StandardObservedTaskSummary(**self.task_port.summary(session).model_dump(mode="python"), origin_kind=session.spec.caller.origin.origin_kind)

    def _state(self, session):
        if session.owner is None:
            return self._state_projection(session)
        with session.changed:
            return self._state_projection(session)

    def _state_projection(self, session):
        terminal = session.lifecycle is TaskLifecycleState.TERMINAL
        owner = None if terminal else session.owner.snapshot()
        budget = None if owner is None or owner.budget is None else owner.budget.value
        children = tuple(item for item in self.coordinator.sessions() if item.spec.parent_execution_id == session.spec.execution_id)
        return p.StandardControlTaskStateProjection(execution_ref=self.task_port.execution_ref(session),
            lifecycle_state=session.lifecycle, phase=session.phase, terminal_disposition=session.terminal_disposition,
            generation=None if terminal else session.spec.envelope.generation,
            cancel_requested=None if terminal else owner.cancel_ref is not None,
            emergency_fused=budget is not None and str(budget.mode) == "fused",
            consultation_open=getattr(session, "consultation", None) is not None,
            child_assignments=len(children), child_results=sum(item.lifecycle is TaskLifecycleState.TERMINAL for item in children),
            updated_at_unix_ms=_ms(session.updated_at),
            timing_capture=self._timing_capture(session.spec.execution_id),
            budget=None if budget is None else p.StandardControlBudgetProjection(source="current-task",
                mode=budget.mode, hard_limits=budget.policy.hard_limits, soft_remaining=budget.soft_remaining,
                total_known_consumed=budget.consumed, root_remaining=budget.remaining,
                reservation_count=len(budget.reservations), unknown_liability_count=sum(str(item.status) == "unknown" for item in budget.reservations)))

    def _timing_capture(self, execution_id):
        if self.timing_capture_reader is None:
            return None
        try:
            value = self.timing_capture_reader(execution_id)
            return None if value is None else p.StandardControlTaskTimingProjection.model_validate(value)
        except (ValueError, TypeError, RuntimeError):
            return None

    def dispatch(self, payload, *, caller):
        from .standard_control_port import parse_standard_control_request
        if (type(caller) is not p.StandardControlCallerGrant or not caller.authenticated
                or self.authenticate_caller is None or self.authenticate_caller(caller) is not True):
            raise p.StandardPortAuthorizationError(_error("control_port_unauthorized", "Control caller is not authenticated."))
        request = parse_standard_control_request(payload)
        observation = isinstance(request, (p.StandardControlTaskObservationListRequest, p.StandardControlTaskObservationGetRequest, p.StandardControlTaskTranscriptRequest))
        if observation:
            self._authenticate(caller, authority=p.CONTROL_TASK_OBSERVATION_READ_AUTHORITY, observation=True)
        elif isinstance(request, p.StandardControlTaskCancelRequest):
            self._authenticate(caller, authority=p.CONTROL_TASK_CANCEL_AUTHORITY)
            return self._cancel(request, caller)
        elif isinstance(request, p.StandardControlTaskFuseRequest):
            self._authenticate(caller, authority=p.CONTROL_TASK_FUSE_AUTHORITY)
            return self._fuse(request, caller)
        elif isinstance(request, (p.StandardControlDiagnosticsRequest, p.StandardControlDiagnosticsCaptureRequest)):
            self._authenticate(caller, authority=p.CONTROL_DIAGNOSTICS_AUTHORITY)
            return self._diagnostics(request, caller)
        else:
            if self.settings_port is None:
                raise p.StandardPortProtocolError(_error("control_settings_unavailable", "Settings control is unavailable."))
            return self.settings_port.dispatch(payload, caller=caller)
        if isinstance(request, p.StandardControlTaskObservationListRequest):
            # History is terminal-only and cannot contribute to an explicitly live
            # query. Avoid loading journal history just to discard every record.
            current_only = bool(request.lifecycle_states) and TaskLifecycleState.TERMINAL not in request.lifecycle_states
            tasks = tuple(sorted((self._summary(item) for item in self._visible(caller, current_only=current_only)
                if (not request.lifecycle_states or item.lifecycle in request.lifecycle_states)
                and (not request.terminal_dispositions or item.terminal_disposition in request.terminal_dispositions)),
                key=lambda item: (item.created_at_unix_ms, item.execution_ref)))
            scope = canonical_sha256([caller.owner.model_dump(mode="json"), caller.caller_ref, caller.task_scope.value])
            start = 0
            if request.cursor is not None:
                parts = request.cursor.split(":")
                if len(parts) != 3 or parts[1] != scope:
                    raise p.StandardPortProtocolError(_error("control_cursor_invalid", "Observation cursor belongs to another scope."))
                indexes = [index for index, item in enumerate(tasks) if item.execution_ref == f"task:{parts[2]}"]
                if not indexes:
                    raise p.StandardPortProtocolError(_error("control_cursor_invalid", "Observation cursor no longer identifies a task."))
                start = indexes[0] + 1
            page = tasks[start:start + request.limit]
            cursor = f"cursor:{scope}:{page[-1].execution_ref[5:]}" if page and start + len(page) < len(tasks) else None
            return p.StandardControlTaskObservationListResponse(tasks=page, next_cursor=cursor)
        session = self._resolve(request.execution_ref, caller)
        if isinstance(request, p.StandardControlTaskTranscriptRequest):
            return self._transcript(request, session, caller)
        if session is None:
            return p.StandardControlTaskObservationGetResponse(execution_ref=request.execution_ref, disposition=TaskLookupDisposition.NOT_FOUND,
                task=None, observation=None, observation_error=None, error=_error("task_not_found", "Task is not visible."))
        terminal = session.lifecycle is TaskLifecycleState.TERMINAL
        delivery = None
        delivery_error = None
        if terminal:
            report = self.task_port.report(session)
            if report is None:
                delivery_error = _error("terminal_report_unavailable", "The terminal business record could not be persisted.")
            else:
                ack = session.acknowledgements.get(report.report_ref)
                disposition = None if ack is None else getattr(ack[0], "disposition", ack[0])
                delivery = p.StandardObservedTaskDelivery(state="pending" if ack is None else disposition.value,
                    acknowledged_at_unix_ms=None if ack is None else ack[1], result_summary=session.summary[:4096], result_summary_truncated=len(session.summary) > 4096)
        return p.StandardControlTaskObservationGetResponse(execution_ref=request.execution_ref,
            disposition=TaskLookupDisposition.FINAL if terminal else TaskLookupDisposition.ACTIVE,
            task=self._summary(session), observation=self._state(session), observation_error=None, delivery=delivery, delivery_error=delivery_error, error=None)

    def _cancel(self, request, caller):
        session = self._resolve(request.execution_ref, caller)
        if session is None:
            return p.StandardControlTaskCancelResponse(execution_ref=request.execution_ref, disposition=p.ControlTaskCancelDisposition.NOT_FOUND, error=_error("task_not_found", "Task is not visible."))
        if session.owner is None:
            return p.StandardControlTaskCancelResponse(execution_ref=request.execution_ref, disposition=p.ControlTaskCancelDisposition.ALREADY_TERMINAL, lifecycle_state=session.lifecycle)
        digest = canonical_sha256(request)
        key = (caller.owner, caller.caller_ref, request.operation, request.execution_ref, request.caller_idempotency_key)
        with self._lock, session.changed:
            prior = self._commands.get(key)
            if prior is not None:
                if prior[0] != digest:
                    return p.StandardControlTaskCancelResponse(execution_ref=request.execution_ref, disposition=p.ControlTaskCancelDisposition.REJECTED, error=_error("control_command_conflict", "Control idempotency key changed."))
                return prior[1].model_copy(update={"receipt": prior[1].receipt.model_copy(update={"replayed": True})})
            if session.lifecycle is TaskLifecycleState.TERMINAL:
                return p.StandardControlTaskCancelResponse(execution_ref=request.execution_ref, disposition=p.ControlTaskCancelDisposition.ALREADY_TERMINAL, lifecycle_state=session.lifecycle)
            already = session.lifecycle is TaskLifecycleState.CANCELLING
            self.coordinator.cancel(session, request.reason)
            command = "control-command:" + canonical_sha256([str(key), digest])
            receipt = p.StandardControlCommandReceiptProjection(command_id=command, request_sha256=digest,
                domain_receipt_ref="control-receipt:" + canonical_sha256([command, session.owner.snapshot().version.owner_epoch, session.owner.snapshot().version.revision]),
                replayed=False, recorded_at_unix_ms=_ms(session.updated_at), resulting_generation=session.spec.envelope.generation)
            result = p.StandardControlTaskCancelResponse(execution_ref=request.execution_ref,
                disposition=p.ControlTaskCancelDisposition.ALREADY_CANCELLING if already else p.ControlTaskCancelDisposition.CANCELLING,
                lifecycle_state=session.lifecycle, receipt=receipt)
            self._commands[key] = (digest, result)
            return result

    def _fuse(self, request, caller):
        session = self._resolve(request.execution_ref, caller)
        if session is None:
            return p.StandardControlTaskFuseResponse(execution_ref=request.execution_ref, disposition=p.ControlTaskFuseDisposition.NOT_FOUND, error=_error("task_not_found", "Task is not visible."))
        if session.owner is None:
            return p.StandardControlTaskFuseResponse(execution_ref=request.execution_ref, disposition=p.ControlTaskFuseDisposition.ALREADY_TERMINAL, lifecycle_state=session.lifecycle)
        digest = canonical_sha256(request)
        key = (caller.owner, caller.caller_ref, request.operation, request.execution_ref, request.caller_idempotency_key)
        with self._lock, session.changed:
            old = self._commands.get(key)
            if old is not None:
                if old[0] != digest:
                    return p.StandardControlTaskFuseResponse(execution_ref=request.execution_ref, disposition=p.ControlTaskFuseDisposition.REJECTED,
                        error=_error("control_command_conflict", "Control idempotency key changed."))
                return old[1].model_copy(update={"disposition": p.ControlTaskFuseDisposition.REPLAYED,
                    "receipt": old[1].receipt.model_copy(update={"replayed": True})})
            if session.lifecycle is TaskLifecycleState.TERMINAL:
                return p.StandardControlTaskFuseResponse(execution_ref=request.execution_ref, disposition=p.ControlTaskFuseDisposition.ALREADY_TERMINAL, lifecycle_state=session.lifecycle)
            applied = self.coordinator.fuse(session, request, caller=caller)
            snapshot = session.owner.snapshot()
            command = "control-command:" + canonical_sha256([str(key), digest])
            receipt = p.StandardControlCommandReceiptProjection(command_id=command, request_sha256=digest,
                domain_receipt_ref="control-receipt:" + canonical_sha256([command, snapshot.version.owner_epoch, snapshot.version.revision]),
                replayed=False, recorded_at_unix_ms=_ms(session.updated_at), resulting_generation=session.spec.envelope.generation)
            # Public fuse identity describes the actual current fused value; it
            # is not an internal transaction receipt or a dispatch authorization.
            fuse_digest = canonical_sha256([session.spec.execution_id, snapshot.version.owner_epoch, str(snapshot.budget.value.mode), snapshot.version.revision])
            result = p.StandardControlTaskFuseResponse(execution_ref=request.execution_ref,
                disposition=p.ControlTaskFuseDisposition.ACTIVATED if applied else p.ControlTaskFuseDisposition.ALREADY_FUSED,
                lifecycle_state=session.lifecycle, fuse_sha256=fuse_digest, receipt=receipt)
            self._commands[key] = (digest, result)
            return result

    def _diagnostics(self, request, caller):
        if isinstance(request, p.StandardControlDiagnosticsCaptureRequest):
            if request.action == "arm-next-task" and caller.task_scope is not p.ControlTaskScope.WORKBENCH_MANAGEMENT:
                raise _unauthorized()
            target = self._resolve(request.execution_ref, caller) if request.execution_ref is not None else None
            available = (not any(item.lifecycle is not TaskLifecycleState.TERMINAL for item in self.coordinator.sessions())
                         if request.action == "arm-next-task" else target is not None and target.lifecycle is not TaskLifecycleState.TERMINAL)
            state = "busy"
            if available and self.timing_capture_arm is not None:
                result = self.timing_capture_arm(request.window_ms, profile_mode=request.profile_mode,
                    **({"execution_id": target.spec.execution_id} if target is not None else {}))
                expected = "active" if target is not None else "armed"
                state = expected if result.get("state") == expected else "busy"
            return p.StandardControlDiagnosticsCaptureResponse(action=request.action, state=state,
                execution_ref=request.execution_ref, window_ms=request.window_ms, profile_mode=request.profile_mode)
        if request.view is p.ControlDiagnosticView.HEALTH:
            try:
                sessions = self._visible(caller)
                provider = self.provider_health()
                active_jobs, maximum = provider["active_jobs"], provider["max_active_jobs"]
                if type(active_jobs) is not int or active_jobs < 0 or type(maximum) is not int or maximum < 0:
                    raise ValueError("Provider health has invalid counts")
                terminal = tuple(item for item in sessions if item.lifecycle is TaskLifecycleState.TERMINAL)
                health = p.StandardControlHealthProjection(observed_at_unix_ms=_ms(datetime.now(timezone.utc)),
                    settings_revision=self.control_settings.snapshot().settings.revision, scheduler_revision=None,
                    queued_tasks=sum(item.lifecycle is TaskLifecycleState.QUEUED for item in sessions),
                    active_tasks=sum(item.lifecycle in {TaskLifecycleState.ACTIVE, TaskLifecycleState.WAITING_FOR_BEICHEN} for item in sessions),
                    closing_tasks=sum(item.lifecycle in {TaskLifecycleState.CANCELLING, TaskLifecycleState.FINALIZING} for item in sessions),
                    live_tasks=len(sessions) - len(terminal), terminal_tasks=len(terminal),
                    pending_terminal_reports=sum(report is not None and report.report_ref not in item.acknowledgements for item in terminal for report in (self.task_port.report(item),)),
                    pending_cleanup_tasks=sum(item.owner is not None and not item.owner.snapshot().release_ready for item in terminal),
                    provider_status="healthy" if provider.get("running") is True and provider.get("status") == "healthy" else "stopped" if provider.get("running") is False else "unavailable",
                    provider_running=provider.get("running") is True, provider_active_jobs=active_jobs, provider_max_active_jobs=maximum)
                return p.StandardControlDiagnosticsResponse(view=request.view, health=health)
            except (ValueError, TypeError, KeyError, AttributeError):
                return p.StandardControlDiagnosticsResponse(view=request.view,
                    error=_error("control_diagnostics_unavailable", "Current provider health is unavailable."))
        target = self._resolve(request.execution_ref, caller) if request.execution_ref is not None else None
        if request.execution_ref is not None and target is None:
            return p.StandardControlDiagnosticsResponse(view=request.view, error=_error("control_task_not_found", "Task is not visible."))
        if request.view is p.ControlDiagnosticView.TASK_STATE:
            return p.StandardControlDiagnosticsResponse(view=request.view, task_state=self._state(target))
        sessions = (target,) if target is not None else self._visible(caller)
        errors = tuple(p.StandardControlErrorSummaryProjection(execution_ref=self.task_port.execution_ref(item),
            code=error.code, sanitized_summary=error.sanitized_summary, retryable=error.retryable)
            for item in sessions for error in item.errors)
        errors += tuple(p.StandardControlErrorSummaryProjection(execution_ref=self.task_port.execution_ref(item),
            code="current_task_release_failed", sanitized_summary=sanitize_projection_text(str(item.release_error))[:2048], retryable=False)
            for item in sessions if getattr(item, "release_error", None))
        return p.StandardControlDiagnosticsResponse(view=request.view, errors=errors[:request.limit])

    def resolve_consultation(self, *, execution_ref, answer, caller, kind="answer"):
        # StandardControl has no consultation-response authority. Do not grant
        # it implicitly to diagnostics/cancellation callers; the existing
        # trusted consultation delivery adapter must resolve its own request.
        raise p.StandardPortAuthorizationError(_error("consultation_adapter_required",
            "Consultation responses require the trusted consultation delivery adapter."))

    def _transcript(self, request, session, caller):
        if session is None:
            return p.StandardControlTaskTranscriptResponse(execution_ref=request.execution_ref, disposition=TaskLookupDisposition.NOT_FOUND,
                history_state=p.TranscriptHistoryState.UNAVAILABLE, events=(), reset_required=False, error=_error("task_not_found", "Task is not visible."))
        disposition = TaskLookupDisposition.FINAL if session.lifecycle is TaskLifecycleState.TERMINAL else TaskLookupDisposition.ACTIVE
        scope = canonical_sha256([request.execution_ref, caller.owner.model_dump(mode="json"), caller.caller_ref])
        offset = 0
        previous_head = None
        if request.cursor is not None:
            cursor = self._cursors.get(request.cursor)
            if cursor is None or cursor[0] != scope:
                raise p.StandardPortProtocolError(_error("control_cursor_invalid", "Transcript cursor belongs to another read scope."))
            offset = cursor[1]
            previous_head = cursor[2]
        try:
            page = self.journal.read(session.spec.root_execution_id, execution_id=session.spec.execution_id,
                offset=offset, limit=request.limit, scan_limit=1000)
            if page.diagnostics:
                raise ValueError("Business history contains an incomplete record")
            events = []
            for item in page.events:
                location = item.location
                safe = _model_safe_json_value(item.payload)
                summary = json.dumps(safe, ensure_ascii=False, separators=(",", ":"))
                kind = (p.TranscriptEventKind.TOOL if location.kind.startswith("tool_") else
                        p.TranscriptEventKind.PROVIDER if location.kind.startswith("model_") else
                        p.TranscriptEventKind.TERMINAL if location.kind == "task_terminal" else p.TranscriptEventKind.LIFECYCLE)
                events.append(p.StandardTranscriptEvent(event_id="event:" + canonical_sha256([scope, location.event_id]),
                    sequence=location.sequence, occurred_at_unix_ms=_ms(datetime.fromisoformat(location.timestamp)),
                    kind=kind, status=location.kind, summary=summary[:8192], summary_truncated=len(summary) > 8192))
            next_cursor = None
            if page.next_offset is not None:
                next_cursor = f"cursor:{scope}:{canonical_sha256(page.next_offset)}"
                self._cursors[next_cursor] = (scope, page.next_offset, events[-1].event_id if events else previous_head)
            head = events[-1].event_id if events else previous_head
            if head is None:
                raise ValueError("Business history has no observed event")
            return p.StandardControlTaskTranscriptResponse(execution_ref=request.execution_ref, disposition=disposition,
                history_state=p.TranscriptHistoryState.LIVE, events=tuple(events), next_cursor=next_cursor,
                head_event_id=head, reset_required=False, error=None)
        except (OSError, ValueError, AttributeError, JournalError):
            return p.StandardControlTaskTranscriptResponse(execution_ref=request.execution_ref, disposition=disposition,
                history_state=p.TranscriptHistoryState.UNAVAILABLE, events=(), reset_required=False,
                error=_error("control_transcript_unavailable", "Business history is unavailable."))
