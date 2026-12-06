from __future__ import annotations

import hashlib
import json
from dataclasses import dataclass
from pathlib import Path


from core.yichen_llm_workbench.v2.children import (
    ChildBudgetCompensation,
    ChildBudgetCompensationDisposition,
    ChildBudgetClosure,
    ChildBudgetReservation,
    ChildBudgetReservationFailure,
    ChildCompletionReport,
    ChildCompletionSource,
    ChildDispatchReceipt,
    ChildDurableSourceHead,
    ChildModelRoute,
    ChildResultConsumeAuthorization,
    ChildRuntimeCancelReceipt,
    ChildRuntimeCleanupReceipt,
    ChildRuntimeLaunchAbortReason,
    ChildRuntimeLaunchAbortReceipt,
    ChildRuntimeLease,
    ChildRuntimeObservation,
    ChildRuntimeObservationState,
    ChildSpawnRequest,
)
from core.yichen_llm_workbench.v2.budget import (
    FuseRecord,
    RemainingBudgetVector,
)
from core.yichen_llm_workbench.v2.completion_outbox import (
    CompletionNotificationReceipt,
)
from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    AgentExecutionOwner,
    BudgetVector,
    CHILD_FRAMEWORK_USAGE_METHOD_V4,
    ChildAllocationProposal,
    ChildWorkDisposition,
    CleanupTargetKind,
    ParentReviewDisposition,
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.measurements import (
    FRAMEWORK_BUDGET_DIMENSIONS,
    MeasuredBudgetVector,
)
from core.yichen_llm_workbench.v2.delegation import (
    B08BarrierVerifier,
    B08DomainVerifier,
    ChildDelegationController,
)
from core.yichen_llm_workbench.v2.lifecycle import (
    BarrierDomainEvidence,
    CHILD_CONTROLLER_AUTHORITY_REF,
    LifecycleController,
    _LIFECYCLE_INTERNAL_CAPABILITY,
)
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog
from core.yichen_llm_workbench.v2.store import (
    IdentityAllocator,
    TaskExecutionStore,
)
from core.yichen_llm_workbench.v2.store.final_records import FinalLedgerStore
from tests.yichen_llm_workbench.v2.test_finalization import _candidate
from tests.yichen_llm_workbench.v2.test_lifecycle import _active_task


class _Clock:
    def __init__(self, value: int = 1_777_000_000_100) -> None:
        self.value = value

    def __call__(self) -> int:
        self.value += 1
        return self.value

    def read_current_time_unix_ms(self, task_execution_id: str) -> int:
        del task_execution_id
        return self()


def _mutable_json(value) -> dict[str, object]:
    return json.loads(canonical_json_bytes(value))


