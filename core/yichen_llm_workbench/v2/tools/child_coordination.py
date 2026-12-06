from __future__ import annotations

import hashlib
import time
from dataclasses import dataclass
from typing import Callable

from ..artifacts import ArtifactEncoding
from ..generated_digests import create_with_digests
from ..budget import BudgetLimitVector, ToolAttemptReservationProfile
from ..contracts import (
    ChildResultRecord,
    ErrorEnvelope,
    ToolAttemptState,
    ToolExecutionDisposition,
    canonical_json_bytes,
    canonical_sha256,
)
from ..measurements import (
    MeasuredBudgetVector,
    MeasurementProvenance,
    MeasurementSourceKind,
)
from .descriptors import (
    ToolAvailabilityState,
    ToolCancellationSemantics,
    ToolEffectClass,
    ToolHealthSnapshot,
    ToolIdempotencySemantics,
    ToolOriginDescriptor,
    ToolSecurityDescriptor,
    ToolSourceKind,
    UnifiedToolDescriptor,
)
from .execution_context import ToolBackendExecutionContext, ToolExecutionCancelled
from .result_projection import (
    default_tool_output_projection_policy,
    tool_result_reservation_bytes,
)
from .tool_attempt_records import ToolBackendOutcome, ToolBackendRequest


CHILD_COORDINATION_DESCRIPTOR_REF = "workbench.common.child.coordination.v1"
CHILD_COORDINATION_EXECUTION_AUTHORITY_REF = "workbench.child.coordination.execution"
CHILD_COORDINATION_MANAGEMENT_AUTHORITY_REF = "workbench.child.coordination.management"
CHILD_COORDINATION_PERMISSION_REF = "workbench.child.coordination.read-own-task"
CHILD_COORDINATION_MAX_WAIT_MS = 5_000
CHILD_COORDINATION_MAX_ASSIGNMENTS = 1_024


class ChildCoordinationToolError(RuntimeError):
    code = "llm.workbench.v2.child_coordination_tool_error"


class _ChildRequestFailure(Exception):
    """A bounded read-only request failure, not a runtime authority failure."""

    def __init__(self, reason: str, message: str) -> None:
        super().__init__(message)
        self.code = "llm.workbench.v2.child_coordination." + reason