class _BudgetPort:
    def __init__(self, clock: _Clock) -> None:
        self.clock = clock
        self.reservations: dict[str, ChildBudgetReservation] = {}
        self.reservation_failures: dict[
            str,
            ChildBudgetReservationFailure,
        ] = {}
        self.dispatches: dict[str, ChildDispatchReceipt] = {}
        self.closures: dict[str, ChildBudgetClosure] = {}
        self.compensations: dict[str, ChildBudgetCompensation] = {}
        self.fuses: dict[str, FuseRecord] = {}
        self.owners: dict[str, tuple[object, object]] = {}
        self.reserve_calls = 0
        self.fail_after_first_reserve = False
        self.fail_reserve_permanently = False
        self.fail_compensation_once = False
        self.fail_dispatch_after_record_once = False

    def reserve(
        self,
        *,
        parent_main,
        child,
        assignment_id,
        requested,
        idempotency_key,
        reserved_at_unix_ms,
    ) -> ChildBudgetReservation:
        existing = self.reservations.get(assignment_id)
        if existing is not None:
            if self.owners.get(assignment_id) != (parent_main, child):
                raise RuntimeError("simulated foreign tranche owner")
            return existing
        existing_failure = self.reservation_failures.get(assignment_id)
        if existing_failure is not None:
            if not self.verify_reservation_failure(
                failure=existing_failure,
                parent_main=parent_main,
                child=child,
                assignment_id=assignment_id,
                requested=requested,
                idempotency_key=idempotency_key,
            ):
                raise RuntimeError("simulated conflicting tranche rejection")
            raise RuntimeError("simulated permanent tranche rejection")
        if self.fail_reserve_permanently:
            expected_owner = (parent_main, child)
            existing_owner = self.owners.get(assignment_id)
            if existing_owner is not None and existing_owner != expected_owner:
                raise RuntimeError("simulated foreign tranche owner")
            self.owners[assignment_id] = expected_owner
            receipt_values = {
                "task_execution_id": parent_main.task_execution_id,
                "assignment_id": assignment_id,
                "parent_main": parent_main,
                "child": child,
                "requested": requested,
                "reservation_idempotency_key": idempotency_key,
                "source_head": self.source_head(
                    task_execution_id=parent_main.task_execution_id
                ),
                "failed_at_unix_ms": reserved_at_unix_ms,
            }
            receipt_digest_values = {
                **receipt_values,
                "parent_main": parent_main.model_dump(mode="json"),
                "child": child.model_dump(mode="json"),
                "requested": requested.model_dump(mode="json"),
                "source_head": receipt_values["source_head"].model_dump(mode="json"),
            }
            self.reservation_failures[assignment_id] = (
                ChildBudgetReservationFailure(
                    **receipt_values,
                    failure_receipt_ref=(
                        "b06-reserve-failure-"
                        + canonical_sha256(receipt_digest_values)
                    ),
                )
            )
            raise RuntimeError("simulated permanent tranche rejection")
        self.reserve_calls += 1
        result = ChildBudgetReservation(
            task_execution_id=parent_main.task_execution_id,
            assignment_id=assignment_id,
            reservation_id=f"budget-{assignment_id}",
            reservation_sha256=canonical_sha256(
                {
                    "assignment_id": assignment_id,
                    "requested": requested.model_dump(mode="json"),
                }
            ),
            granted=requested,
            reserved_at_unix_ms=reserved_at_unix_ms,
        )
        self.reservations[assignment_id] = result
        self.owners[assignment_id] = (parent_main, child)
        if self.fail_after_first_reserve:
            self.fail_after_first_reserve = False
            raise RuntimeError("simulated response loss after tranche reservation")
        return result

    def reservation_for_assignment(
        self,
        *,
        parent_main,
        child,
        assignment_id,
    ) -> ChildBudgetReservation | None:
        if self.owners.get(assignment_id) != (parent_main, child):
            return None
        return self.reservations.get(assignment_id)

    def reservation_failure_for_assignment(
        self,
        *,
        parent_main,
        child,
        assignment_id,
        requested,
        idempotency_key,
    ) -> ChildBudgetReservationFailure | None:
        failure = self.reservation_failures.get(assignment_id)
        if failure is None or not self.verify_reservation_failure(
            failure=failure,
            parent_main=parent_main,
            child=child,
            assignment_id=assignment_id,
            requested=requested,
            idempotency_key=idempotency_key,
        ):
            return None
        return failure

    def verify_reservation_failure(
        self,
        *,
        failure,
        parent_main,
        child,
        assignment_id,
        requested,
        idempotency_key,
    ) -> bool:
        return bool(
            self.reservation_failures.get(assignment_id) == failure
            and self.owners.get(assignment_id) == (parent_main, child)
            and failure.task_execution_id == parent_main.task_execution_id
            and failure.assignment_id == assignment_id
            and failure.parent_main == parent_main
            and failure.child == child
            and failure.requested == requested
            and failure.reservation_idempotency_key == idempotency_key
        )

    def source_head(self, *, task_execution_id: str) -> ChildDurableSourceHead:
        assignment_ids = tuple(
            sorted(
                assignment_id
                for assignment_id, owners in self.owners.items()
                if owners[0].task_execution_id == task_execution_id
            )
        )
        values = {
            "task_execution_id": task_execution_id,
            "reservations": [
                self.reservations[item].model_dump(mode="json")
                for item in assignment_ids
                if item in self.reservations
            ],
            "reservation_failures": [
                self.reservation_failures[item].model_dump(mode="json")
                for item in assignment_ids
                if item in self.reservation_failures
            ],
            "dispatches": [
                self.dispatches[item].model_dump(mode="json")
                for item in assignment_ids
                if item in self.dispatches
            ],
            "closures": [
                self.closures[item].model_dump(mode="json")
                for item in assignment_ids
                if item in self.closures
            ],
            "compensations": [
                self.compensations[item].model_dump(mode="json")
                for item in assignment_ids
                if item in self.compensations
            ],
        }
        return ChildDurableSourceHead(
            sequence=sum(
                len(value)
                for key, value in values.items()
                if key != "task_execution_id"
            ),
            head_sha256=canonical_sha256(values),
        )

    def compensate_unpublished(
        self,
        *,
        parent_main,
        child,
        assignment_id,
        reservation,
        reservation_idempotency_key,
        compensation_intent_ref,
        reason,
        idempotency_key,
        compensated_at_unix_ms,
    ) -> ChildBudgetCompensation:
        del (
            reservation_idempotency_key,
            compensation_intent_ref,
            reason,
            idempotency_key,
        )
        existing = self.compensations.get(assignment_id)
        if existing is not None:
            return existing
        if self.fail_compensation_once:
            self.fail_compensation_once = False
            raise RuntimeError("simulated unpublished compensation response loss")
        durable = self.reservations.get(assignment_id)
        if reservation is not None and durable != reservation:
            raise RuntimeError("foreign unpublished tranche")
        disposition = (
            ChildBudgetCompensationDisposition.COMPENSATED
            if durable is not None
            else ChildBudgetCompensationDisposition.NOT_RESERVED
        )
        result = ChildBudgetCompensation(
            task_execution_id=parent_main.task_execution_id,
            assignment_id=assignment_id,
            reservation_id=(durable.reservation_id if durable is not None else None),
            reservation_sha256=(
                durable.reservation_sha256 if durable is not None else None
            ),
            disposition=disposition,
            compensation_receipt_ref=f"budget-compensation-{assignment_id}",
            budget_state_sha256=canonical_sha256(
                {
                    "assignment_id": assignment_id,
                    "reservation": (
                        durable.model_dump(mode="json")
                        if durable is not None
                        else None
                    ),
                    "closed": True,
                }
            ),
            budget_state_revision=len(self.compensations) + 1,
            budget_closed=True,
            compensated_at_unix_ms=compensated_at_unix_ms,
        )
        self.owners.setdefault(assignment_id, (parent_main, child))
        self.compensations[assignment_id] = result
        return result

    def record_dispatch(
        self,
        *,
        reservation,
        runtime_lease,
        idempotency_key,
    ) -> ChildDispatchReceipt:
        del idempotency_key
        existing = self.dispatches.get(reservation.assignment_id)
        if existing is not None:
            return existing
        result = ChildDispatchReceipt(
            task_execution_id=reservation.task_execution_id,
            assignment_id=reservation.assignment_id,
            reservation_id=reservation.reservation_id,
            dispatch_receipt_ref=runtime_lease.launch_receipt_ref,
            dispatched_at_unix_ms=self.clock(),
        )
        self.dispatches[reservation.assignment_id] = result
        if self.fail_dispatch_after_record_once:
            self.fail_dispatch_after_record_once = False
            raise RuntimeError("simulated response loss after dispatch")
        return result

    def close(
        self,
        *,
        reservation,
        report,
        child_result_record_id,
        child_result_sha256,
        cleanup,
        idempotency_key,
    ) -> ChildBudgetClosure:
        del child_result_record_id, child_result_sha256, idempotency_key
        existing = self.closures.get(reservation.assignment_id)
        if existing is not None:
            return existing
        result = ChildBudgetClosure(
            task_execution_id=report.task_execution_id,
            assignment_id=reservation.assignment_id,
            reservation_id=reservation.reservation_id,
            settlement_ref=f"settlement-{reservation.assignment_id}",
            cleanup_receipt_refs=(cleanup.cleanup_receipt_ref,),
            outcome_unknown=not cleanup.outcome_known,
            responsibility_receipt_ref=cleanup.responsibility_receipt_ref,
            closed_at_unix_ms=self.clock(),
        )
        self.closures[reservation.assignment_id] = result
        return result

    def is_closed(self, *, task_execution_id: str, assignment_id: str) -> bool:
        del task_execution_id
        return assignment_id in self.closures or assignment_id in self.compensations

    def verify_dispatch(self, *, reservation, runtime_lease, receipt) -> bool:
        return bool(
            self.reservations.get(reservation.assignment_id) == reservation
            and self.dispatches.get(reservation.assignment_id) == receipt
            and receipt.dispatch_receipt_ref == runtime_lease.launch_receipt_ref
        )

    def verify_compensation(
        self,
        *,
        compensation,
        reservation,
        assignment_id,
    ) -> bool:
        return bool(
            self.compensations.get(assignment_id) == compensation
            and (
                reservation is None
                or self.reservations.get(assignment_id) == reservation
            )
        )

    def verify_closure(
        self,
        *,
        closure,
        reservation,
        report,
        result,
        cleanup,
    ) -> bool:
        del result
        return bool(
            self.closures.get(closure.assignment_id) == closure
            and self.reservations.get(closure.assignment_id) == reservation
            and closure.task_execution_id == report.task_execution_id
            and closure.cleanup_receipt_refs == (cleanup.cleanup_receipt_ref,)
        )

    def activate_fuse(self, execution_id: str) -> FuseRecord:
        existing = self.fuses.get(execution_id)
        if existing is not None:
            return existing
        values = {
            "fuse_ref": f"fuse-{execution_id}",
            "execution_id": execution_id,
            "reason": "test root fuse",
            "triggering_dimensions": ("wall_time_ms",),
            "root_remaining_at_fuse": RemainingBudgetVector.unknown_all(),
            "activated_at_unix_ms": self.clock(),
            "activated_by_controller": True,
        }
        digest_values = {
            **values,
            "triggering_dimensions": list(values["triggering_dimensions"]),
            "root_remaining_at_fuse": values[
                "root_remaining_at_fuse"
            ].model_dump(mode="json"),
        }
        fuse = FuseRecord(**values, fuse_sha256=canonical_sha256(digest_values))
        self.fuses[execution_id] = fuse
        return fuse

    def verify_fuse(self, *, task_execution_id: str, fuse: FuseRecord) -> bool:
        return self.fuses.get(task_execution_id) == fuse


def _framework_child_measurement() -> MeasuredBudgetVector:
    framework_values = {
        dimension: 0
        for dimension in FRAMEWORK_BUDGET_DIMENSIONS
    }
    return MeasuredBudgetVector.from_framework_usage(**framework_values)


class _RuntimePort:
    def __init__(self, clock: _Clock) -> None:
        self.clock = clock
        self.leases: dict[tuple[str, int], ChildRuntimeLease] = {}
        self.active: dict[str, ChildRuntimeLease] = {}
        self.observations: dict[str, ChildRuntimeObservationState] = {}
        self.launch_calls = 0
        self.max_active = 0
        self.fail_after_first_launch = False
        self.unknown_cleanup: set[str] = set()
        self.unknown_cancel: set[str] = set()
        self.runtime_present_cleanup: set[str] = set()
        self.foreign_cleanup_generation: set[str] = set()
        self.foreign_cleanup_session: set[str] = set()
        self.cancel_calls: list[tuple[str, int, str | None]] = []
        self.observation_receipts: dict[str, ChildRuntimeObservation] = {}
        self.cleanup_receipts: dict[str, ChildRuntimeCleanupReceipt] = {}
        self.cleanup_requests: dict[
            str,
            tuple[str, str, int, str | None],
        ] = {}
        self.cancel_receipts: dict[str, ChildRuntimeCancelReceipt] = {}
        self.launch_abort_receipts: dict[
            str,
            ChildRuntimeLaunchAbortReceipt,
        ] = {}

    def ensure_launched(self, request) -> ChildRuntimeLease:
        key = (request.context.assignment_id, request.generation)
        existing = self.leases.get(key)
        if existing is not None:
            self.active[existing.assignment_id] = existing
            return existing
        self.launch_calls += 1
        result = ChildRuntimeLease(
            task_execution_id=request.context.task_execution_id,
            assignment_id=request.context.assignment_id,
            child_identity=request.context.child_identity,
            session_id=f"child-session-{request.context.assignment_id}-{request.generation}",
            generation=request.generation,
            launch_receipt_ref=f"launch-{request.context.assignment_id}-{request.generation}",
            launch_request_sha256=canonical_sha256(request),
            launch_idempotency_key=request.launch_idempotency_key,
            requested_at_unix_ms=request.requested_at_unix_ms,
            launched_at_unix_ms=self.clock(),
        )
        self.leases[key] = result
        self.active[result.assignment_id] = result
        self.max_active = max(self.max_active, len(self.active))
        if self.fail_after_first_launch:
            self.fail_after_first_launch = False
            raise RuntimeError("simulated response loss after runtime launch")
        return result

    def abort_unstarted(self, request) -> ChildRuntimeLaunchAbortReceipt | None:
        assignment_id = request.context.assignment_id
        if (assignment_id, request.generation) in self.leases:
            return None
        existing = self.launch_abort_receipts.get(assignment_id)
        if existing is not None:
            return existing
        values = {
            "schema_version": "1.0",
            "task_execution_id": request.context.task_execution_id,
            "assignment_id": assignment_id,
            "attempted_generation": request.generation,
            "launch_abort_receipt_ref": f"launch-abort-{assignment_id}",
            "launch_request_sha256": canonical_sha256(request),
            "claimed_fact_sha256": canonical_sha256({"claim": assignment_id}),
            "spawn_request_sha256": canonical_sha256({"spawn": assignment_id}),
            "spawn_intent_sha256": canonical_sha256({"intent": assignment_id}),
            "authorization_sha256": canonical_sha256(
                {"authorization": assignment_id}
            ),
            "reason": ChildRuntimeLaunchAbortReason.PARENT_CANCELLED,
            "observed_head_sequence": 1,
            "observed_head_transaction_sha256": canonical_sha256(
                {"head": assignment_id}
            ),
            "provider_effect_absent": True,
            "outcome_known": True,
            "aborted_at_unix_ms": self.clock(),
        }
        receipt = ChildRuntimeLaunchAbortReceipt(
            **values,
            receipt_sha256=canonical_sha256(
                {
                    **values,
                    "reason": values["reason"].value,
                }
            ),
        )
        self.launch_abort_receipts[assignment_id] = receipt
        return receipt

    def verify_launch_abort(
        self,
        receipt: ChildRuntimeLaunchAbortReceipt,
        *,
        task_execution_id: str,
        assignment_id: str,
    ) -> bool:
        return bool(
            self.launch_abort_receipts.get(assignment_id) == receipt
            and receipt.task_execution_id == task_execution_id
            and receipt.assignment_id == assignment_id
        )

    def verify_launch(self, request, lease) -> bool:
        return bool(
            self.leases.get((lease.assignment_id, lease.generation)) == lease
            and lease.launch_request_sha256 == canonical_sha256(request)
            and lease.launch_idempotency_key == request.launch_idempotency_key
            and lease.requested_at_unix_ms == request.requested_at_unix_ms
        )

    def verify_dispatch(self, lease, receipt) -> bool:
        return bool(
            self.leases.get((lease.assignment_id, lease.generation)) == lease
            and receipt.assignment_id == lease.assignment_id
            and receipt.dispatch_receipt_ref == lease.launch_receipt_ref
        )

    def verify_completion(self, report: ChildCompletionReport) -> bool:
        lease = self.leases.get(
            (report.assignment_id, report.runtime_generation)
        )
        return bool(
            lease is not None
            and lease.child_identity == report.child_identity
            and lease.generation == report.runtime_generation
            and lease.session_id == report.runtime_session_id
            and report.source_receipt_ref
            == f"complete-{report.assignment_id}-{report.runtime_generation}"
        )

    def terminal_report(
        self,
        *,
        task_execution_id: str,
        assignment_id: str,
        expected_generation: int,
    ) -> ChildCompletionReport | None:
        del task_execution_id, assignment_id, expected_generation
        return None

    def observe(
        self,
        *,
        task_execution_id,
        assignment_id,
        expected_generation,
    ) -> ChildRuntimeObservation:
        state = self.observations.get(
            assignment_id,
            (
                ChildRuntimeObservationState.ACTIVE
                if assignment_id in self.active
                else ChildRuntimeObservationState.MISSING
            ),
        )
        lease = self.active.get(assignment_id)
        receipt = ChildRuntimeObservation(
            task_execution_id=task_execution_id,
            assignment_id=assignment_id,
            state=state,
            generation=expected_generation,
            session_id=lease.session_id if state is ChildRuntimeObservationState.ACTIVE and lease else None,
            observation_receipt_ref=f"observe-{assignment_id}-{expected_generation}",
            observed_at_unix_ms=self.clock(),
        )
        self.observation_receipts[receipt.observation_receipt_ref] = receipt
        return receipt

    def verify_observation(
        self,
        observation,
        *,
        task_execution_id,
        assignment_id,
        expected_generation,
    ) -> bool:
        return bool(
            self.observation_receipts.get(observation.observation_receipt_ref)
            == observation
            and observation.task_execution_id == task_execution_id
            and observation.assignment_id == assignment_id
            and observation.generation == expected_generation
        )

    def cleanup(
        self,
        *,
        task_execution_id,
        assignment_id,
        expected_generation,
        session_id,
    ) -> ChildRuntimeCleanupReceipt:
        if assignment_id not in self.runtime_present_cleanup:
            self.active.pop(assignment_id, None)
        unknown = bool(
            assignment_id in self.unknown_cleanup
            or assignment_id in self.runtime_present_cleanup
            or assignment_id in self.foreign_cleanup_generation
            or assignment_id in self.foreign_cleanup_session
        )
        measured_usage = _framework_child_measurement()
        receipt = ChildRuntimeCleanupReceipt(
            task_execution_id=task_execution_id,
            assignment_id=assignment_id,
            generation=(
                expected_generation + 1
                if assignment_id in self.foreign_cleanup_generation
                else expected_generation
            ),
            session_id=(
                f"foreign-{session_id}"
                if assignment_id in self.foreign_cleanup_session
                else session_id
            ),
            cleanup_receipt_ref=f"cleanup-{assignment_id}-{expected_generation}",
            runtime_absent=assignment_id not in self.runtime_present_cleanup,
            outcome_known=not unknown,
            responsibility_receipt_ref=(f"responsibility-{assignment_id}" if unknown else None),
            cleaned_at_unix_ms=self.clock(),
            measured_usage=measured_usage,
            measurement_method_ref=CHILD_FRAMEWORK_USAGE_METHOD_V4,
        )
        self.cleanup_receipts[receipt.cleanup_receipt_ref] = receipt
        self.cleanup_requests[receipt.cleanup_receipt_ref] = (
            task_execution_id,
            assignment_id,
            expected_generation,
            session_id,
        )
        return receipt

    def verify_cleanup(
        self,
        receipt,
        *,
        task_execution_id,
        assignment_id,
        expected_generation,
        session_id,
    ) -> bool:
        return bool(
            self.cleanup_receipts.get(receipt.cleanup_receipt_ref) == receipt
            and self.cleanup_requests.get(receipt.cleanup_receipt_ref)
            == (
                task_execution_id,
                assignment_id,
                expected_generation,
                session_id,
            )
        )

    def cancel(
        self,
        *,
        task_execution_id,
        assignment_id,
        expected_generation,
        session_id,
    ) -> ChildRuntimeCancelReceipt:
        self.cancel_calls.append((assignment_id, expected_generation, session_id))
        self.active.pop(assignment_id, None)
        unknown = assignment_id in self.unknown_cancel
        receipt = ChildRuntimeCancelReceipt(
            task_execution_id=task_execution_id,
            assignment_id=assignment_id,
            generation=expected_generation,
            session_id=session_id,
            cancel_receipt_ref=f"cancel-{assignment_id}",
            outcome_known=not unknown,
            responsibility_receipt_ref=(f"responsibility-cancel-{assignment_id}" if unknown else None),
            cancelled_at_unix_ms=self.clock(),
        )
        self.cancel_receipts[receipt.cancel_receipt_ref] = receipt
        return receipt

    def verify_cancel(
        self,
        receipt,
        *,
        task_execution_id,
        assignment_id,
        expected_generation,
        session_id,
    ) -> bool:
        return bool(
            self.cancel_receipts.get(receipt.cancel_receipt_ref) == receipt
            and receipt.task_execution_id == task_execution_id
            and receipt.assignment_id == assignment_id
            and receipt.generation == expected_generation
            and receipt.session_id == session_id
        )