def create_child_coordination_descriptor(
    *,
    checked_at_unix_ms: int,
) -> UnifiedToolDescriptor:
    health = ToolHealthSnapshot.create(
        state=ToolAvailabilityState.AVAILABLE,
        health_revision=1,
        checked_at_unix_ms=max(1, checked_at_unix_ms),
        reason_code=None,
    )
    origin = ToolOriginDescriptor.create(
        source_kind=ToolSourceKind.COMMON,
        origin_ref="workbench.child.coordination.v1",
        origin_authority_ref=CHILD_COORDINATION_MANAGEMENT_AUTHORITY_REF,
        execution_authority_ref=CHILD_COORDINATION_EXECUTION_AUTHORITY_REF,
        package_id=None,
        package_version=None,
        package_digest=None,
        package_handler_ref=None,
        package_host_operation=None,
        mcp_server_ref=None,
        mcp_configuration_sha256=None,
        skill_ref=None,
        delegated_descriptor_ref=None,
        managed_asset_refs=(),
    )
    security = ToolSecurityDescriptor.create(
        authorization_policy_ref="workbench.tool.current-main-child-ledger.v1",
        permission_authority_ref=CHILD_COORDINATION_MANAGEMENT_AUTHORITY_REF,
        permission_refs=(CHILD_COORDINATION_PERMISSION_REF,),
        sandbox_policy_ref="workbench.child.coordination.read-only.v1",
        network_policy_ref="workbench.network.offline.v1",
        credential_authority_ref=None,
        secret_material_visible_to_model=False,
    )
    return UnifiedToolDescriptor.create(
        descriptor_ref=CHILD_COORDINATION_DESCRIPTOR_REF,
        descriptor_version=1,
        display_name="子任务协调",
        description=(
            "默认列出当前任务的子任务分配。明确提供 task_execution_id 时，"
            "仅检查同一工作台所有者的现有任务或持久结果。查询只读，"
            "不会恢复目标任务或启动模型回合。可读取单个状态或结果，"
            "也可在限定时间内等待任务分配记录变化。"
        ),
        origin=origin,
        input_schema={
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "status", "read", "wait"],
                },
                "assignment_id": {"type": "string", "minLength": 1},
                "task_execution_id": {"type": "string", "minLength": 1},
                "after_sequence": {"type": "integer", "minimum": 0},
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": CHILD_COORDINATION_MAX_WAIT_MS,
                },
            },
            "required": ["action"],
            "additionalProperties": False,
        },
        output_schema={"type": "object", "additionalProperties": True},
        security=security,
        effect_class=ToolEffectClass.READ_ONLY,
        idempotency_semantics=ToolIdempotencySemantics.IDEMPOTENT,
        concurrency_class_ref="workbench.child.coordination.read",
        cost_class_ref="workbench.child.coordination.local",
        rate_scope_ref="task-execution",
        retry_policy_ref="workbench.child.coordination.idempotent.v1",
        timeout_ms=CHILD_COORDINATION_MAX_WAIT_MS + 1_000,
        cancellation_semantics=ToolCancellationSemantics.COOPERATIVE,
        output_projector_ref="workbench:v2:deterministic-envelope",
        output_projector_revision=1,
        required_capability_refs=(CHILD_COORDINATION_PERMISSION_REF,),
        provided_capability_refs=("workbench.child.coordination.result.v1",),
        progressive_disclosure_tags=("child", "coordination"),
        health=health,
    )


def create_child_coordination_profile(
    descriptor: UnifiedToolDescriptor,
) -> ToolAttemptReservationProfile:
    canonical_max_bytes = 2 * 1024 * 1024
    reservation = BudgetLimitVector.from_overrides(
        wall_time_ms=descriptor.timeout_ms,
        active_time_ms=descriptor.timeout_ms,
        tool_cost_units=1,
        **tool_result_reservation_bytes(
            canonical_max_bytes=canonical_max_bytes,
            policy=default_tool_output_projection_policy(),
        ),
        step_working_set_bytes=canonical_max_bytes,
    )
    return ToolAttemptReservationProfile.create(
        profile_ref="workbench.child.coordination.profile.v1",
        descriptor_ref=descriptor.descriptor_ref,
        descriptor_sha256=descriptor.descriptor_sha256,
        cost_class_ref=descriptor.cost_class_ref,
        rate_scope_ref=descriptor.rate_scope_ref,
        retry_policy_ref=descriptor.retry_policy_ref,
        timeout_ms=descriptor.timeout_ms,
        reservation=reservation,
    )