class _Notifier:
    def __init__(self, clock: _Clock, *, fail: bool = False) -> None:
        self.clock = clock
        self.fail = fail
        self.calls: list[str] = []
        self.receipts: dict[str, CompletionNotificationReceipt] = {}

    def notify(self, envelope) -> CompletionNotificationReceipt:
        self.calls.append(envelope.assignment_id)
        if self.fail:
            raise RuntimeError("simulated notification loss")
        receipt = CompletionNotificationReceipt(
            envelope_id=envelope.envelope_id,
            assignment_id=envelope.assignment_id,
            delivery_receipt_ref=f"delivery-{envelope.assignment_id}",
            notified_at_unix_ms=self.clock(),
        )
        self.receipts[receipt.envelope_id] = receipt
        return receipt

    def verify_notification(self, envelope, receipt) -> bool:
        return bool(
            self.receipts.get(envelope.envelope_id) == receipt
            and receipt.envelope_id == envelope.envelope_id
            and receipt.assignment_id == envelope.assignment_id
        )


class _ArtifactAuthority:
    def __init__(self, task_store: TaskExecutionStore) -> None:
        self.task_store = task_store
        self.data_root = task_store.data_root

    def verify_report(self, report: ChildCompletionReport) -> bool:
        artifacts = tuple(
            dict.fromkeys(
                (
                    *report.artifacts,
                    *(artifact for effect in report.effects for artifact in effect.artifacts),
                )
            )
        )
        try:
            for artifact in artifacts:
                content = self.task_store.read_artifact(
                    report.task_execution_id,
                    artifact,
                )
                if (
                    len(content) != artifact.size_bytes
                    or hashlib.sha256(content).hexdigest() != artifact.sha256
                ):
                    return False
        except Exception:
            return False
        artifact_digests = {item.sha256 for item in artifacts}
        return bool(
            all(item.content_sha256 in artifact_digests for item in report.evidence)
            and all(
                effect.owner.task_execution_id == report.task_execution_id
                and effect.owner.identity == report.child_identity
                and effect.owner.assignment_id == report.assignment_id
                for effect in report.effects
            )
        )


class _AuthorizationPort:
    def __init__(self, lifecycle, composition_capability) -> None:
        self.lifecycle = lifecycle
        self.composition_capability = composition_capability
        self.consume_receipts: dict[str, ChildResultConsumeAuthorization] = {}

    def verify_spawn_authorization(
        self,
        *,
        request,
        authorization,
        view,
        trusted_now_unix_ms,
    ) -> bool:
        return self.lifecycle._verify_child_spawn_authorization(
            composition_capability=self.composition_capability,
            authorization=authorization,
            request=request,
            view=view,
            trusted_now_unix_ms=trusted_now_unix_ms,
        )

    def issue_consume(
        self,
        *,
        view,
        assignment_id,
        review,
        lease_fence,
        issued_at_unix_ms,
    ) -> ChildResultConsumeAuthorization:
        values = {
            "task_execution_id": view.execution_id,
            "assignment_id": assignment_id,
            "review": review.value,
            "main_owner": AgentExecutionOwner(
                task_execution_id=view.execution_id,
                identity=view.main_agent.identity,
            ),
            "main_session_id": lease_fence.session_id,
            "main_lease_id": lease_fence.lease_id,
            "lease_owner_ref": lease_fence.lease_owner_ref,
            "generation": view.generation,
            "predecessor_sequence": view.head_sequence,
            "predecessor_sha256": view.head_transaction_sha256,
            "lease_deadline_unix_ms": lease_fence.lease_deadline_unix_ms,
            "issued_at_unix_ms": issued_at_unix_ms,
            "authorization_receipt_ref": (
                f"consume-auth-{assignment_id}-{view.head_sequence}"
            ),
        }
        authorization = ChildResultConsumeAuthorization(
            **values,
            authorization_sha256=canonical_sha256(
                {
                    "schema_version": "1.0",
                    **values,
                    "main_owner": values["main_owner"].model_dump(mode="json"),
                }
            ),
        )
        self.consume_receipts[
            authorization.authorization_receipt_ref
        ] = authorization
        return authorization

    def verify_consume_authorization(
        self,
        *,
        authorization,
        view,
        assignment,
        trusted_now_unix_ms,
    ) -> bool:
        session = view.current_session
        return bool(
            self.consume_receipts.get(authorization.authorization_receipt_ref)
            == authorization
            and session is not None
            and authorization.task_execution_id == view.execution_id
            and authorization.assignment_id == assignment.assignment_id
            and authorization.main_owner.identity == view.main_agent.identity
            and authorization.main_session_id == session.session_id
            and authorization.main_lease_id == session.lease_id
            and authorization.lease_owner_ref == session.lease_owner_ref
            and authorization.generation == view.generation
            and authorization.predecessor_sequence == view.head_sequence
            and authorization.predecessor_sha256 == view.head_transaction_sha256
            and authorization.issued_at_unix_ms <= trusted_now_unix_ms
            and trusted_now_unix_ms < authorization.lease_deadline_unix_ms
        )