class ChildCoordinationToolBackend:
    descriptor_ref = CHILD_COORDINATION_DESCRIPTOR_REF

    def __init__(
        self,
        *,
        descriptor: UnifiedToolDescriptor,
        wall_clock_ms: Callable[[], int] | None = None,
        monotonic: Callable[[], float] | None = None,
    ) -> None:
        if descriptor.descriptor_ref != self.descriptor_ref:
            raise ChildCoordinationToolError("descriptor identity differs")
        self._descriptor = descriptor
        self._wall_clock_ms = wall_clock_ms or (lambda: time.time_ns() // 1_000_000)
        self._monotonic = monotonic or time.monotonic
        self._lifecycle = None
        self._scheduler = None
        self._final_store = None
        self._current = None

    def bind_current(self, coordinator) -> None:
        from ..task_runtime_coordinator import CurrentTaskCoordinator
        if (type(coordinator) is not CurrentTaskCoordinator or self._current is not None
                or any(item is not None for item in (self._lifecycle, self._scheduler, self._final_store))):
            raise ChildCoordinationToolError("backend authority cannot be rebound")
        self._current = coordinator

    def bind(self, *, lifecycle, scheduler, final_store) -> None:
        if self._current is not None or any(
            item is not None
            for item in (self._lifecycle, self._scheduler, self._final_store)
        ):
            raise ChildCoordinationToolError("backend authority cannot be rebound")
        if (
            lifecycle.task_store is not scheduler.task_store
            or lifecycle.task_store.data_root != final_store.data_root
        ):
            raise ChildCoordinationToolError("backend authorities use different roots")
        self._lifecycle = lifecycle
        self._scheduler = scheduler
        self._final_store = final_store

    def query(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome | None:
        context.assert_request(request)
        return None

    def reconcile(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome | None:
        context.assert_request(request)
        return self._execute(request, context=context, allow_wait=False)

    def execute(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome:
        context.assert_request(request)
        return self._execute(request, context=context, allow_wait=True)

    def _authorities(self):
        if any(
            item is None
            for item in (self._lifecycle, self._scheduler, self._final_store)
        ):
            raise ChildCoordinationToolError("backend runtime is not bound")
        return self._lifecycle, self._scheduler, self._final_store

    @staticmethod
    def _result_payload(result: ChildResultRecord) -> dict[str, object]:
        return {
            "child_result_record_id": result.child_result_record_id,
            "terminal_disposition": result.terminal_disposition.value,
            "report_missing": result.report_missing,
            "conclusion_summary": result.conclusion_summary,
            "parent_plan_recommendations": list(result.parent_plan_recommendations),
            "unresolved_items": list(result.unresolved_items),
            "artifacts": [item.model_dump(mode="json") for item in result.artifacts],
            "evidence": [item.model_dump(mode="json") for item in result.evidence],
            "outcome_unknown": result.outcome_unknown,
        }

    @staticmethod
    def _contribution_result_payload(contribution) -> dict[str, object]:
        return {
            "child_result_record_id": None,
            "terminal_disposition": contribution.terminal_disposition.value,
            "report_missing": contribution.report_missing,
            "conclusion_summary": contribution.conclusion_summary,
            "parent_plan_recommendations": [],
            "unresolved_items": [],
            "artifacts": [
                item.model_dump(mode="json") for item in contribution.artifacts
            ],
            "evidence": [],
            "outcome_unknown": contribution.report_missing,
            "source": "immutable_final_ledger_summary",
        }

    def _assert_target_authorized(
        self,
        *,
        requester_execution_id: str,
        target_execution_id: str,
    ):
        lifecycle, _scheduler, final_store = self._authorities()
        requester = lifecycle.read_lifecycle_view(requester_execution_id)
        final = final_store.load_record(target_execution_id)
        if final is not None:
            target_owner = final.owner
        elif lifecycle.task_store.has_live_task(target_execution_id):
            target_owner = lifecycle.read_lifecycle_view(
                target_execution_id
            ).task_execution.owner
        else:
            raise _ChildRequestFailure("task_not_found", "Child task does not exist")
        if target_owner != requester.task_execution.owner:
            raise _ChildRequestFailure(
                "target_not_authorized",
                "Child task is outside the current owner's authority"
            )
        return final

    def _current_targets(self, requester_execution_id, target_execution_id):
        requester = self._current.get(requester_execution_id)
        target = self._current.get(target_execution_id)
        if requester is None or target is None:
            raise _ChildRequestFailure("task_not_found", "Child task does not exist")
        if requester.spec.caller.origin.owner != target.spec.caller.origin.owner:
            raise _ChildRequestFailure("target_not_authorized", "Child task is outside the current owner's authority")
        return requester, target

    def _current_snapshot_locked(self, target):
        if self._current.get(target.execution_id) is not target:
            raise _ChildRequestFailure("task_not_found", "Child task does not exist")
        return self._current._child_assignment_snapshot_locked(target)

    @staticmethod
    def _current_rows(assignments):
        return [{
            "assignment_id": child.assignment_id,
            "child_name": child.child_name,
            "delegated_objective": child.delegated_objective,
            "work_disposition": child.disposition.value if child.disposition else "running",
            "delivery_state": "delivered" if child.delivered else "pending",
            "resource_state": "released" if child.released else "held",
            "result_available": child.delivered,
            "result": {"conclusion_summary": child.summary,
                "terminal_disposition": child.disposition.value if child.disposition else None,
                "artifacts": [item.model_dump(mode="json") for item in child.artifacts]},
            "source": "current-task",
        } for child in assignments]

    def _wait_current(self, *, requester_execution_id, target_execution_id, after_sequence, timeout_ms, context, allow_wait):
        requester, target = self._current_targets(requester_execution_id, target_execution_id)
        deadline = self._monotonic() + min(timeout_ms, context.remaining_timeout_ms()) / 1_000
        with target.changed:
            while True:
                context.raise_if_cancelled()
                if allow_wait and requester.shutdown_requested:
                    raise ToolExecutionCancelled("task_shutdown")
                sequence, assignments = self._current_snapshot_locked(target)
                if after_sequence is None:
                    after_sequence = sequence
                timed_out = sequence <= after_sequence
                remaining = deadline - self._monotonic()
                if not allow_wait or not timed_out or remaining <= 0:
                    break
                # A cross-task wait has no signal on this condition when its
                # requester cancels or the retained target expires.
                target.changed.wait(remaining if requester is target else min(remaining, 0.1))
        return sequence, self._current_rows(assignments), timed_out

    def _snapshot(
        self,
        *,
        requester_execution_id: str,
        target_execution_id: str,
    ) -> tuple[int, list[dict[str, object]]]:
        if self._current is not None:
            _, target = self._current_targets(requester_execution_id, target_execution_id)
            with target.changed:
                sequence, assignments = self._current_snapshot_locked(target)
            return sequence, self._current_rows(assignments)
        lifecycle, _scheduler, final_store = self._authorities()
        final = self._assert_target_authorized(
            requester_execution_id=requester_execution_id,
            target_execution_id=target_execution_id,
        )
        late_assignments = {}
        if final is None:
            view = lifecycle.read_lifecycle_view(target_execution_id)
            results = {
                item.assignment_id: item for item in view.child_results
            }
            sequence = view.head_sequence
            assignments = view.child_assignments
            final_rows: dict[str, dict[str, object]] = {}
        else:
            sequence = final.last_ledger_sequence + final_store.post_final_child_revision(
                target_execution_id
            )
            if lifecycle.task_store.has_live_task(target_execution_id):
                view = lifecycle.read_lifecycle_view(target_execution_id)
                assignments = view.child_assignments
                results = {
                    item.assignment_id: item for item in view.child_results
                }
                final_rows = {}
            else:
                assignments = ()
                results = {}
                final_rows = {
                    item.assignment_id: {
                        "assignment_id": item.assignment_id,
                        "child_name": item.child_name_snapshot.display_name(),
                        "delegated_objective": None,
                        "work_disposition": item.terminal_disposition.value,
                        "delivery_state": item.delivery_state.value,
                        "resource_state": item.resource_state.value,
                        "parent_review": item.parent_review.value,
                        "result_available": True,
                        "result": self._contribution_result_payload(item),
                        "status_sha256": canonical_sha256(item),
                        "source": "immutable_final_ledger",
                    }
                    for item in final.child_contributions
                }
            for settlement in final_store.list_post_final_child_results(
                target_execution_id
            ):
                results[settlement.assignment_id] = settlement.child_result
                late_assignments[settlement.assignment_id] = (
                    settlement.terminal_assignment
                )
                if not assignments:
                    assignment = settlement.terminal_assignment
                    final_rows[assignment.assignment_id] = {
                        "assignment_id": assignment.assignment_id,
                        "child_name": assignment.child_name_lease.name_snapshot.display_name(),
                        "delegated_objective": assignment.delegated_objective,
                        "work_disposition": assignment.work_disposition.value,
                        "delivery_state": assignment.delivery_state.value,
                        "resource_state": assignment.resource_state.value,
                        "parent_review": assignment.parent_review.value,
                        "result_available": True,
                        "result": self._result_payload(settlement.child_result),
                        "status_sha256": canonical_sha256(assignment),
                        "source": "post_final_child_settlement",
                    }
            if assignments and late_assignments:
                assignments = tuple(
                    late_assignments.get(item.assignment_id, item)
                    for item in assignments
                )
        rows = []
        for assignment in sorted(assignments, key=lambda item: item.assignment_id):
            result = results.get(assignment.assignment_id)
            rows.append(
                {
                    "assignment_id": assignment.assignment_id,
                    "child_name": assignment.child_name_lease.name_snapshot.display_name(),
                    "delegated_objective": assignment.delegated_objective,
                    "work_disposition": assignment.work_disposition.value,
                    "delivery_state": assignment.delivery_state.value,
                    "resource_state": assignment.resource_state.value,
                    "parent_review": assignment.parent_review.value,
                    "result_available": result is not None,
                    "result": (
                        None if result is None else self._result_payload(result)
                    ),
                    "status_sha256": canonical_sha256(assignment),
                    "source": (
                        "post_final_child_settlement"
                        if assignment.assignment_id in late_assignments
                        else "live_child_assignment"
                    ),
                }
            )
        rows.extend(final_rows[key] for key in sorted(final_rows))
        if len(rows) > CHILD_COORDINATION_MAX_ASSIGNMENTS:
            raise ChildCoordinationToolError(
                "Child assignment list exceeds the bounded tool projection"
            )
        return sequence, rows

    def _execute(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
        allow_wait: bool,
    ) -> ToolBackendOutcome:
        if (
            request.descriptor_ref != self.descriptor_ref
            or request.descriptor_sha256 != self._descriptor.descriptor_sha256
        ):
            raise ChildCoordinationToolError("backend request descriptor differs")
        if self._current is None:
            self._authorities()
        started = self._monotonic()
        error = None
        state = ToolAttemptState.SUCCEEDED
        try:
            context.raise_if_cancelled()
            try:
                payload = self._read_payload(request, context=context, allow_wait=allow_wait)
            except _ChildRequestFailure as failure:
                state = ToolAttemptState.FAILED
                error = ErrorEnvelope(
                    code=failure.code,
                    message=str(failure),
                    retryable=False,
                    details={"descriptor_ref": self.descriptor_ref},
                )
                payload = {"failure_code": failure.code, "message": str(failure)}
            context.raise_if_cancelled()
        except ToolExecutionCancelled as cancelled:
            if self._current is None or not allow_wait or request.arguments.get("action") != "wait":
                raise
            # An interrupted local read has no unknown external effect to reconcile.
            state = ToolAttemptState.CANCELLED
            error = ErrorEnvelope(
                code=cancelled.code,
                message="Child coordination wait was cancelled",
                retryable=False,
                details={"descriptor_ref": self.descriptor_ref},
            )
            payload = {"failure_code": error.code, "message": error.message}
        return self._known_outcome(request, payload=payload, error=error, state=state, started=started)

    def _read_payload(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
        allow_wait: bool,
    ) -> dict[str, object]:
        arguments = request.arguments
        action = arguments.get("action")
        if not isinstance(action, str) or action not in {"list", "status", "read", "wait"}:
            raise _ChildRequestFailure("invalid_action", "unknown Child coordination action")
        assignment_id = arguments.get("assignment_id")
        target_execution_id = arguments.get(
            "task_execution_id", request.execution_id
        )
        if not isinstance(target_execution_id, str) or not target_execution_id:
            raise _ChildRequestFailure("invalid_target", "task_execution_id is invalid")
        if (
            "assignment_id" in arguments or action in {"status", "read"}
        ) and (not isinstance(assignment_id, str) or not assignment_id):
            raise _ChildRequestFailure(
                "invalid_assignment", "assignment_id must be a non-empty string for status or read"
            )
        after_sequence = arguments.get("after_sequence")
        timeout_ms = arguments.get("timeout_ms", CHILD_COORDINATION_MAX_WAIT_MS)
        if action == "wait" and (
            ("after_sequence" in arguments and (
                not isinstance(after_sequence, int)
                or isinstance(after_sequence, bool)
                or after_sequence < 0
            ))
            or not isinstance(timeout_ms, int)
            or isinstance(timeout_ms, bool)
            or not 0 <= timeout_ms <= CHILD_COORDINATION_MAX_WAIT_MS
        ):
            raise _ChildRequestFailure("invalid_wait_bounds", "wait bounds are invalid")
        if self._current is not None and action == "wait":
            sequence, rows, timed_out = self._wait_current(
                requester_execution_id=request.execution_id, target_execution_id=target_execution_id,
                after_sequence=after_sequence, timeout_ms=timeout_ms, context=context, allow_wait=allow_wait,
            )
        else:
            sequence, rows = self._snapshot(
                requester_execution_id=request.execution_id,
                target_execution_id=target_execution_id,
            )
            timed_out = False
        if self._current is None and action == "wait":
            if after_sequence is None:
                after_sequence = sequence
            timeout_ms = min(timeout_ms, context.remaining_timeout_ms())
            deadline = self._monotonic() + (timeout_ms / 1_000)
            scheduler = self._authorities()[1]
            while allow_wait and sequence <= after_sequence and not context.is_cancelled():
                remaining = deadline - self._monotonic()
                if remaining <= 0:
                    timed_out = True
                    break
                revision = scheduler.snapshot().revision
                scheduler.wait_for_change(after_revision=revision, timeout_seconds=min(remaining, 1.0))
                sequence, rows = self._snapshot(
                    requester_execution_id=request.execution_id,
                    target_execution_id=target_execution_id,
                )
            if not allow_wait and sequence <= after_sequence:
                timed_out = True
        selected = rows
        if isinstance(assignment_id, str):
            selected = [
                item for item in rows if item["assignment_id"] == assignment_id
            ]
            if action in {"status", "read"} and not selected:
                raise _ChildRequestFailure("assignment_not_found", "Child assignment does not exist")
        if action in {"list", "status", "wait"}:
            selected = [
                {
                    key: value
                    for key, value in item.items()
                    if key != "result"
                    and not (action in {"list", "wait"} and key == "delegated_objective")
                }
                for item in selected
            ]
        return {
            "action": action,
            "task_execution_id": target_execution_id,
            "sequence": sequence,
            "timed_out": timed_out,
            "assignments": selected,
        }

    def _known_outcome(
        self,
        request: ToolBackendRequest,
        *,
        payload: dict[str, object],
        error: ErrorEnvelope | None,
        state: ToolAttemptState,
        started: float,
    ) -> ToolBackendOutcome:
        completed_at = self._wall_clock_ms()
        elapsed_ms = max(0, int((self._monotonic() - started) * 1_000))
        payload_bytes = canonical_json_bytes(payload)
        payload_sha256 = hashlib.sha256(payload_bytes).hexdigest()
        receipt_values = {
            "descriptor_ref": self.descriptor_ref,
            "request_sha256": request.request_sha256,
            "payload_sha256": payload_sha256,
            "completed_at_unix_ms": completed_at,
        }
        receipt_sha = canonical_sha256(receipt_values)
        receipt_ref = "child-coordination-receipt:" + receipt_sha
        usage = MeasuredBudgetVector.known_zero(
            wall_time_ms=elapsed_ms,
            active_time_ms=elapsed_ms,
            tool_cost_units=1,
            artifact_bytes=0,
            step_working_set_bytes=len(payload_bytes),
        )
        provenance_values = {
            "schema_version": "1.0",
            "authority_ref": CHILD_COORDINATION_EXECUTION_AUTHORITY_REF,
            "source_kind": MeasurementSourceKind.TOOL_RECEIPT,
            "source_receipt_ref": receipt_ref,
            "source_receipt_sha256": receipt_sha,
            "attempt_ref": request.attempt_ref,
            "generation": request.generation,
            "method_ref": "workbench.child.coordination.local-receipt.v1",
            "measured_at_unix_ms": completed_at,
            "cumulative": True,
        }
        provenance = create_with_digests(
            MeasurementProvenance, digest_fields=("provenance_sha256",),
            **provenance_values,
        )
        return ToolBackendOutcome.create(
            attempt_ref=request.attempt_ref,
            result_ref="child-coordination-result:" + payload_sha256,
            state=state,
            disposition=ToolExecutionDisposition.EXECUTED_NO_EFFECT,
            executed=True,
            effect=False,
            effect_ref=None,
            outcome_known=True,
            retryable=False,
            retry_after_unix_ms=None,
            receipt_ref=receipt_ref,
            responsibility_receipt_ref=None,
            measurement_responsibility_receipt_ref=None,
            payload=payload,
            media_type="application/json",
            encoding=ArtifactEncoding.CANONICAL_JSON,
            cumulative_usage=usage,
            measurement_provenance=(provenance,),
            error=error,
            completed_at_unix_ms=completed_at,
        )


class ChildCoordinationBackendIdentityAuthority:
    authority_ref = CHILD_COORDINATION_EXECUTION_AUTHORITY_REF

    def __init__(
        self,
        *,
        descriptor: UnifiedToolDescriptor,
        backend: ChildCoordinationToolBackend,
    ) -> None:
        self._descriptor = descriptor
        self._backend = backend

    def verify_backend_identity(
        self,
        *,
        descriptor: UnifiedToolDescriptor,
        backend: object,
    ) -> bool:
        return bool(
            type(backend) is ChildCoordinationToolBackend
            and backend is self._backend
            and descriptor == self._descriptor
            and backend._descriptor == descriptor
        )


@dataclass(frozen=True, slots=True)
class ChildCoordinationToolComponents:
    descriptor: UnifiedToolDescriptor
    profile: ToolAttemptReservationProfile
    backend: ChildCoordinationToolBackend
    authority: ChildCoordinationBackendIdentityAuthority


def create_child_coordination_tool_components(
    *,
    checked_at_unix_ms: int,
) -> ChildCoordinationToolComponents:
    descriptor = create_child_coordination_descriptor(
        checked_at_unix_ms=checked_at_unix_ms
    )
    backend = ChildCoordinationToolBackend(descriptor=descriptor)
    return ChildCoordinationToolComponents(
        descriptor=descriptor,
        profile=create_child_coordination_profile(descriptor),
        backend=backend,
        authority=ChildCoordinationBackendIdentityAuthority(
            descriptor=descriptor,
            backend=backend,
        ),
    )


__all__ = [
    "CHILD_COORDINATION_DESCRIPTOR_REF",
    "CHILD_COORDINATION_EXECUTION_AUTHORITY_REF",
    "CHILD_COORDINATION_MAX_WAIT_MS",
    "ChildCoordinationBackendIdentityAuthority",
    "ChildCoordinationToolBackend",
    "ChildCoordinationToolComponents",
    "ChildCoordinationToolError",
    "create_child_coordination_descriptor",
    "create_child_coordination_profile",
    "create_child_coordination_tool_components",
]