@dataclass
class _Stack:
    execution_id: str
    lifecycle: LifecycleController
    allocator: IdentityAllocator
    budget: _BudgetPort
    runtime: _RuntimePort
    notifier: _Notifier
    authorization: _AuthorizationPort
    artifact_authority: _ArtifactAuthority
    controller: ChildDelegationController
    clock: _Clock
    spawn_issuer: object
    main_lease_fence: object
    scheduler: object


def _stack(
    tmp_path: Path,
    *,
    notifier_fail: bool = False,
    slots: int = 3,
    parent_capability_refs: tuple[str, ...] = ("cap.read", "cap.write"),
) -> _Stack:
    execution_id, task_store, scheduler, _leases, fence = _active_task(tmp_path)
    clock = _Clock()
    allocator = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    budget = _BudgetPort(clock)
    runtime = _RuntimePort(clock)
    notifier = _Notifier(clock, fail=notifier_fail)
    barrier = B08BarrierVerifier(
        task_store=task_store,
        identity_allocator=allocator,
        budget_port=budget,
    )
    lifecycle = LifecycleController(
        task_store,
        barrier_evidence_verifiers={
            "child": barrier,
            "tool": lambda evidence, _view: evidence.closed and not evidence.open_obligation_refs,
        },
    )
    composition = lifecycle._issue_child_delegation_composition(
        _capability=_LIFECYCLE_INTERNAL_CAPABILITY,
        current_time_authority=clock,
    )
    authorization = _AuthorizationPort(
        lifecycle,
        composition.controller_capability,
    )
    artifact_authority = _ArtifactAuthority(task_store)
    name_catalog = NameCatalog.load_managed()

    def allowed_model_refs(_view):
        return ("model:child",)

    def route_resolver(model_ref):
        return ChildModelRoute(
            model_option_ref=model_ref,
            private_route_fingerprint=canonical_sha256({"model": model_ref}),
        )

    def parent_capabilities(_view):
        return parent_capability_refs

    def slot_limit(_view):
        return slots

    lifecycle._domain_mutation_verifiers[CHILD_CONTROLLER_AUTHORITY_REF] = (
        B08DomainVerifier(
            task_store,
            identity_allocator=allocator,
            name_catalog=name_catalog,
            budget_port=budget,
            runtime_port=runtime,
            authorization_port=authorization,
            artifact_authority=artifact_authority,
            notifier=notifier,
            allowed_model_refs=allowed_model_refs,
            route_resolver=route_resolver,
            parent_capabilities=parent_capabilities,
            slot_limit=slot_limit,
            current_time_authority=clock,
            _test_only=True,
        )
    )
    controller = ChildDelegationController(
        lifecycle=lifecycle,
        task_store=task_store,
        identity_allocator=allocator,
        name_catalog=name_catalog,
        budget_port=budget,
        runtime_port=runtime,
        authorization_port=authorization,
        artifact_authority=artifact_authority,
        notifier=notifier,
        allowed_model_refs=allowed_model_refs,
        route_resolver=route_resolver,
        parent_capabilities=parent_capabilities,
        _test_composition_capability=composition.controller_capability,
        _test_only=True,
        slot_limit=slot_limit,
        clock=clock,
        current_time_authority=clock,
    )
    return _Stack(
        execution_id=execution_id,
        lifecycle=lifecycle,
        allocator=allocator,
        budget=budget,
        runtime=runtime,
        notifier=notifier,
        authorization=authorization,
        artifact_authority=artifact_authority,
        controller=controller,
        clock=clock,
        spawn_issuer=composition.main_spawn_issuer,
        main_lease_fence=fence,
        scheduler=scheduler,
    )


def _verifier(
    stack: _Stack,
    *,
    allocator=None,
    budget=None,
) -> B08DomainVerifier:
    return B08DomainVerifier(
        stack.controller.task_store,
        identity_allocator=allocator or stack.allocator,
        name_catalog=stack.controller.name_catalog,
        budget_port=budget or stack.budget,
        runtime_port=stack.runtime,
        authorization_port=stack.authorization,
        artifact_authority=stack.artifact_authority,
        notifier=stack.notifier,
        allowed_model_refs=stack.controller.allowed_model_refs,
        route_resolver=stack.controller.route_resolver,
        parent_capabilities=stack.controller.parent_capabilities,
        slot_limit=stack.controller.slot_limit,
        current_time_authority=stack.clock,
        _test_only=True,
    )


def _spawn_request(
    stack: _Stack,
    number: int,
    *,
    assignment_id: str | None = None,
    capability_subset: tuple[str, ...] = ("cap.read",),
):
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    assignment = assignment_id or f"assignment-{number}"
    return ChildSpawnRequest(
        assignment_id=assignment,
        task_execution_id=stack.execution_id,
        proposed_by=AgentExecutionOwner(
            task_execution_id=stack.execution_id,
            identity=view.main_agent.identity,
        ),
        allocation=ChildAllocationProposal(
            candidate_ref=f"candidate-{number}",
            objective=f"Complete bounded child objective {number}.",
            completion_contract=AcceptanceContract(
                summary="Return one durable Child result.",
                criteria=("Commit the result before releasing resources.",),
            ),
            proposed_model_option_ref="model:child",
            selection_reason="Configured private Child route.",
            capability_subset=capability_subset,
            requested_tranche=BudgetVector(wall_time_ms=10, active_time_ms=5),
        ),
        capability_subset=capability_subset,
        proposed_at_unix_ms=stack.clock(),
    )


def _spawn(stack: _Stack, request: ChildSpawnRequest):
    authorization = stack.spawn_issuer.issue(
        request,
        lease_fence=stack.main_lease_fence,
        lease_owner_ref=stack.main_lease_fence.lease_owner_ref,
    )
    return stack.controller.spawn(request, authorization=authorization)


def _consume(
    stack: _Stack,
    assignment_id: str,
    review: ParentReviewDisposition,
):
    view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
    authorization = stack.authorization.issue_consume(
        view=view,
        assignment_id=assignment_id,
        review=review,
        lease_fence=stack.main_lease_fence,
        issued_at_unix_ms=stack.clock(),
    )
    return stack.controller.consume_result(
        execution_id=stack.execution_id,
        assignment_id=assignment_id,
        review=review,
        authorization=authorization,
    )


def _begin_cancel(stack: _Stack) -> None:
    stack.lifecycle.request_cancel(
        stack.execution_id,
        command_id="cancel-parent",
        reason="test parent cancellation",
        requested_by="test-caller",
        occurred_at_unix_ms=stack.clock(),
    )


def _record_other_barriers(stack: _Stack, *, suffix: str) -> None:
    for domain in ("tool",):
        view = stack.lifecycle.read_lifecycle_view(stack.execution_id)
        values = {
            "domain": domain,
            "task_execution_id": stack.execution_id,
            "generation": view.generation,
            "source_authority": f"test.{domain}",
            "source_sequence": view.head_sequence,
            "closed": True,
            "open_obligation_refs": (),
            "observed_at_unix_ms": stack.clock(),
        }
        stack.lifecycle.record_barrier_evidence(
            BarrierDomainEvidence(
                **values,
                evidence_sha256=canonical_sha256(
                    {**values, "open_obligation_refs": []}
                ),
            ),
            command_id=f"barrier-{domain}-{suffix}",
        )


def _complete(stack: _Stack, assignment_id: str, *, disposition=ChildWorkDisposition.COMPLETED):
    return stack.controller.complete(
        _completion_report(stack, assignment_id, disposition=disposition)
    )


def _completion_report(
    stack: _Stack,
    assignment_id: str,
    *,
    disposition=ChildWorkDisposition.COMPLETED,
) -> ChildCompletionReport:
    assignment = next(
        item
        for item in stack.lifecycle.read_lifecycle_view(stack.execution_id).child_assignments
        if item.assignment_id == assignment_id
    )
    measured_usage = _framework_child_measurement()
    return ChildCompletionReport(
            task_execution_id=stack.execution_id,
            assignment_id=assignment_id,
            child_identity=assignment.child_identity,
            runtime_generation=assignment.current_generation,
            runtime_session_id=assignment.current_session_id,
            completion_source=ChildCompletionSource.CHILD_RUNTIME,
            source_receipt_ref=(
                f"complete-{assignment_id}-{assignment.current_generation}"
            ),
            terminal_disposition=disposition,
            conclusion_summary=f"Durable result for {assignment_id}.",
            budget_consumed=BudgetVector(**measured_usage.known_values()),
            budget_refunded=BudgetVector(),
            measured_usage=measured_usage,
            measurement_method_ref=CHILD_FRAMEWORK_USAGE_METHOD_V4,
            reported_at_unix_ms=stack.clock(),
    )


def _publish_parent_final_with_detached_children(
    stack: _Stack,
    assignments,
    *,
    suffix: str,
):
    stack.controller.record_child_barrier(
        execution_id=stack.execution_id,
        command_id=f"barrier-child-{suffix}",
    )
    _record_other_barriers(stack, suffix=suffix)
    finalizing = stack.lifecycle.enter_finalizing(
        stack.execution_id,
        command_id=f"enter-finalizing-{suffix}",
        occurred_at_unix_ms=stack.clock(),
        allow_unclosed_children=True,
    )
    final_store = stack.controller.final_store
    assert type(final_store) is FinalLedgerStore
    candidate = _candidate(
        final_store,
        finalizing,
        unclosed_child_assignment_ids=tuple(
            assignment.assignment_id for assignment in assignments
        ),
    )
    final_store.prepare_final_candidate(
        candidate,
        task_store=stack.controller.task_store,
        lifecycle_controller=stack.lifecycle,
    )
    stack.lifecycle.commit_terminal_from_final_candidate(
        stack.execution_id,
        final_store=final_store,
        candidate_id=candidate.candidate_id,
        command_id=candidate.terminal_command_id,
    )
    final = final_store.promote_final_candidate(
        execution_id=stack.execution_id,
        candidate_id=candidate.candidate_id,
        task_store=stack.controller.task_store,
    )
    # This helper drives immutable promotion directly instead of the production
    # finalizer. Mirror its completed Main/session physical cleanup so only the
    # explicitly detached Child liabilities remain.
    for target in final.pending_cleanup_targets:
        if target.target_kind in {
            CleanupTargetKind.TASK_EXECUTION,
            CleanupTargetKind.NAME_LEASE,
        }:
            continue
        final_store.complete_cleanup_target(
            final_record_id=final.final_record_id,
            target_ref=target.target_ref,
            committed_at_unix_ms=max(stack.clock(), final.finalized_at_unix_ms),
        )
    return final








































































