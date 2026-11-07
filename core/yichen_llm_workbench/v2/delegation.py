from __future__ import annotations

import hashlib
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Literal

from pydantic import Field, JsonValue, model_serializer, model_validator

from .accepted_domain_payload import remember_domain_payload
from .generated_digests import create_with_digests
from .store.projections import projection_event_value
from .children import (
    ChildArtifactAuthorityPort,
    ChildAuthorizationVerifierPort,
    ChildBudgetCompensation,
    ChildBudgetCompensationDisposition,
    ChildBudgetClosure,
    ChildBudgetReservation,
    ChildBudgetReservationFailure,
    ChildCompletionReceipt,
    ChildCompletionReport,
    ChildCompletionSource,
    ChildCurrentTimeAuthorityPort,
    ChildDispatchReceipt,
    ChildDurableSourceHead,
    ChildInputEnvelope,
    ChildModelRoute,
    ChildFuseReconciliationAuthorization,
    ChildResultConsumeAuthorization,
    ChildRuntimeCancelReceipt,
    ChildRuntimeCleanupReceipt,
    ChildRuntimeLaunchAbortReceipt,
    ChildRuntimeLaunchNotExecutedError,
    ChildRuntimeContext,
    ChildRuntimeLaunchRequest,
    ChildRuntimeLease,
    ChildRuntimeObservation,
    ChildRuntimeObservationState,
    ChildRuntimePort,
    ChildSlotReservation,
    ChildSpawnAuthorization,
    ChildSpawnRequest,
    ChildTranchePort,
    ChildWaitOutcome,
)
from .budget import (
    BudgetGovernor,
    BudgetLimitVector,
    BudgetReservation,
    ChildClosureVerification,
    ChildSettlementRequest,
    ChildTerminalEvidence,
    ChildTrancheRequest,
    ChildTrancheReservationFailureRecord,
    DispatchAccountingRequest,
    DispatchBindingVerification,
    FuseRecord,
    ReservationKind,
    ReservationTerminalState,
    SettlementDisposition,
    SettlementRequest,
    UnpublishedChildTrancheCompensationRequest,
    UnpublishedChildTrancheCompensationVerification,
    binding_from_view,
)
from .completion_outbox import (
    COMPLETION_ENQUEUED_EVENT,
    COMPLETION_NOTIFIED_EVENT,
    CompletionEnvelope,
    CompletionNotificationReceipt,
    CompletionNotifier,
    read_completion_outbox,
)
from .contracts import (
    AgentExecutionOwner,
    ArtifactRef,
    BudgetVector,
    CHILD_FRAMEWORK_USAGE_METHOD_V4,
    CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3,
    ChildAssignment,
    ChildDeliveryState,
    ChildResourceState,
    ChildResultRecord,
    ChildWorkDisposition,
    ParentReviewDisposition,
    TaskLifecycleState,
    WorkbenchV2Contract,
    canonical_json_bytes,
    canonical_sha256,
    validate_child_terminal_measurement,
)
from .identity_contracts import (
    REFERENCE_PATTERN,
    AgentKind,
    NameLeaseKind,
    NameLeaseReleaseReason,
    NameLeaseState,
)
from .lifecycle import (
    CHILD_CONTROLLER_AUTHORITY_REF,
    BarrierDomainEvidence,
    ChildLifecycleWriterPort,
    DomainMutationFact,
    LifecycleConflictError,
    LifecycleController,
    LifecycleView,
    PerTaskMutationProposal,
    _CrossProcessFileLock,
)
from .name_catalog import NameCatalog, NamePool
from .measurements import (
    FRAMEWORK_BUDGET_DIMENSIONS,
    MeasuredBudgetVector,
    UsageMeasurementBindingVerification,
    add_known_usage,
)
from .store import (
    CHILD_ASSIGNMENT_SNAPSHOT_EVENT,
    CHILD_RESULT_SNAPSHOT_EVENT,
    INBOX_CONSUMED_EVENT,
    INBOX_UPSERT_EVENT,
    IdentityAllocator,
    FinalLedgerStore,
    IdentityReservation,
    NameLeaseReleaseFact,
    NamePoolExhaustedError,
    StoreError,
    TaskExecutionStore,
    UnpublishedChildCompensationFact,
)
from .timing_diagnostics import timing_span


SPAWN_INTENT_EVENT = "b08.spawn.intent"
SPAWN_PREPARED_EVENT = "b08.spawn.prepared"
SPAWN_SLOT_RELEASED_EVENT = "b08.spawn.slot_released"
SPAWN_ABORTED_EVENT = "b08.spawn.aborted"
SPAWN_COMPENSATED_EVENT = "b08.spawn.compensated"
SPAWN_COMPENSATION_INTENT_EVENT = "b08.spawn.compensation_intent"
IDENTITY_RESERVED_EVENT = "b08.identity.reserved"
BUDGET_RESERVED_EVENT = "b08.budget.reserved"
RUNTIME_LAUNCHED_EVENT = "b08.runtime.launched"
RUNTIME_LAUNCH_ABORTED_EVENT = "b08.runtime.launch_aborted"
DISPATCH_RECORDED_EVENT = "b08.runtime.dispatch_recorded"
RESULT_INTENT_EVENT = "b08.result.intent"
RUNTIME_CLEANED_EVENT = "b08.runtime.cleaned"
RUNTIME_CLEANUP_REJECTED_EVENT = "b08.runtime.cleanup_rejected"
RUNTIME_OBSERVED_EVENT = "b08.runtime.observed"
RUNTIME_CANCELLED_EVENT = "b08.runtime.cancelled"
BUDGET_CLOSED_EVENT = "b08.budget.closed"
RESULT_CONSUME_AUTHORIZED_EVENT = "b08.result.consume_authorized"
FUSE_RECONCILIATION_AUTHORIZED_EVENT = "b08.fuse.reconciliation_authorized"
CANCEL_RECONCILIATION_AUTHORIZED_EVENT = "b08.cancel.reconciliation_authorized"


class B08Error(RuntimeError):
    code = "llm.workbench.v2.child_error"


class ChildCapacityError(B08Error):
    code = "llm.workbench.v2.child_capacity_exhausted"
    retryable = True


class ChildDelegationDisabledError(B08Error):
    code = "llm.workbench.v2.child_delegation_disabled"
    retryable = False


class ChildAuthorizationError(B08Error):
    code = "llm.workbench.v2.child_authorization_failed"


class ChildSagaConflictError(B08Error):
    code = "llm.workbench.v2.child_saga_conflict"


class ChildNotFoundError(B08Error):
    code = "llm.workbench.v2.child_not_found"


class ChildSpawnTerminatedError(B08Error):
    code = "llm.workbench.v2.child_spawn_terminal"


class ChildRuntimeEvidenceError(B08Error):
    code = "llm.workbench.v2.child_runtime_evidence_rejected"


class ChildUnpublishedBudgetCompensationError(B08Error):
    code = "llm.workbench.v2.child_unpublished_budget_compensation_unavailable"


class ChildSpawnIntent(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    request: ChildSpawnRequest
    authorization: ChildSpawnAuthorization
    request_sha256: str
    input_envelope: ChildInputEnvelope | None = None

    @model_serializer(mode="wrap")
    def serialize_legacy_shape(self, handler):
        payload = handler(self)
        if self.input_envelope is None:
            payload.pop("input_envelope", None)
        return payload

    @model_validator(mode="after")
    def validate_digest(self) -> "ChildSpawnIntent":
        if (
            self.request.request_sha256 != self.request_sha256
            or self.authorization.task_execution_id != self.request.task_execution_id
            or self.authorization.request_sha256 != self.request_sha256
            or self.authorization.main_owner != self.request.proposed_by
        ):
            raise ValueError("Child spawn intent digest does not match")
        if self.input_envelope is not None and (
            self.input_envelope.request_sha256 != self.request_sha256
            or self.input_envelope.model_option_ref
            != self.request.allocation.proposed_model_option_ref
        ):
            raise ValueError("Child input envelope belongs to another spawn intent")
        return self


class ChildIdentityReservationFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    reservation: IdentityReservation

    @model_validator(mode="after")
    def validate_fact(self) -> "ChildIdentityReservationFact":
        if (
            self.reservation.assignment_id != self.assignment_id
            or self.reservation.identity.agent_kind is not AgentKind.CHILD
        ):
            raise ValueError("Child identity fact binds another reservation")
        return self


class ChildSlotReleased(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    slot_index: int = Field(ge=0)
    reason: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    released_at_unix_ms: int = Field(ge=0)


class ChildSpawnAborted(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    spawn_intent_sha256: str
    terminal_stage: Literal["intent", "prepared"]
    reason: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    aborted_at_unix_ms: int = Field(ge=0)


class ChildSpawnCompensationIntent(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    compensation_intent_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    spawn_intent_sha256: str
    identity_reservation_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    identity_reservation_sha256: str
    name_lease_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    expected_budget_reservation_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    expected_budget_reservation_sha256: str | None = None
    budget_reservation_failure: ChildBudgetReservationFailure | None = None
    reason: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    requested_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_expected_budget(self) -> "ChildSpawnCompensationIntent":
        if (self.expected_budget_reservation_id is None) != (
            self.expected_budget_reservation_sha256 is None
        ):
            raise ValueError("expected Child budget reservation must be paired")
        if (self.reason == "budget_reservation_failed") != (
            self.budget_reservation_failure is not None
        ):
            raise ValueError(
                "budget failure compensation requires its exact B06 failure receipt"
            )
        if self.reason not in {"budget_reservation_failed", "parent_cancelled"}:
            raise ValueError("Child compensation reason is not controller-authorized")
        return self


class ChildRuntimeCleanupRejectedFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    expected_generation: int = Field(ge=0)
    expected_session_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    cleanup: ChildRuntimeCleanupReceipt
    outcome_unknown: Literal[True] = True
    responsibility_receipt_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )

    @model_validator(mode="after")
    def validate_rejection(self) -> "ChildRuntimeCleanupRejectedFact":
        if (
            self.cleanup.assignment_id != self.assignment_id
            or self.cleanup.outcome_known
            or self.cleanup.responsibility_receipt_ref
            != self.responsibility_receipt_ref
        ):
            raise ValueError("cleanup rejection binds another assignment")
        return self


class ChildResultIntent(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    report: ChildCompletionReport
    report_sha256: str

    @model_validator(mode="after")
    def validate_digest(self) -> "ChildResultIntent":
        if self.report.report_sha256 != self.report_sha256:
            raise ValueError("Child result intent digest does not match")
        return self


class ChildRuntimeCleanupFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    cleanup: ChildRuntimeCleanupReceipt

    @property
    def assignment_id(self) -> str:
        return self.cleanup.assignment_id


class ChildBudgetClosedFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    closure: ChildBudgetClosure

    @property
    def assignment_id(self) -> str:
        return self.closure.assignment_id


class ChildResultConsumeAuthorizationFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    authorization: ChildResultConsumeAuthorization
    consumed_at_unix_ms: int = Field(ge=0)

    @model_validator(mode="after")
    def validate_consumption_time(self) -> "ChildResultConsumeAuthorizationFact":
        if not (
            self.authorization.issued_at_unix_ms
            <= self.consumed_at_unix_ms
            < self.authorization.lease_deadline_unix_ms
        ):
            raise ValueError(
                "Child consume fact must record a live trusted consumption time"
            )
        return self


class ChildFuseReconciliationFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    authorization: ChildFuseReconciliationAuthorization
    fuse: FuseRecord

    @model_validator(mode="after")
    def validate_fuse(self) -> "ChildFuseReconciliationFact":
        if (
            self.authorization.task_execution_id != self.fuse.execution_id
            or self.authorization.fuse_ref != self.fuse.fuse_ref
            or self.authorization.fuse_sha256 != self.fuse.fuse_sha256
        ):
            raise ValueError("B08 fuse authorization binds another B06 fuse")
        return self


class ChildCancelReconciliationFact(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = "1.0"
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    assignment_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    generation: int = Field(ge=1)
    predecessor_sequence: int = Field(ge=1)
    predecessor_sha256: str
    authorized_at_unix_ms: int = Field(ge=0)


def _decode(model_type, payload: dict[str, JsonValue]):
    return model_type.model_validate_json(canonical_json_bytes(payload))


@dataclass(frozen=True, slots=True)
class _ChildRecordsIndex:
    source_count: int
    last_event: object | None
    records: tuple
    by_assignment: dict[str, tuple]


def _child_records_index(task_store, execution_id, event_type, model_type):
    transactions = task_store.read_transactions(execution_id)
    state, _ = task_store._current_task_projection_state(execution_id, transactions)
    sources = state.events_by_type.get(event_type, ())
    head = transactions[-1] if transactions else None

    def advance(previous):
        extends = previous is not None and previous.source_count <= len(sources) and (
            not previous.source_count or sources[previous.source_count - 1][1] is previous.last_event
        )
        if extends and previous.source_count == len(sources):
            return previous
        start = previous.source_count if extends else 0
        records = list(previous.records) if extends else []
        by_assignment = previous.by_assignment.copy() if extends else {}
        for _transaction, event in sources[start:]:
            value = projection_event_value(model_type, event)
            records.append(value)
            assignment_id = getattr(value, "assignment_id", None)
            if assignment_id is None and hasattr(value, "request"):
                assignment_id = value.request.assignment_id
            if assignment_id is None and hasattr(value, "report"):
                assignment_id = value.report.assignment_id
            if assignment_id is not None:
                by_assignment[assignment_id] = (*by_assignment.get(assignment_id, ()), value)
        return _ChildRecordsIndex(
            len(sources), sources[-1][1] if sources else None,
            tuple(records), by_assignment,
        )

    return task_store._project_live_value(
        execution_id, f"child.records:{event_type}", model_type,
        head_sequence=head.sequence if head is not None else 0,
        head_transaction_sha256=head.transaction_sha256 if head is not None else "",
        builder=advance,
    )


def _report_artifact_refs(
    report: ChildCompletionReport,
) -> tuple[ArtifactRef, ...]:
    """Return every report/effect artifact once, rejecting conflicting aliases."""

    result: list[ArtifactRef] = []
    by_ref: dict[str, ArtifactRef] = {}
    for artifact in (
        *report.artifacts,
        *(item for effect in report.effects for item in effect.artifacts),
    ):
        prior = by_ref.get(artifact.artifact_ref)
        if prior is not None:
            if prior != artifact:
                raise ValueError("Child report reuses an artifact ref with other bytes")
            continue
        by_ref[artifact.artifact_ref] = artifact
        result.append(artifact)
    return tuple(result)


def _read_trusted_current_time(
    authority: ChildCurrentTimeAuthorityPort,
    execution_id: str,
) -> int:
    value = authority.read_current_time_unix_ms(execution_id)
    if type(value) is not int or value < 0:
        raise ChildAuthorizationError(
            "Child current-time authority returned an invalid wall-clock reading"
        )
    return value


def _cancel_report_matches_receipt(
    *,
    report: ChildCompletionReport,
    receipt: ChildRuntimeCancelReceipt,
) -> bool:
    if (
        report.completion_source is not ChildCompletionSource.PARENT_CANCELLATION
        or receipt.task_execution_id != report.task_execution_id
        or receipt.assignment_id != report.assignment_id
        or receipt.generation != report.runtime_generation
        or receipt.session_id != report.runtime_session_id
        or receipt.cancel_receipt_ref != report.source_receipt_ref
    ):
        return False
    if receipt.outcome_known:
        return bool(
            receipt.responsibility_receipt_ref is None
            and report.terminal_disposition is ChildWorkDisposition.CANCELLED
            and not report.report_missing
            and not report.outcome_unknown
            and not report.responsibility_receipt_refs
        )
    return bool(
        receipt.responsibility_receipt_ref is not None
        and report.terminal_disposition is ChildWorkDisposition.LOST
        and report.report_missing
        and report.outcome_unknown
        and report.responsibility_receipt_refs
        == (receipt.responsibility_receipt_ref,)
    )


class B08DomainVerifier:
    """B04 verifier replaying B08 facts from the canonical Task ledger."""

    _operation_events = {
        "spawn-intent": (SPAWN_INTENT_EVENT,),
        "spawn-prepared": (SPAWN_PREPARED_EVENT,),
        "slot-released": (SPAWN_SLOT_RELEASED_EVENT,),
        "spawn-aborted": (SPAWN_ABORTED_EVENT,),
        "prepared-aborted": (SPAWN_SLOT_RELEASED_EVENT, SPAWN_ABORTED_EVENT),
        "spawn-compensation-intent": (SPAWN_COMPENSATION_INTENT_EVENT,),
        "spawn-compensated": (
            SPAWN_SLOT_RELEASED_EVENT,
            SPAWN_COMPENSATED_EVENT,
        ),
        "identity-reserved": (IDENTITY_RESERVED_EVENT,),
        "budget-reserved": (BUDGET_RESERVED_EVENT,),
        "assignment-published": (CHILD_ASSIGNMENT_SNAPSHOT_EVENT,),
        "runtime-launched": (RUNTIME_LAUNCHED_EVENT, CHILD_ASSIGNMENT_SNAPSHOT_EVENT),
        "runtime-launch-aborted": (RUNTIME_LAUNCH_ABORTED_EVENT,),
        "dispatch-recorded": (DISPATCH_RECORDED_EVENT,),
        "result-intent": (RESULT_INTENT_EVENT, CHILD_ASSIGNMENT_SNAPSHOT_EVENT),
        "result-intent-starting": (RESULT_INTENT_EVENT,),
        "result-committed": (
            RUNTIME_CLEANED_EVENT,
            CHILD_ASSIGNMENT_SNAPSHOT_EVENT,
            CHILD_RESULT_SNAPSHOT_EVENT,
            COMPLETION_ENQUEUED_EVENT,
            INBOX_UPSERT_EVENT,
        ),
        "name-released": (CHILD_ASSIGNMENT_SNAPSHOT_EVENT,),
        "budget-closed": (BUDGET_CLOSED_EVENT,),
        "completion-notified": (COMPLETION_NOTIFIED_EVENT,),
        "completion-notified-assignment": (
            COMPLETION_NOTIFIED_EVENT,
            CHILD_ASSIGNMENT_SNAPSHOT_EVENT,
        ),
        "result-consumed": (
            RESULT_CONSUME_AUTHORIZED_EVENT,
            INBOX_CONSUMED_EVENT,
            CHILD_ASSIGNMENT_SNAPSHOT_EVENT,
        ),
        "fuse-reconciled": (
            FUSE_RECONCILIATION_AUTHORIZED_EVENT,
            INBOX_CONSUMED_EVENT,
            CHILD_ASSIGNMENT_SNAPSHOT_EVENT,
        ),
        "cancel-result-consumed": (
            CANCEL_RECONCILIATION_AUTHORIZED_EVENT,
            INBOX_CONSUMED_EVENT,
            CHILD_ASSIGNMENT_SNAPSHOT_EVENT,
        ),
        "runtime-recovered": (RUNTIME_LAUNCHED_EVENT, CHILD_ASSIGNMENT_SNAPSHOT_EVENT),
        "runtime-observed": (RUNTIME_OBSERVED_EVENT,),
        "runtime-cancelled": (RUNTIME_CANCELLED_EVENT,),
        "runtime-cleanup-rejected": (RUNTIME_CLEANUP_REJECTED_EVENT,),
    }

    def __init__(
        self,
        task_store: TaskExecutionStore,
        *,
        identity_allocator: IdentityAllocator,
        name_catalog: NameCatalog,
        budget_port: ChildTranchePort,
        runtime_port: ChildRuntimePort,
        authorization_port: ChildAuthorizationVerifierPort,
        artifact_authority: ChildArtifactAuthorityPort,
        notifier: CompletionNotifier,
        allowed_model_refs: Callable[[LifecycleView], tuple[str, ...]],
        route_resolver: Callable[[str], ChildModelRoute],
        parent_capabilities: Callable[[LifecycleView], tuple[str, ...]],
        slot_limit: Callable[[LifecycleView], int],
        current_time_authority: ChildCurrentTimeAuthorityPort | None = None,
        _production_lifecycle: LifecycleController | None = None,
        _production_composition_capability: object | None = None,
        _test_only: bool = False,
    ) -> None:
        production = (
            _production_lifecycle is not None
            or _production_composition_capability is not None
        )
        if production:
            if (
                _test_only
                or _production_lifecycle is None
                or _production_composition_capability is None
                or _production_lifecycle.task_store is not task_store
            ):
                raise ChildAuthorizationError(
                    "B08 production verifier composition is incomplete"
                )
            _production_lifecycle._validate_child_controller_composition_capability(
                _production_composition_capability
            )
            if not getattr(
                _production_composition_capability,
                "_production",
                False,
            ):
                raise ChildAuthorizationError(
                    "B08 production verifier lacks its production capability"
                )
        elif not _test_only:
            raise ChildAuthorizationError(
                "B08 production verifier is dormant until the unique v2 composer exists"
            )
        if current_time_authority is None:
            raise ChildAuthorizationError(
                "B08 test verifier requires a typed current-time authority"
            )
        if (
            artifact_authority.task_store is not task_store
            or Path(task_store.data_root).resolve()
            != Path(artifact_authority.data_root).resolve()
        ):
            raise ChildAuthorizationError(
                "B08 artifact authority must bind the exact canonical Task store"
            )
        self.task_store = task_store
        self.identity_allocator = identity_allocator
        self.name_catalog = name_catalog
        self.budget_port = budget_port
        self.runtime_port = runtime_port
        self.authorization_port = authorization_port
        self.artifact_authority = artifact_authority
        self.notifier = notifier
        self.allowed_model_refs = allowed_model_refs
        self.route_resolver = route_resolver
        self.parent_capabilities = parent_capabilities
        self.slot_limit = slot_limit
        self.current_time_authority = current_time_authority
        self._production_lifecycle = _production_lifecycle
        self._production_composition_capability = (
            _production_composition_capability
        )

    @property
    def production_composed(self) -> bool:
        lifecycle = getattr(self, "_production_lifecycle", None)
        capability = getattr(
            self,
            "_production_composition_capability",
            None,
        )
        try:
            return bool(
                type(lifecycle) is LifecycleController
                and getattr(capability, "_production", False)
                and lifecycle.task_store is self.task_store
                and lifecycle._domain_mutation_verifiers.get(
                    CHILD_CONTROLLER_AUTHORITY_REF
                )
                is self
                and lifecycle._validate_child_controller_composition_capability(
                    capability
                )
                is None
            )
        except (AttributeError, RuntimeError, TypeError, ValueError):
            return False

    def __call__(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        try:
            if (
                proposal.authority_ref != CHILD_CONTROLLER_AUTHORITY_REF
                or not self._view_matches_canonical_head(view)
                or proposal.occurred_at_unix_ms
                > _read_trusted_current_time(
                    self.current_time_authority,
                    view.execution_id,
                )
            ):
                return False
            expected = self._operation_events.get(proposal.operation)
            actual = tuple(fact.event_type for fact in proposal.facts)
            if expected is None or actual != expected:
                return False
            for fact in proposal.facts:
                self._validate_fact(fact, view)
            handler = getattr(self, f"_verify_{proposal.operation.replace('-', '_')}")
            return bool(handler(proposal, view))
        except (AttributeError, KeyError, RuntimeError, StoreError, TypeError, ValueError):
            return False

    def _view_matches_canonical_head(self, view: LifecycleView) -> bool:
        transactions = self.task_store.read_transactions(view.execution_id)
        return bool(
            transactions
            and transactions[-1].sequence == view.head_sequence
            and transactions[-1].generation == view.generation
            and transactions[-1].transaction_sha256
            == view.head_transaction_sha256
        )

    @staticmethod
    def _assignment(view: LifecycleView, assignment_id: str) -> ChildAssignment | None:
        return next(
            (
                item
                for item in view.child_assignments
                if item.assignment_id == assignment_id
            ),
            None,
        )

    def _records_for_assignment(
        self,
        execution_id: str,
        event_type: str,
        model_type,
        assignment_id: str,
    ) -> tuple[object, ...]:
        return _child_records_index(
            self.task_store, execution_id, event_type, model_type,
        ).by_assignment.get(assignment_id, ())

    def _one_record(
        self,
        execution_id: str,
        event_type: str,
        model_type,
        assignment_id: str,
    ):
        records = self._records_for_assignment(
            execution_id,
            event_type,
            model_type,
            assignment_id,
        )
        if len(records) != 1:
            return None
        return records[0]

    def _terminal_spawn_count(self, execution_id: str, assignment_id: str) -> int:
        transactions = self.task_store.read_transactions(execution_id)
        state, _ = self.task_store._current_task_projection_state(execution_id, transactions)
        return sum(
            1
            for event_type in (SPAWN_ABORTED_EVENT, SPAWN_COMPENSATED_EVENT)
            for _transaction, event in state.events_by_type.get(event_type, ())
            if event.payload.get("assignment_id") == assignment_id
        )

    def _result_exists(self, execution_id: str, assignment_id: str) -> bool:
        return bool(self._records_for_assignment(
            execution_id, CHILD_RESULT_SNAPSHOT_EVENT, ChildResultRecord, assignment_id,
        ))

    def _validate_policy_request(
        self,
        request: ChildSpawnRequest,
        view: LifecycleView,
    ) -> ChildModelRoute | None:
        model_ref = request.allocation.proposed_model_option_ref
        if (
            request.task_execution_id != view.execution_id
            or request.proposed_by
            != AgentExecutionOwner(
                task_execution_id=view.execution_id,
                identity=view.main_agent.identity,
            )
            or model_ref not in set(self.allowed_model_refs(view))
            or not set(request.capability_subset).issubset(
                set(self.parent_capabilities(view))
            )
        ):
            return None
        route = self.route_resolver(model_ref)
        return route if route.model_option_ref == model_ref else None

    @staticmethod
    def _facts_have_artifacts(
        proposal: PerTaskMutationProposal,
        expected: tuple[tuple[object, ...], ...],
    ) -> bool:
        return tuple(tuple(fact.artifact_refs) for fact in proposal.facts) == expected

    def _verify_spawn_intent(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        intent = _decode(ChildSpawnIntent, proposal.facts[0].payload)
        request = intent.request
        assignment_id = request.assignment_id
        trusted_now = _read_trusted_current_time(
            self.current_time_authority,
            view.execution_id,
        )
        return bool(
            view.task_execution.lifecycle_state is TaskLifecycleState.ACTIVE
            and self._validate_policy_request(request, view) is not None
            and (
                intent.input_envelope is None
                or (
                    intent.input_envelope.admission_task_settings_sha256
                    == view.task_execution.admission_task_settings_sha256
                    and intent.input_envelope.private_route_fingerprint
                    == self.route_resolver(request.allocation.proposed_model_option_ref).private_route_fingerprint
                )
            )
            and self._assignment(view, assignment_id) is None
            and not self._records_for_assignment(
                view.execution_id,
                SPAWN_INTENT_EVENT,
                ChildSpawnIntent,
                assignment_id,
            )
            and self._terminal_spawn_count(view.execution_id, assignment_id) == 0
            and self.authorization_port.verify_spawn_authorization(
                request=request,
                authorization=intent.authorization,
                view=view,
                trusted_now_unix_ms=trusted_now,
            )
            and proposal.occurred_at_unix_ms <= trusted_now
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _verify_spawn_prepared(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        claim = _decode(ChildSlotReservation, proposal.facts[0].payload)
        assignment_id = claim.assignment_id
        intent = self._one_record(
            view.execution_id,
            SPAWN_INTENT_EVENT,
            ChildSpawnIntent,
            assignment_id,
        )
        if not isinstance(intent, ChildSpawnIntent):
            return False
        limit = self.slot_limit(view)
        if type(limit) is not int or limit < 1:
            return False
        occupied: set[int] = set()
        assignments = {item.assignment_id: item for item in view.child_assignments}
        for active in self._active_prepared_claims(view.execution_id).values():
            assignment = assignments.get(active.assignment_id)
            if (
                assignment is None
                or assignment.resource_state is not ChildResourceState.RELEASED
            ):
                occupied.add(active.slot_index)
        free = 0
        while free in occupied:
            free += 1
        route = self._validate_policy_request(intent.request, view)
        return bool(
            route is not None
            and free < limit
            and claim.slot_index == free
            and claim.slot_limit == limit
            and claim.route == route
            and claim.spawn_request_sha256 == intent.request_sha256
            and claim.capability_subset_sha256
            == canonical_sha256(list(sorted(intent.request.capability_subset)))
            and claim.reserved_at_unix_ms >= intent.request.proposed_at_unix_ms
            and self._assignment(view, assignment_id) is None
            and self._identity_fact_for(view.execution_id, assignment_id) is None
            and self._one_record(
                view.execution_id,
                BUDGET_RESERVED_EVENT,
                ChildBudgetReservation,
                assignment_id,
            )
            is None
            and self._terminal_spawn_count(view.execution_id, assignment_id) == 0
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _verify_slot_released(
        self,
        _proposal: PerTaskMutationProposal,
        _view: LifecycleView,
    ) -> bool:
        # Slot release is only valid as part of a typed abort/compensation transaction.
        return False

    def _verify_spawn_aborted(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        aborted = _decode(ChildSpawnAborted, proposal.facts[0].payload)
        intent = self._one_record(
            view.execution_id,
            SPAWN_INTENT_EVENT,
            ChildSpawnIntent,
            aborted.assignment_id,
        )
        allocator_truth = self.identity_allocator.child_reservation_for_assignment(
            namespace=view.main_agent.identity.agent_authority_namespace,
            task_execution_id=view.execution_id,
            parent_main_agent=view.main_agent.identity.as_ref(),
            assignment_id=aborted.assignment_id,
        )
        limit = self.slot_limit(view)
        reason_is_canonical = bool(
            (
                aborted.reason == "invalid_slot_limit"
                and (type(limit) is not int or limit < 0)
            )
            or (
                aborted.reason == "delegation_disabled_before_slot_acquisition"
                and type(limit) is int
                and limit == 0
            )
            or (
                aborted.reason == "capacity_exhausted"
                and type(limit) is int
                and limit >= 1
                and self._next_free_slot(view) >= limit
            )
            or (
                aborted.reason == "parent_cancelled"
                and view.task_execution.lifecycle_state
                is TaskLifecycleState.CANCELLING
                and view.cancel_intent_recorded
            )
        )
        return bool(
            isinstance(intent, ChildSpawnIntent)
            and reason_is_canonical
            and aborted.task_execution_id == view.execution_id
            and aborted.spawn_intent_sha256 == intent.request_sha256
            and aborted.terminal_stage == "intent"
            and aborted.aborted_at_unix_ms >= intent.request.proposed_at_unix_ms
            and self._assignment(view, aborted.assignment_id) is None
            and aborted.assignment_id not in self._active_prepared_claims(
                view.execution_id
            )
            and self._identity_fact_for(view.execution_id, aborted.assignment_id)
            is None
            and allocator_truth is None
            and self._one_record(
                view.execution_id,
                BUDGET_RESERVED_EVENT,
                ChildBudgetReservation,
                aborted.assignment_id,
            )
            is None
            and self._terminal_spawn_count(view.execution_id, aborted.assignment_id)
            == 0
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _verify_prepared_aborted(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        release = _decode(ChildSlotReleased, proposal.facts[0].payload)
        aborted = _decode(ChildSpawnAborted, proposal.facts[1].payload)
        intent = self._one_record(
            view.execution_id,
            SPAWN_INTENT_EVENT,
            ChildSpawnIntent,
            aborted.assignment_id,
        )
        prepared = self._active_prepared_claims(view.execution_id).get(
            aborted.assignment_id
        )
        allocator_truth = self.identity_allocator.child_reservation_for_assignment(
            namespace=view.main_agent.identity.agent_authority_namespace,
            task_execution_id=view.execution_id,
            parent_main_agent=view.main_agent.identity.as_ref(),
            assignment_id=aborted.assignment_id,
            slot_index=(prepared.slot_index if prepared is not None else None),
        )
        reason_is_canonical = bool(
            (
                aborted.reason == "name_pool_exhausted"
                and self._child_name_pool_is_exhausted(view)
            )
            or (
                aborted.reason == "parent_cancelled"
                and view.task_execution.lifecycle_state
                is TaskLifecycleState.CANCELLING
                and view.cancel_intent_recorded
            )
        )
        return bool(
            isinstance(intent, ChildSpawnIntent)
            and prepared is not None
            and reason_is_canonical
            and aborted.task_execution_id == view.execution_id
            and aborted.spawn_intent_sha256 == intent.request_sha256
            and aborted.terminal_stage == "prepared"
            and release.assignment_id == aborted.assignment_id
            and release.slot_index == prepared.slot_index
            and release.reason == aborted.reason
            and release.released_at_unix_ms == aborted.aborted_at_unix_ms
            and self._assignment(view, aborted.assignment_id) is None
            and self._identity_fact_for(view.execution_id, aborted.assignment_id)
            is None
            and allocator_truth is None
            and self._one_record(
                view.execution_id,
                BUDGET_RESERVED_EVENT,
                ChildBudgetReservation,
                aborted.assignment_id,
            )
            is None
            and self._terminal_spawn_count(view.execution_id, aborted.assignment_id)
            == 0
            and self._facts_have_artifacts(proposal, ((), ()))
        )

    def _verify_identity_reserved(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        value = _decode(ChildIdentityReservationFact, proposal.facts[0].payload)
        assignment_id = value.assignment_id
        intent = self._one_record(
            view.execution_id,
            SPAWN_INTENT_EVENT,
            ChildSpawnIntent,
            assignment_id,
        )
        prepared = self._active_prepared_claims(view.execution_id).get(assignment_id)
        durable = self.identity_allocator.child_reservation_for_assignment(
            namespace=view.main_agent.identity.agent_authority_namespace,
            task_execution_id=view.execution_id,
            parent_main_agent=view.main_agent.identity.as_ref(),
            assignment_id=assignment_id,
            slot_index=(prepared.slot_index if prepared is not None else None),
        )
        return bool(
            isinstance(intent, ChildSpawnIntent)
            and prepared is not None
            and durable is not None
            and value.reservation == _reserved_identity_snapshot(durable)
            and value.reservation.task_execution_id == view.execution_id
            and value.reservation.parent_main_agent
            == view.main_agent.identity.as_ref()
            and value.reservation.assignment_id == assignment_id
            and value.reservation.child_slot_index == prepared.slot_index
            and prepared.spawn_request_sha256 == intent.request_sha256
            and self._identity_fact_for(view.execution_id, assignment_id) is None
            and self._assignment(view, assignment_id) is None
            and self._one_record(
                view.execution_id,
                BUDGET_RESERVED_EVENT,
                ChildBudgetReservation,
                assignment_id,
            )
            is None
            and self._terminal_spawn_count(view.execution_id, assignment_id) == 0
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _verify_budget_reserved(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        value = _decode(ChildBudgetReservation, proposal.facts[0].payload)
        assignment_id = value.assignment_id
        intent = self._one_record(
            view.execution_id,
            SPAWN_INTENT_EVENT,
            ChildSpawnIntent,
            assignment_id,
        )
        prepared = self._active_prepared_claims(view.execution_id).get(assignment_id)
        identity_fact = self._identity_fact_for(view.execution_id, assignment_id)
        if (
            not isinstance(intent, ChildSpawnIntent)
            or prepared is None
            or not isinstance(identity_fact, ChildIdentityReservationFact)
        ):
            return False
        parent = AgentExecutionOwner(
            task_execution_id=view.execution_id,
            identity=view.main_agent.identity,
        )
        child = AgentExecutionOwner(
            task_execution_id=view.execution_id,
            identity=identity_fact.reservation.identity,
            parent_main_agent=view.main_agent.identity.as_ref(),
            assignment_id=assignment_id,
        )
        durable = self.budget_port.reservation_for_assignment(
            parent_main=parent,
            child=child,
            assignment_id=assignment_id,
        )
        failure = self.budget_port.reservation_failure_for_assignment(
            parent_main=parent,
            child=child,
            assignment_id=assignment_id,
            requested=intent.request.allocation.requested_tranche,
            idempotency_key=_stable_ref(
                "b08-budget-reserve",
                view.execution_id,
                assignment_id,
            ),
        )
        return bool(
            self._one_record(
                view.execution_id,
                BUDGET_RESERVED_EVENT,
                ChildBudgetReservation,
                assignment_id,
            )
            is None
            and durable == value
            and failure is None
            and value.task_execution_id == view.execution_id
            and prepared.spawn_request_sha256 == intent.request_sha256
            and identity_fact.reservation.assignment_id == assignment_id
            and self._assignment(view, assignment_id) is None
            and self._terminal_spawn_count(view.execution_id, assignment_id) == 0
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _verify_assignment_published(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        assignment = _decode(ChildAssignment, proposal.facts[0].payload)
        return bool(
            assignment.work_disposition is ChildWorkDisposition.STARTING
            and assignment.resource_state is ChildResourceState.RESERVED
            and assignment.delivery_state is ChildDeliveryState.NONE
            and self._assignment_predecessors_are_complete(
                assignment=assignment,
                view=view,
            )
            and self._validate_policy_request(
                self._one_record(
                    view.execution_id,
                    SPAWN_INTENT_EVENT,
                    ChildSpawnIntent,
                    assignment.assignment_id,
                ).request,
                view,
            )
            is not None
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _verify_spawn_compensation_intent(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        value = _decode(ChildSpawnCompensationIntent, proposal.facts[0].payload)
        return bool(
            self._compensation_intent_predecessors_are_complete(
                compensation_intent=value,
                view=view,
            )
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _verify_spawn_compensated(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        release = _decode(ChildSlotReleased, proposal.facts[0].payload)
        fact = _decode(UnpublishedChildCompensationFact, proposal.facts[1].payload)
        assignment_id = fact.assignment_id
        intent = self._one_record(
            view.execution_id,
            SPAWN_INTENT_EVENT,
            ChildSpawnIntent,
            assignment_id,
        )
        prepared = self._active_prepared_claims(view.execution_id).get(assignment_id)
        identity_fact = self._identity_fact_for(view.execution_id, assignment_id)
        budget = self._one_record(
            view.execution_id,
            BUDGET_RESERVED_EVENT,
            ChildBudgetReservation,
            assignment_id,
        )
        compensation_intent = self._one_record(
            view.execution_id,
            SPAWN_COMPENSATION_INTENT_EVENT,
            ChildSpawnCompensationIntent,
            assignment_id,
        )
        if (
            not isinstance(intent, ChildSpawnIntent)
            or prepared is None
            or not isinstance(identity_fact, ChildIdentityReservationFact)
            or not isinstance(compensation_intent, ChildSpawnCompensationIntent)
        ):
            return False
        reservation = identity_fact.reservation
        compensation = ChildBudgetCompensation(
            task_execution_id=fact.task_execution_id,
            assignment_id=fact.assignment_id,
            reservation_id=fact.budget_reservation_id,
            reservation_sha256=fact.budget_reservation_sha256,
            disposition=ChildBudgetCompensationDisposition(
                fact.budget_disposition
            ),
            compensation_receipt_ref=fact.budget_compensation_receipt_ref,
            budget_state_sha256=fact.budget_state_sha256,
            budget_state_revision=fact.budget_state_revision,
            budget_closed=True,
            compensated_at_unix_ms=fact.compensated_at_unix_ms,
        )
        return bool(
            self._assignment(view, assignment_id) is None
            and self._terminal_spawn_count(view.execution_id, assignment_id) == 0
            and fact.task_execution_id == view.execution_id
            and fact.spawn_intent_sha256 == intent.request_sha256
            and fact.identity_reservation_id == reservation.reservation_id
            and fact.identity_reservation_sha256 == canonical_sha256(reservation)
            and fact.name_lease_id == reservation.name_lease.lease_id
            and fact.name_lease_sha256 == canonical_sha256(reservation.name_lease)
            and fact.no_assignment_predecessor_sequence == view.head_sequence
            and fact.no_assignment_predecessor_sha256
            == view.head_transaction_sha256
            and fact.compensation_reason == compensation_intent.reason
            and release.assignment_id == assignment_id
            and release.slot_index == prepared.slot_index
            and release.reason == compensation_intent.reason
            and release.released_at_unix_ms == fact.compensated_at_unix_ms
            and (
                (budget is None and fact.budget_reservation_id is None)
                or (
                    isinstance(budget, ChildBudgetReservation)
                    and fact.budget_reservation_id == budget.reservation_id
                    and fact.budget_reservation_sha256 == budget.reservation_sha256
                )
            )
            and self.budget_port.verify_compensation(
                compensation=compensation,
                reservation=(
                    budget if isinstance(budget, ChildBudgetReservation) else None
                ),
                assignment_id=assignment_id,
            )
            and self._facts_have_artifacts(proposal, ((), ()))
        )

    def _runtime_request(
        self,
        *,
        assignment: ChildAssignment,
        intent: ChildSpawnIntent,
        budget: ChildBudgetReservation,
        lease: ChildRuntimeLease,
    ) -> ChildRuntimeLaunchRequest:
        return ChildRuntimeLaunchRequest(
            context=ChildRuntimeContext(
                task_execution_id=assignment.task_execution_id,
                assignment_id=assignment.assignment_id,
                parent_main_agent=assignment.parent_main_agent.as_ref(),
                child_identity=assignment.child_identity,
                delegated_objective=assignment.delegated_objective,
                completion_contract=assignment.completion_contract,
                input_artifacts=assignment.input_artifacts,
                capability_subset=tuple(sorted(intent.request.capability_subset)),
                model_option_ref=assignment.model_option_ref,
                budget_reservation_id=budget.reservation_id,
                input_envelope=intent.input_envelope,
            ),
            generation=lease.generation,
            launch_idempotency_key=lease.launch_idempotency_key,
            requested_at_unix_ms=lease.requested_at_unix_ms,
        )

    def _verify_runtime_transition(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
        *,
        recovered: bool,
    ) -> bool:
        lease = _decode(ChildRuntimeLease, proposal.facts[0].payload)
        updated = _decode(ChildAssignment, proposal.facts[1].payload)
        prior = self._assignment(view, lease.assignment_id)
        intent = self._one_record(
            view.execution_id,
            SPAWN_INTENT_EVENT,
            ChildSpawnIntent,
            lease.assignment_id,
        )
        budget = self._one_record(
            view.execution_id,
            BUDGET_RESERVED_EVENT,
            ChildBudgetReservation,
            lease.assignment_id,
        )
        if (
            prior is None
            or not isinstance(intent, ChildSpawnIntent)
            or not isinstance(budget, ChildBudgetReservation)
        ):
            return False
        request = self._runtime_request(
            assignment=prior,
            intent=intent,
            budget=budget,
            lease=lease,
        )
        expected_key = _stable_ref(
            "b08-runtime-recover" if recovered else "b08-runtime-launch",
            view.execution_id,
            prior.assignment_id,
            str(lease.generation),
        )
        expected_assignment = prior.model_copy(
            update={
                "work_disposition": ChildWorkDisposition.RUNNING,
                "resource_state": ChildResourceState.LEASED,
                "current_generation": lease.generation,
                "current_session_id": lease.session_id,
                "updated_at_unix_ms": max(
                    lease.launched_at_unix_ms,
                    prior.updated_at_unix_ms,
                ),
            }
        )
        prior_launches = self._records_for_assignment(
            view.execution_id,
            RUNTIME_LAUNCHED_EVENT,
            ChildRuntimeLease,
            prior.assignment_id,
        )
        if recovered:
            observations = self._records_for_assignment(
                view.execution_id,
                RUNTIME_OBSERVED_EVENT,
                ChildRuntimeObservation,
                prior.assignment_id,
            )
            predecessor_ok = bool(
                prior.work_disposition
                in {ChildWorkDisposition.RUNNING, ChildWorkDisposition.REPORTING}
                and prior.resource_state is ChildResourceState.LEASED
                and lease.generation == prior.current_generation + 1
                and observations
                and isinstance(observations[-1], ChildRuntimeObservation)
                and observations[-1].state
                is ChildRuntimeObservationState.RECOVERABLE
                and observations[-1].generation
                == max(1, prior.current_generation)
            )
        else:
            predecessor_ok = bool(
                prior.work_disposition is ChildWorkDisposition.STARTING
                and prior.resource_state is ChildResourceState.RESERVED
                and prior.current_generation == 0
                and prior.current_session_id is None
                and lease.generation == 1
                and not prior_launches
            )
        return bool(
            predecessor_ok
            and lease.task_execution_id == view.execution_id
            and lease.child_identity == prior.child_identity
            and lease.launch_idempotency_key == expected_key
            and lease.launch_request_sha256 == canonical_sha256(request)
            and self.runtime_port.verify_launch(request, lease)
            and updated == expected_assignment
            and self._facts_have_artifacts(proposal, ((), ()))
        )

    def _verify_runtime_launched(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        return self._verify_runtime_transition(proposal, view, recovered=False)

    def _verify_runtime_launch_aborted(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        receipt = _decode(
            ChildRuntimeLaunchAbortReceipt,
            proposal.facts[0].payload,
        )
        assignment = self._assignment(view, receipt.assignment_id)
        return bool(
            assignment is not None
            and assignment.child_result_record_id is None
            and assignment.work_disposition is ChildWorkDisposition.STARTING
            and assignment.resource_state is ChildResourceState.RESERVED
            and assignment.current_generation == 0
            and assignment.current_session_id is None
            and receipt.task_execution_id == view.execution_id
            and receipt.provider_effect_absent
            and receipt.outcome_known
            and not self._records_for_assignment(
                view.execution_id,
                RUNTIME_LAUNCH_ABORTED_EVENT,
                ChildRuntimeLaunchAbortReceipt,
                receipt.assignment_id,
            )
            and not self._records_for_assignment(
                view.execution_id,
                RUNTIME_LAUNCHED_EVENT,
                ChildRuntimeLease,
                receipt.assignment_id,
            )
            and self.runtime_port.verify_launch_abort(
                receipt,
                task_execution_id=view.execution_id,
                assignment_id=receipt.assignment_id,
            )
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _verify_runtime_recovered(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        return self._verify_runtime_transition(proposal, view, recovered=True)

    def _verify_dispatch_recorded(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        receipt = _decode(ChildDispatchReceipt, proposal.facts[0].payload)
        assignment = self._assignment(view, receipt.assignment_id)
        lease = self._one_record(
            view.execution_id,
            RUNTIME_LAUNCHED_EVENT,
            ChildRuntimeLease,
            receipt.assignment_id,
        )
        launches = self._records_for_assignment(
            view.execution_id,
            RUNTIME_LAUNCHED_EVENT,
            ChildRuntimeLease,
            receipt.assignment_id,
        )
        if launches:
            lease = launches[-1]
        budget = self._one_record(
            view.execution_id,
            BUDGET_RESERVED_EVENT,
            ChildBudgetReservation,
            receipt.assignment_id,
        )
        return bool(
            assignment is not None
            and isinstance(lease, ChildRuntimeLease)
            and isinstance(budget, ChildBudgetReservation)
            and assignment.current_generation == lease.generation
            and assignment.current_session_id == lease.session_id
            and receipt.task_execution_id == view.execution_id
            and receipt.reservation_id == budget.reservation_id
            and receipt.dispatch_receipt_ref == lease.launch_receipt_ref
            and not self._records_for_assignment(
                view.execution_id,
                DISPATCH_RECORDED_EVENT,
                ChildDispatchReceipt,
                receipt.assignment_id,
            )
            and self.runtime_port.verify_dispatch(lease, receipt)
            and self.budget_port.verify_dispatch(
                reservation=budget,
                runtime_lease=lease,
                receipt=receipt,
            )
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _verify_runtime_observed(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        observation = _decode(ChildRuntimeObservation, proposal.facts[0].payload)
        assignment = self._assignment(view, observation.assignment_id)
        expected_generation = (
            max(1, assignment.current_generation) if assignment is not None else -1
        )
        return bool(
            assignment is not None
            and assignment.child_result_record_id is None
            and observation.state is not ChildRuntimeObservationState.ACTIVE
            and observation.task_execution_id == view.execution_id
            and observation.generation == expected_generation
            and self.runtime_port.verify_observation(
                observation,
                task_execution_id=view.execution_id,
                assignment_id=observation.assignment_id,
                expected_generation=expected_generation,
            )
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _verify_runtime_cancelled(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        receipt = _decode(ChildRuntimeCancelReceipt, proposal.facts[0].payload)
        assignment = self._assignment(view, receipt.assignment_id)
        return bool(
            view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
            and assignment is not None
            and assignment.child_result_record_id is None
            and receipt.task_execution_id == view.execution_id
            and receipt.generation == assignment.current_generation
            and receipt.session_id == assignment.current_session_id
            and not self._records_for_assignment(
                view.execution_id,
                RUNTIME_CANCELLED_EVENT,
                ChildRuntimeCancelReceipt,
                assignment.assignment_id,
            )
            and self.runtime_port.verify_cancel(
                receipt,
                task_execution_id=view.execution_id,
                assignment_id=assignment.assignment_id,
                expected_generation=assignment.current_generation,
                session_id=assignment.current_session_id,
            )
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _report_matches_current(
        self,
        *,
        report: ChildCompletionReport,
        assignment: ChildAssignment,
    ) -> bool:
        if (
            report.task_execution_id != assignment.task_execution_id
            or report.assignment_id != assignment.assignment_id
            or report.child_identity != assignment.child_identity
            or report.runtime_generation != assignment.current_generation
            or report.runtime_session_id != assignment.current_session_id
            or not self.artifact_authority.verify_report(report)
        ):
            return False
        if report.completion_source is ChildCompletionSource.CHILD_RUNTIME:
            return self.runtime_port.verify_completion(report)
        if report.completion_source is ChildCompletionSource.RUNTIME_OBSERVATION:
            observations = self._records_for_assignment(
                report.task_execution_id,
                RUNTIME_OBSERVED_EVENT,
                ChildRuntimeObservation,
                report.assignment_id,
            )
            matches = tuple(
                item
                for item in observations
                if isinstance(item, ChildRuntimeObservation)
                and item.observation_receipt_ref == report.source_receipt_ref
            )
            return bool(
                len(matches) == 1
                and matches[0].state
                in {
                    ChildRuntimeObservationState.MISSING,
                    ChildRuntimeObservationState.TERMINAL,
                }
                and self.runtime_port.verify_observation(
                    matches[0],
                    task_execution_id=report.task_execution_id,
                    assignment_id=report.assignment_id,
                    expected_generation=max(1, report.runtime_generation),
                )
            )
        if report.completion_source is ChildCompletionSource.LAUNCH_ABORTED:
            aborts = self._records_for_assignment(
                report.task_execution_id,
                RUNTIME_LAUNCH_ABORTED_EVENT,
                ChildRuntimeLaunchAbortReceipt,
                report.assignment_id,
            )
            matches = tuple(
                item
                for item in aborts
                if isinstance(item, ChildRuntimeLaunchAbortReceipt)
                and item.launch_abort_receipt_ref == report.source_receipt_ref
            )
            return bool(
                len(matches) == 1
                and report.runtime_generation == 0
                and report.runtime_session_id is None
                and report.terminal_disposition
                is (
                    ChildWorkDisposition.CANCELLED
                    if matches[0].reason.value == "parent_cancelled"
                    else ChildWorkDisposition.FAILED
                )
                and self.runtime_port.verify_launch_abort(
                    matches[0],
                    task_execution_id=report.task_execution_id,
                    assignment_id=report.assignment_id,
                )
            )
        cancellations = self._records_for_assignment(
            report.task_execution_id,
            RUNTIME_CANCELLED_EVENT,
            ChildRuntimeCancelReceipt,
            report.assignment_id,
        )
        matches = tuple(
            item
            for item in cancellations
            if isinstance(item, ChildRuntimeCancelReceipt)
            and item.cancel_receipt_ref == report.source_receipt_ref
        )
        return bool(
            len(matches) == 1
            and _cancel_report_matches_receipt(
                report=report,
                receipt=matches[0],
            )
            and self.runtime_port.verify_cancel(
                matches[0],
                task_execution_id=report.task_execution_id,
                assignment_id=report.assignment_id,
                expected_generation=report.runtime_generation,
                session_id=report.runtime_session_id,
            )
        )

    def _verify_result_intent_common(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
        *,
        starting: bool,
    ) -> bool:
        intent = _decode(ChildResultIntent, proposal.facts[0].payload)
        report = intent.report
        assignment = self._assignment(view, report.assignment_id)
        if assignment is None:
            return False
        if starting:
            state_ok = bool(
                assignment.work_disposition is ChildWorkDisposition.STARTING
                and assignment.current_generation == 0
                and assignment.current_session_id is None
                and len(proposal.facts) == 1
            )
            artifact_shape = (_report_artifact_refs(report),)
        else:
            reporting = _decode(ChildAssignment, proposal.facts[1].payload)
            expected = assignment.model_copy(
                update={
                    "work_disposition": ChildWorkDisposition.REPORTING,
                    "updated_at_unix_ms": max(
                        report.reported_at_unix_ms,
                        assignment.updated_at_unix_ms,
                    ),
                }
            )
            state_ok = bool(
                assignment.work_disposition is ChildWorkDisposition.RUNNING
                and reporting == expected
            )
            artifact_shape = (_report_artifact_refs(report), ())
        return bool(
            state_ok
            and intent.report_sha256 == report.report_sha256
            and not self._records_for_assignment(
                view.execution_id,
                RESULT_INTENT_EVENT,
                ChildResultIntent,
                report.assignment_id,
            )
            and not self._result_exists(view.execution_id, report.assignment_id)
            and self._report_matches_current(
                report=report,
                assignment=assignment,
            )
            and self._facts_have_artifacts(proposal, artifact_shape)
        )

    def _verify_result_intent(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        return self._verify_result_intent_common(
            proposal,
            view,
            starting=False,
        )

    def _verify_result_intent_starting(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        return self._verify_result_intent_common(
            proposal,
            view,
            starting=True,
        )

    def _verify_runtime_cleanup_rejected(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        rejected = _decode(
            ChildRuntimeCleanupRejectedFact,
            proposal.facts[0].payload,
        )
        assignment = self._assignment(view, rejected.assignment_id)
        cleanup = rejected.cleanup
        if assignment is None:
            return False
        exact_binding = bool(
            cleanup.task_execution_id == view.execution_id
            and cleanup.assignment_id == assignment.assignment_id
            and cleanup.generation == assignment.current_generation
            and cleanup.session_id == assignment.current_session_id
            and cleanup.runtime_absent
        )
        return bool(
            rejected.expected_generation == assignment.current_generation
            and rejected.expected_session_id == assignment.current_session_id
            and not exact_binding
            and not cleanup.outcome_known
            and cleanup.responsibility_receipt_ref is not None
            and self.runtime_port.verify_cleanup(
                cleanup,
                task_execution_id=view.execution_id,
                assignment_id=assignment.assignment_id,
                expected_generation=assignment.current_generation,
                session_id=assignment.current_session_id,
            )
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _verify_result_committed(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        cleanup = _decode(
            ChildRuntimeCleanupFact,
            proposal.facts[0].payload,
        ).cleanup
        terminal = _decode(ChildAssignment, proposal.facts[1].payload)
        result = _decode(ChildResultRecord, proposal.facts[2].payload)
        envelope = _decode(CompletionEnvelope, proposal.facts[3].payload)
        inbox = proposal.facts[4].payload
        prior = self._assignment(view, terminal.assignment_id)
        intent = self._one_record(
            view.execution_id,
            RESULT_INTENT_EVENT,
            ChildResultIntent,
            terminal.assignment_id,
        )
        if prior is None or not isinstance(intent, ChildResultIntent):
            return False
        report = intent.report
        if not self._report_matches_current(report=report, assignment=prior):
            return False
        if not self.runtime_port.verify_cleanup(
            cleanup,
            task_execution_id=view.execution_id,
            assignment_id=prior.assignment_id,
            expected_generation=prior.current_generation,
            session_id=prior.current_session_id,
        ):
            return False
        committed_at = max(
            report.reported_at_unix_ms,
            cleanup.cleaned_at_unix_ms,
            prior.updated_at_unix_ms,
        )
        result_id = _stable_ref(
            "child-result",
            view.execution_id,
            prior.assignment_id,
        )
        responsibility_refs = tuple(
            dict.fromkeys(
                (
                    *report.responsibility_receipt_refs,
                    *(
                        (cleanup.responsibility_receipt_ref,)
                        if cleanup.responsibility_receipt_ref is not None
                        else ()
                    ),
                )
            )
        )
        expected_terminal = prior.model_copy(
            update={
                "work_disposition": report.terminal_disposition,
                "delivery_state": ChildDeliveryState.COMMITTED,
                "resource_state": ChildResourceState.RELEASED,
                "current_session_id": None,
                "child_result_record_id": result_id,
                "report_missing": report.report_missing,
                "parent_review": ParentReviewDisposition.PENDING,
                "updated_at_unix_ms": committed_at,
            }
        )
        expected_result = ChildResultRecord(
            schema_version="2.0",
            child_result_record_id=result_id,
            assignment_id=prior.assignment_id,
            task_execution_id=view.execution_id,
            parent_main_agent=prior.parent_main_agent.as_ref(),
            child_identity=prior.child_identity,
            child_name_snapshot=prior.child_name_lease.name_snapshot,
            terminal_disposition=report.terminal_disposition,
            report_missing=report.report_missing,
            conclusion_summary=report.conclusion_summary,
            parent_plan_recommendations=report.parent_plan_recommendations,
            evidence=report.evidence,
            artifacts=report.artifacts,
            budget_consumed=(
                BudgetVector(**cleanup.measured_usage.known_values())
                if cleanup.measured_usage is not None else report.budget_consumed
            ),
            measured_usage=cleanup.measured_usage,
            measurement_method_ref=cleanup.measurement_method_ref,
            budget_refunded=report.budget_refunded,
            unresolved_items=report.unresolved_items,
            effects=report.effects,
            outcome_unknown=report.outcome_unknown or not cleanup.outcome_known,
            responsibility_receipt_refs=responsibility_refs,
            resource_state=ChildResourceState.RELEASED,
            committed_sequence=view.head_sequence + 1,
            committed_at_unix_ms=committed_at,
            committed_by_controller=True,
        )
        result_sha = canonical_sha256(expected_result)
        expected_envelope = CompletionEnvelope(
            envelope_id=_stable_ref(
                "child-completion",
                view.execution_id,
                prior.assignment_id,
            ),
            task_execution_id=view.execution_id,
            assignment_id=prior.assignment_id,
            parent_main_agent=prior.parent_main_agent.as_ref(),
            child_identity=prior.child_identity.as_ref(),
            child_result_record_id=result_id,
            child_result_sha256=result_sha,
            enqueued_at_unix_ms=committed_at,
        )
        expected_inbox = {
            "inbox_id": prior.assignment_id,
            "inbox_kind": "child_result",
            "payload": {
                "assignment_id": prior.assignment_id,
                "child_result_record_id": result_id,
                "child_result_sha256": result_sha,
            },
        }
        return bool(
            cleanup.task_execution_id == view.execution_id
            and cleanup.assignment_id == prior.assignment_id
            and cleanup.generation == prior.current_generation
            and cleanup.session_id == prior.current_session_id
            and cleanup.runtime_absent
            and terminal == expected_terminal
            and result == expected_result
            and envelope == expected_envelope
            and inbox == expected_inbox
            and not self._result_exists(view.execution_id, prior.assignment_id)
            and self.artifact_authority.verify_report(report)
            and self._facts_have_artifacts(
                proposal,
                ((), (), _report_artifact_refs(report), (), ()),
            )
        )

    def _result_record(self, execution_id: str, assignment_id: str) -> ChildResultRecord | None:
        records = self._records_for_assignment(
            execution_id,
            CHILD_RESULT_SNAPSHOT_EVENT,
            ChildResultRecord,
            assignment_id,
        )
        return records[0] if len(records) == 1 else None

    def _verify_name_released(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        updated = _decode(ChildAssignment, proposal.facts[0].payload)
        prior = self._assignment(view, updated.assignment_id)
        result = self._result_record(view.execution_id, updated.assignment_id)
        if prior is None or result is None:
            return False
        released = self.identity_allocator.load_projection(
            prior.child_identity.agent_authority_namespace
        ).lease_by_id(prior.child_name_lease.lease_id)
        if released is None:
            return False
        release_fact: NameLeaseReleaseFact = self.identity_allocator._release_fact_for(
            prior.child_identity.agent_authority_namespace,
            prior.child_name_lease.lease_id,
        )
        result_evidence = self.task_store.child_result_evidence(
            view.execution_id,
            child_result_record_id=result.child_result_record_id,
        )
        expected = prior.model_copy(
            update={
                "child_name_lease": released,
                "updated_at_unix_ms": max(
                    released.released_at_unix_ms or result.committed_at_unix_ms,
                    prior.updated_at_unix_ms,
                ),
            }
        )
        return bool(
            prior.child_name_lease.state is NameLeaseState.RESERVED
            and released.state is NameLeaseState.RELEASED
            and released.release_reason
            is NameLeaseReleaseReason.CHILD_RESULT_RESOURCE_RELEASED
            and released.task_execution_id == view.execution_id
            and released.assignment_id == prior.assignment_id
            and released.agent == prior.child_identity.as_ref()
            and release_fact.released_lease == released
            and release_fact.child_result_ref == result.child_result_record_id
            and release_fact.child_result_payload_sha256
            == result_evidence.event_payload_sha256
            and release_fact.child_result_transaction_sha256
            == result_evidence.transaction_sha256
            and release_fact.child_result_ledger_sequence
            == result_evidence.ledger_sequence
            and updated == expected
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _verify_budget_closed(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        closure = _decode(
            ChildBudgetClosedFact,
            proposal.facts[0].payload,
        ).closure
        assignment = self._assignment(view, closure.assignment_id)
        result = self._result_record(view.execution_id, closure.assignment_id)
        report_intent = self._one_record(
            view.execution_id,
            RESULT_INTENT_EVENT,
            ChildResultIntent,
            closure.assignment_id,
        )
        budget = self._one_record(
            view.execution_id,
            BUDGET_RESERVED_EVENT,
            ChildBudgetReservation,
            closure.assignment_id,
        )
        cleanup_fact = self._one_record(
            view.execution_id,
            RUNTIME_CLEANED_EVENT,
            ChildRuntimeCleanupFact,
            closure.assignment_id,
        )
        prior_closure = self._records_for_assignment(
            view.execution_id,
            BUDGET_CLOSED_EVENT,
            ChildBudgetClosedFact,
            closure.assignment_id,
        )
        if not isinstance(cleanup_fact, ChildRuntimeCleanupFact):
            return False
        return bool(
            assignment is not None
            and result is not None
            and isinstance(report_intent, ChildResultIntent)
            and isinstance(budget, ChildBudgetReservation)
            and not prior_closure
            and assignment.child_result_record_id == result.child_result_record_id
            and assignment.budget_grant_id == budget.reservation_id
            and closure.task_execution_id == view.execution_id
            and closure.reservation_id == budget.reservation_id
            and closure.cleanup_receipt_refs
            == (cleanup_fact.cleanup.cleanup_receipt_ref,)
            and self.budget_port.verify_closure(
                closure=closure,
                reservation=budget,
                report=report_intent.report,
                result=result,
                cleanup=cleanup_fact.cleanup,
            )
            and self._facts_have_artifacts(proposal, ((),))
        )

    def _pending_envelope(
        self,
        execution_id: str,
        assignment_id: str,
    ) -> CompletionEnvelope | None:
        outbox = read_completion_outbox(self.task_store, execution_id)
        matches = tuple(
            item for item in outbox.pending if item.assignment_id == assignment_id
        )
        return matches[0] if len(matches) == 1 else None

    def _verify_completion_notified_common(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
        *,
        update_assignment: bool,
    ) -> bool:
        receipt = _decode(CompletionNotificationReceipt, proposal.facts[0].payload)
        envelope = self._pending_envelope(view.execution_id, receipt.assignment_id)
        assignment = self._assignment(view, receipt.assignment_id)
        if envelope is None or assignment is None:
            return False
        if update_assignment:
            updated = _decode(ChildAssignment, proposal.facts[1].payload)
            expected = assignment.model_copy(
                update={
                    "delivery_state": ChildDeliveryState.NOTIFIED,
                    "updated_at_unix_ms": max(
                        receipt.notified_at_unix_ms,
                        assignment.updated_at_unix_ms,
                    ),
                }
            )
            assignment_ok = bool(
                assignment.delivery_state is ChildDeliveryState.COMMITTED
                and updated == expected
            )
            artifact_shape = ((), ())
        else:
            assignment_ok = assignment.delivery_state in {
                ChildDeliveryState.NOTIFIED,
                ChildDeliveryState.RECONCILED,
            }
            artifact_shape = ((),)
        return bool(
            receipt.envelope_id == envelope.envelope_id
            and self.notifier.verify_notification(envelope, receipt)
            and assignment_ok
            and self._facts_have_artifacts(proposal, artifact_shape)
        )

    def _verify_completion_notified(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        return self._verify_completion_notified_common(
            proposal,
            view,
            update_assignment=False,
        )

    def _verify_completion_notified_assignment(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        return self._verify_completion_notified_common(
            proposal,
            view,
            update_assignment=True,
        )

    def _inbox_is_pending(self, execution_id: str, assignment_id: str) -> bool:
        _projection, inbox = self.task_store.load_projections(execution_id)
        return any(item.inbox_id == assignment_id for item in inbox.pending_items)

    def _expected_consumed_assignment(
        self,
        assignment: ChildAssignment,
        *,
        review: ParentReviewDisposition,
        consumed_at_unix_ms: int,
    ) -> ChildAssignment:
        return assignment.model_copy(
            update={
                "delivery_state": ChildDeliveryState.RECONCILED,
                "parent_review": review,
                "updated_at_unix_ms": max(
                    consumed_at_unix_ms,
                    assignment.updated_at_unix_ms,
                ),
            }
        )

    def _verify_result_consumed(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        fact = _decode(
            ChildResultConsumeAuthorizationFact,
            proposal.facts[0].payload,
        )
        auth = fact.authorization
        inbox = proposal.facts[1].payload
        updated = _decode(ChildAssignment, proposal.facts[2].payload)
        assignment = self._assignment(view, auth.assignment_id)
        if assignment is None:
            return False
        try:
            review = ParentReviewDisposition(auth.review)
        except ValueError:
            return False
        expected = self._expected_consumed_assignment(
            assignment,
            review=review,
            consumed_at_unix_ms=fact.consumed_at_unix_ms,
        )
        trusted_commit_time = _read_trusted_current_time(
            self.current_time_authority,
            view.execution_id,
        )
        return bool(
            view.task_execution.lifecycle_state is TaskLifecycleState.ACTIVE
            and review
            not in {
                ParentReviewDisposition.PENDING,
                ParentReviewDisposition.NOT_REVIEWED_DUE_FUSE,
            }
            and inbox == {"inbox_id": auth.assignment_id}
            and assignment.child_result_record_id is not None
            and assignment.delivery_state
            in {ChildDeliveryState.COMMITTED, ChildDeliveryState.NOTIFIED}
            and self._inbox_is_pending(view.execution_id, auth.assignment_id)
            and auth.task_execution_id == view.execution_id
            and auth.predecessor_sequence == view.head_sequence
            and auth.predecessor_sha256 == view.head_transaction_sha256
            and proposal.occurred_at_unix_ms == fact.consumed_at_unix_ms
            and auth.issued_at_unix_ms <= fact.consumed_at_unix_ms
            and fact.consumed_at_unix_ms <= trusted_commit_time
            and trusted_commit_time < auth.lease_deadline_unix_ms
            and auth.main_owner
            == AgentExecutionOwner(
                task_execution_id=view.execution_id,
                identity=view.main_agent.identity,
            )
            and self.authorization_port.verify_consume_authorization(
                authorization=auth,
                view=view,
                assignment=assignment,
                trusted_now_unix_ms=trusted_commit_time,
            )
            and updated == expected
            and self._facts_have_artifacts(proposal, ((), (), ()))
        )

    def _verify_fuse_reconciled(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        fact = _decode(ChildFuseReconciliationFact, proposal.facts[0].payload)
        inbox = proposal.facts[1].payload
        updated = _decode(ChildAssignment, proposal.facts[2].payload)
        assignment = self._assignment(view, updated.assignment_id)
        if assignment is None:
            return False
        expected = self._expected_consumed_assignment(
            assignment,
            review=ParentReviewDisposition.NOT_REVIEWED_DUE_FUSE,
            consumed_at_unix_ms=fact.authorization.authorized_at_unix_ms,
        )
        return bool(
            fact.authorization.task_execution_id == view.execution_id
            and fact.authorization.assignment_id == assignment.assignment_id
            and fact.authorization.generation == view.generation
            and fact.authorization.predecessor_sequence == view.head_sequence
            and fact.authorization.predecessor_sha256
            == view.head_transaction_sha256
            and inbox == {"inbox_id": assignment.assignment_id}
            and self._inbox_is_pending(view.execution_id, assignment.assignment_id)
            and assignment.child_result_record_id is not None
            and self.budget_port.verify_fuse(
                task_execution_id=view.execution_id,
                fuse=fact.fuse,
            )
            and updated == expected
            and self._facts_have_artifacts(proposal, ((), (), ()))
        )

    def _verify_cancel_result_consumed(
        self,
        proposal: PerTaskMutationProposal,
        view: LifecycleView,
    ) -> bool:
        fact = _decode(ChildCancelReconciliationFact, proposal.facts[0].payload)
        inbox = proposal.facts[1].payload
        updated = _decode(ChildAssignment, proposal.facts[2].payload)
        assignment = self._assignment(view, fact.assignment_id)
        if assignment is None:
            return False
        expected = self._expected_consumed_assignment(
            assignment,
            review=ParentReviewDisposition.NO_LONGER_NEEDED,
            consumed_at_unix_ms=fact.authorized_at_unix_ms,
        )
        return bool(
            view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
            and view.cancel_intent_recorded
            and fact.task_execution_id == view.execution_id
            and fact.generation == view.generation
            and fact.predecessor_sequence == view.head_sequence
            and fact.predecessor_sha256 == view.head_transaction_sha256
            and inbox == {"inbox_id": assignment.assignment_id}
            and self._inbox_is_pending(view.execution_id, assignment.assignment_id)
            and assignment.child_result_record_id is not None
            and updated == expected
            and self._facts_have_artifacts(proposal, ((), (), ()))
        )

    def _assignment_predecessors_are_complete(
        self,
        *,
        assignment: ChildAssignment,
        view: LifecycleView,
    ) -> bool:
        transactions = self.task_store.read_transactions(view.execution_id)
        if (
            not transactions
            or transactions[-1].sequence != view.head_sequence
            or transactions[-1].transaction_sha256
            != view.head_transaction_sha256
        ):
            return False
        intents: list[ChildSpawnIntent] = []
        prepared: list[ChildSlotReservation] = []
        identities: list[ChildIdentityReservationFact] = []
        budgets: list[ChildBudgetReservation] = []
        terminal_events = 0
        prior_assignments = 0
        for transaction in transactions:
            for event in transaction.events:
                if event.event_type == SPAWN_INTENT_EVENT:
                    candidate = _decode(ChildSpawnIntent, event.payload)
                    if candidate.request.assignment_id == assignment.assignment_id:
                        intents.append(candidate)
                elif event.event_type == SPAWN_PREPARED_EVENT:
                    candidate = _decode(ChildSlotReservation, event.payload)
                    if candidate.assignment_id == assignment.assignment_id:
                        prepared.append(candidate)
                elif event.event_type == IDENTITY_RESERVED_EVENT:
                    candidate = _decode(ChildIdentityReservationFact, event.payload)
                    if candidate.assignment_id == assignment.assignment_id:
                        identities.append(candidate)
                elif event.event_type == BUDGET_RESERVED_EVENT:
                    candidate = _decode(ChildBudgetReservation, event.payload)
                    if candidate.assignment_id == assignment.assignment_id:
                        budgets.append(candidate)
                elif event.event_type in {
                    SPAWN_ABORTED_EVENT,
                    SPAWN_COMPENSATED_EVENT,
                } and event.payload.get("assignment_id") == assignment.assignment_id:
                    terminal_events += 1
                elif event.event_type == CHILD_ASSIGNMENT_SNAPSHOT_EVENT and (
                    event.payload.get("assignment_id") == assignment.assignment_id
                ):
                    prior_assignments += 1
        if (
            len(intents) != 1
            or len(prepared) != 1
            or len(identities) != 1
            or len(budgets) != 1
            or terminal_events
            or prior_assignments
        ):
            return False
        intent = intents[0]
        claim = prepared[0]
        identity = identities[0].reservation
        budget = budgets[0]
        request = intent.request
        durable_identity = self.identity_allocator.child_reservation_for_assignment(
            namespace=view.main_agent.identity.agent_authority_namespace,
            task_execution_id=view.execution_id,
            parent_main_agent=view.main_agent.identity.as_ref(),
            assignment_id=assignment.assignment_id,
            slot_index=claim.slot_index,
        )
        parent_owner = AgentExecutionOwner(
            task_execution_id=view.execution_id,
            identity=view.main_agent.identity,
        )
        child_owner = AgentExecutionOwner(
            task_execution_id=view.execution_id,
            identity=identity.identity,
            parent_main_agent=view.main_agent.identity.as_ref(),
            assignment_id=assignment.assignment_id,
        )
        durable_budget = self.budget_port.reservation_for_assignment(
            parent_main=parent_owner,
            child=child_owner,
            assignment_id=assignment.assignment_id,
        )
        return (
            intent.request_sha256 == request.request_sha256
            and request.task_execution_id == view.execution_id
            and request.proposed_by.identity == view.main_agent.identity
            and claim.spawn_request_sha256 == intent.request_sha256
            and claim.capability_subset_sha256
            == canonical_sha256(list(sorted(request.capability_subset)))
            and identity.task_execution_id == view.execution_id
            and identity.assignment_id == assignment.assignment_id
            and identity.child_slot_index == claim.slot_index
            and durable_identity == identity
            and identity.parent_main_agent == view.main_agent.identity.as_ref()
            and not identity.published_to_task_ledger
            and budget.assignment_id == assignment.assignment_id
            and durable_budget == budget
            and assignment.task_execution_id == view.execution_id
            and assignment.parent_main_agent == view.main_agent.identity
            and assignment.child_identity == identity.identity
            and assignment.child_name_lease == identity.name_lease
            and assignment.delegated_objective == request.allocation.objective
            and assignment.completion_contract
            == request.allocation.completion_contract
            and assignment.input_artifacts == request.input_artifacts
            and assignment.capability_subset_sha256
            == claim.capability_subset_sha256
            and assignment.budget_grant_id == budget.reservation_id
            and assignment.model_option_ref == claim.route.model_option_ref
            and assignment.model_selection_reason
            == request.allocation.selection_reason
            and assignment.private_route_fingerprint
            == claim.route.private_route_fingerprint
        )

    def _compensation_intent_predecessors_are_complete(
        self,
        *,
        compensation_intent: ChildSpawnCompensationIntent,
        view: LifecycleView,
    ) -> bool:
        if any(
            item.assignment_id == compensation_intent.assignment_id
            for item in view.child_assignments
        ):
            return False
        intents: list[ChildSpawnIntent] = []
        identities: list[ChildIdentityReservationFact] = []
        budgets: list[ChildBudgetReservation] = []
        prepared = False
        terminal = False
        prior_compensation_intent = False
        for transaction in self.task_store.read_transactions(view.execution_id):
            for event in transaction.events:
                if event.event_type == SPAWN_INTENT_EVENT:
                    item = _decode(ChildSpawnIntent, event.payload)
                    if (
                        item.request.assignment_id
                        == compensation_intent.assignment_id
                    ):
                        intents.append(item)
                elif event.event_type == SPAWN_PREPARED_EVENT:
                    item = _decode(ChildSlotReservation, event.payload)
                    if item.assignment_id == compensation_intent.assignment_id:
                        prepared = True
                elif event.event_type == SPAWN_SLOT_RELEASED_EVENT and (
                    event.payload.get("assignment_id")
                    == compensation_intent.assignment_id
                ):
                    prepared = False
                elif event.event_type == IDENTITY_RESERVED_EVENT:
                    item = _decode(ChildIdentityReservationFact, event.payload)
                    if item.assignment_id == compensation_intent.assignment_id:
                        identities.append(item)
                elif event.event_type == BUDGET_RESERVED_EVENT:
                    item = _decode(ChildBudgetReservation, event.payload)
                    if item.assignment_id == compensation_intent.assignment_id:
                        budgets.append(item)
                elif event.event_type in {
                    SPAWN_ABORTED_EVENT,
                    SPAWN_COMPENSATED_EVENT,
                } and event.payload.get("assignment_id") == (
                    compensation_intent.assignment_id
                ):
                    terminal = True
                elif event.event_type == SPAWN_COMPENSATION_INTENT_EVENT and (
                    event.payload.get("assignment_id")
                    == compensation_intent.assignment_id
                ):
                    prior_compensation_intent = True
        if (
            len(intents) != 1
            or len(identities) != 1
            or len(budgets) > 1
            or not prepared
            or terminal
            or prior_compensation_intent
        ):
            return False
        intent = intents[0]
        identity = identities[0].reservation
        budget = budgets[0] if budgets else None
        claim = next(
            (
                item
                for item in self._active_prepared_claims(view.execution_id).values()
                if item.assignment_id == compensation_intent.assignment_id
            ),
            None,
        )
        if claim is None:
            return False
        durable_identity = self.identity_allocator.child_reservation_for_assignment(
            namespace=view.main_agent.identity.agent_authority_namespace,
            task_execution_id=view.execution_id,
            parent_main_agent=view.main_agent.identity.as_ref(),
            assignment_id=compensation_intent.assignment_id,
            slot_index=claim.slot_index,
        )
        parent_owner = AgentExecutionOwner(
            task_execution_id=view.execution_id,
            identity=view.main_agent.identity,
        )
        child_owner = AgentExecutionOwner(
            task_execution_id=view.execution_id,
            identity=identity.identity,
            parent_main_agent=view.main_agent.identity.as_ref(),
            assignment_id=compensation_intent.assignment_id,
        )
        durable_budget = self.budget_port.reservation_for_assignment(
            parent_main=parent_owner,
            child=child_owner,
            assignment_id=compensation_intent.assignment_id,
        )
        failure = compensation_intent.budget_reservation_failure
        if compensation_intent.reason == "budget_reservation_failed":
            reason_is_canonical = bool(
                failure is not None
                and self.budget_port.verify_reservation_failure(
                    failure=failure,
                    parent_main=parent_owner,
                    child=child_owner,
                    assignment_id=compensation_intent.assignment_id,
                    requested=intent.request.allocation.requested_tranche,
                    idempotency_key=_stable_ref(
                        "b08-budget-reserve",
                        view.execution_id,
                        compensation_intent.assignment_id,
                    ),
                )
            )
        else:
            reason_is_canonical = bool(
                failure is None
                and view.task_execution.lifecycle_state
                is TaskLifecycleState.CANCELLING
                and view.cancel_intent_recorded
            )
        return (
            compensation_intent.task_execution_id == view.execution_id
            and reason_is_canonical
            and compensation_intent.spawn_intent_sha256
            == intent.request_sha256
            and compensation_intent.identity_reservation_id
            == identity.reservation_id
            and compensation_intent.identity_reservation_sha256
            == canonical_sha256(identity)
            and compensation_intent.name_lease_id
            == identity.name_lease.lease_id
            and identity.child_slot_index == claim.slot_index
            and durable_identity == identity
            and not identity.published_to_task_ledger
            and (
                (
                    compensation_intent.expected_budget_reservation_id is None
                    and budget is None
                    and durable_budget is None
                )
                or (
                    budget is not None
                    and compensation_intent.expected_budget_reservation_id
                    == budget.reservation_id
                    and compensation_intent.expected_budget_reservation_sha256
                    == budget.reservation_sha256
                    and durable_budget == budget
                )
            )
        )

    def _active_prepared_claims(
        self,
        execution_id: str,
    ) -> dict[str, ChildSlotReservation]:
        claims: dict[str, ChildSlotReservation] = {}
        for transaction in self.task_store.read_transactions(execution_id):
            for event in transaction.events:
                if event.event_type == SPAWN_PREPARED_EVENT:
                    claim = _decode(ChildSlotReservation, event.payload)
                    claims[claim.assignment_id] = claim
                elif event.event_type == SPAWN_SLOT_RELEASED_EVENT:
                    release = _decode(ChildSlotReleased, event.payload)
                    claims.pop(release.assignment_id, None)
        return claims

    def _next_free_slot(self, view: LifecycleView) -> int:
        assignments = {item.assignment_id: item for item in view.child_assignments}
        occupied = {
            claim.slot_index
            for claim in self._active_prepared_claims(view.execution_id).values()
            if (
                assignments.get(claim.assignment_id) is None
                or assignments[claim.assignment_id].resource_state
                is not ChildResourceState.RELEASED
            )
        }
        free = 0
        while free in occupied:
            free += 1
        return free

    def _child_name_pool_is_exhausted(self, view: LifecycleView) -> bool:
        try:
            self.identity_allocator._select_name(
                self.name_catalog.snapshots_for_allocator(pool=NamePool.CHILD),
                lease_kind=NameLeaseKind.CHILD,
                projection=self.identity_allocator.load_projection(
                    view.main_agent.identity.agent_authority_namespace
                ),
            )
        except NamePoolExhaustedError:
            return True
        return False

    def _identity_fact_for(
        self,
        execution_id: str,
        assignment_id: str,
    ) -> ChildIdentityReservationFact | None:
        matches: list[ChildIdentityReservationFact] = []
        for transaction in self.task_store.read_transactions(execution_id):
            for event in transaction.events:
                if event.event_type != IDENTITY_RESERVED_EVENT:
                    continue
                value = _decode(ChildIdentityReservationFact, event.payload)
                if value.assignment_id == assignment_id:
                    matches.append(value)
        if len(matches) > 1:
            raise ValueError("Child identity predecessor is ambiguous")
        return matches[0] if matches else None

    def _validate_fact(self, fact: DomainMutationFact, view: LifecycleView):
        event_type = fact.event_type
        if event_type == SPAWN_INTENT_EVENT:
            value = _decode(ChildSpawnIntent, fact.payload)
            if (
                value.request.task_execution_id != view.execution_id
                or value.request.proposed_by.identity != view.main_agent.identity
            ):
                raise ValueError("foreign Child spawn intent")
            return value
        if event_type == SPAWN_PREPARED_EVENT:
            return _decode(ChildSlotReservation, fact.payload)
        if event_type == SPAWN_SLOT_RELEASED_EVENT:
            return _decode(ChildSlotReleased, fact.payload)
        if event_type == SPAWN_ABORTED_EVENT:
            return _decode(ChildSpawnAborted, fact.payload)
        if event_type == SPAWN_COMPENSATED_EVENT:
            return _decode(UnpublishedChildCompensationFact, fact.payload)
        if event_type == SPAWN_COMPENSATION_INTENT_EVENT:
            return _decode(ChildSpawnCompensationIntent, fact.payload)
        if event_type == IDENTITY_RESERVED_EVENT:
            value = _decode(ChildIdentityReservationFact, fact.payload)
            claim = self._active_prepared_claims(view.execution_id).get(
                value.assignment_id
            )
            durable = (
                self.identity_allocator.child_reservation_for_assignment(
                    namespace=view.main_agent.identity.agent_authority_namespace,
                    task_execution_id=view.execution_id,
                    parent_main_agent=view.main_agent.identity.as_ref(),
                    assignment_id=value.assignment_id,
                    slot_index=claim.slot_index,
                )
                if claim is not None
                else None
            )
            if (
                value.reservation.task_execution_id != view.execution_id
                or value.reservation.parent_main_agent
                != view.main_agent.identity.as_ref()
                or claim is None
                or value.reservation.child_slot_index != claim.slot_index
                or durable != value.reservation
            ):
                raise ValueError("foreign Child identity reservation")
            return value
        if event_type == BUDGET_RESERVED_EVENT:
            value = _decode(ChildBudgetReservation, fact.payload)
            if value.task_execution_id != view.execution_id:
                raise ValueError("foreign Child budget reservation")
            identity_fact = self._identity_fact_for(
                view.execution_id,
                value.assignment_id,
            )
            if identity_fact is None:
                raise ValueError("Child budget lacks its identity predecessor")
            parent_owner = AgentExecutionOwner(
                task_execution_id=view.execution_id,
                identity=view.main_agent.identity,
            )
            child_owner = AgentExecutionOwner(
                task_execution_id=view.execution_id,
                identity=identity_fact.reservation.identity,
                parent_main_agent=view.main_agent.identity.as_ref(),
                assignment_id=value.assignment_id,
            )
            durable = self.budget_port.reservation_for_assignment(
                parent_main=parent_owner,
                child=child_owner,
                assignment_id=value.assignment_id,
            )
            if durable != value:
                raise ValueError("Child budget fact differs from B06 durable truth")
            return value
        if event_type == RUNTIME_LAUNCHED_EVENT:
            value = _decode(ChildRuntimeLease, fact.payload)
            if value.task_execution_id != view.execution_id:
                raise ValueError("foreign Child runtime lease")
            return value
        if event_type == RUNTIME_LAUNCH_ABORTED_EVENT:
            value = _decode(ChildRuntimeLaunchAbortReceipt, fact.payload)
            if (
                value.task_execution_id != view.execution_id
                or not self.runtime_port.verify_launch_abort(
                    value,
                    task_execution_id=view.execution_id,
                    assignment_id=value.assignment_id,
                )
            ):
                raise ValueError("foreign Child launch-abort receipt")
            return value
        if event_type == DISPATCH_RECORDED_EVENT:
            value = _decode(ChildDispatchReceipt, fact.payload)
            if value.task_execution_id != view.execution_id:
                raise ValueError("foreign Child dispatch receipt")
            return value
        if event_type == RESULT_INTENT_EVENT:
            return _decode(ChildResultIntent, fact.payload)
        if event_type == RUNTIME_CLEANED_EVENT:
            value = _decode(ChildRuntimeCleanupFact, fact.payload)
            if value.cleanup.task_execution_id != view.execution_id:
                raise ValueError("foreign Child runtime cleanup")
            return value
        if event_type == RUNTIME_CLEANUP_REJECTED_EVENT:
            value = _decode(ChildRuntimeCleanupRejectedFact, fact.payload)
            if value.cleanup.task_execution_id != view.execution_id:
                raise ValueError("foreign rejected Child runtime cleanup")
            return value
        if event_type == RUNTIME_OBSERVED_EVENT:
            value = _decode(ChildRuntimeObservation, fact.payload)
            if value.task_execution_id != view.execution_id:
                raise ValueError("foreign Child runtime observation")
            return value
        if event_type == RUNTIME_CANCELLED_EVENT:
            value = _decode(ChildRuntimeCancelReceipt, fact.payload)
            if value.task_execution_id != view.execution_id:
                raise ValueError("foreign Child runtime cancellation")
            return value
        if event_type == BUDGET_CLOSED_EVENT:
            value = _decode(ChildBudgetClosedFact, fact.payload)
            if value.closure.task_execution_id != view.execution_id:
                raise ValueError("foreign Child budget closure")
            return value
        if event_type == CHILD_ASSIGNMENT_SNAPSHOT_EVENT:
            value = _decode(ChildAssignment, fact.payload)
            if value.task_execution_id != view.execution_id:
                raise ValueError("foreign Child assignment")
            return value
        if event_type == CHILD_RESULT_SNAPSHOT_EVENT:
            value = _decode(ChildResultRecord, fact.payload)
            if value.task_execution_id != view.execution_id:
                raise ValueError("foreign Child result")
            return value
        if event_type == COMPLETION_ENQUEUED_EVENT:
            return _decode(CompletionEnvelope, fact.payload)
        if event_type == COMPLETION_NOTIFIED_EVENT:
            return _decode(CompletionNotificationReceipt, fact.payload)
        if event_type == RESULT_CONSUME_AUTHORIZED_EVENT:
            return _decode(ChildResultConsumeAuthorizationFact, fact.payload)
        if event_type == FUSE_RECONCILIATION_AUTHORIZED_EVENT:
            return _decode(ChildFuseReconciliationFact, fact.payload)
        if event_type == CANCEL_RECONCILIATION_AUTHORIZED_EVENT:
            return _decode(ChildCancelReconciliationFact, fact.payload)
        if event_type == INBOX_UPSERT_EVENT:
            if (
                set(fact.payload) != {"inbox_id", "inbox_kind", "payload"}
                or fact.payload.get("inbox_kind") != "child_result"
            ):
                raise ValueError("invalid Child inbox upsert")
            return fact.payload
        if event_type == INBOX_CONSUMED_EVENT:
            if set(fact.payload) != {"inbox_id"}:
                raise ValueError("invalid Child inbox consumption")
            return fact.payload
        raise ValueError("unknown B08 fact")


def _fact(event_type: str, value, *, artifacts=()) -> DomainMutationFact:
    payload = value.model_dump(mode="json") if isinstance(value, WorkbenchV2Contract) else value
    fact = DomainMutationFact(
        event_type=event_type,
        payload=payload,
        artifact_refs=artifacts,
    )
    if isinstance(value, WorkbenchV2Contract):
        remember_domain_payload(fact, lineage=type(value), envelope=None, body=value)
    return fact


def _stable_ref(prefix: str, *parts: str) -> str:
    digest = hashlib.sha256("\0".join(parts).encode("utf-8")).hexdigest()
    return f"{prefix}-{digest[:48]}"


def _reserved_identity_snapshot(reservation: IdentityReservation) -> IdentityReservation:
    return reservation.model_copy(
        update={
            "published_to_task_ledger": False,
            "published_task_ledger_sequence": None,
            "published_allocator_sequence": None,
            "publication_evidence": None,
        }
    )


def _b08_startup_recovery_writer_is_exact(
    controller: object,
    *,
    store: object,
    execution_id: str,
    source_head_sha256: str,
) -> bool:
    from .admission import _b04_b08_controller_recovery_is_current

    if (
        type(controller) is not ChildDelegationController
        or type(store) is not TaskExecutionStore
        or controller.task_store is not store
        or controller.lifecycle.task_store is not store
        or not _b04_b08_controller_recovery_is_current(
            controller,
            execution_id,
        )
    ):
        return False
    head = store.load_head(execution_id)
    return head.transaction_sha256 == source_head_sha256


class ChildDelegationController:
    """Strict one-layer Child controller, enabled only by an exact composition."""

    def __init__(
        self,
        *,
        lifecycle: LifecycleController,
        task_store: TaskExecutionStore,
        identity_allocator: IdentityAllocator,
        name_catalog: NameCatalog,
        budget_port: ChildTranchePort,
        runtime_port: ChildRuntimePort,
        authorization_port: ChildAuthorizationVerifierPort,
        artifact_authority: ChildArtifactAuthorityPort,
        notifier: CompletionNotifier,
        allowed_model_refs: Callable[[LifecycleView], tuple[str, ...]],
        route_resolver: Callable[[str], ChildModelRoute],
        parent_capabilities: Callable[[LifecycleView], tuple[str, ...]],
        _test_composition_capability: object | None = None,
        _production_composition_capability: object | None = None,
        _test_only: bool = False,
        slot_limit: Callable[[LifecycleView], int] | None = None,
        clock: Callable[[], int] | None = None,
        current_time_authority: ChildCurrentTimeAuthorityPort | None = None,
        final_store: FinalLedgerStore | None = None,
    ) -> None:
        if _test_only:
            composition_capability = _test_composition_capability
            if composition_capability is None:
                raise ChildAuthorizationError(
                    "B08 test controller requires its composition capability"
                )
        else:
            composition_capability = _production_composition_capability
        if composition_capability is None:
            raise ChildAuthorizationError(
                "B08 production controller is dormant until the unique v2 composer exists"
            )
        lifecycle._validate_child_controller_composition_capability(
            composition_capability
        )
        if not _test_only and not getattr(
            composition_capability,
            "_production",
            False,
        ):
            raise ChildAuthorizationError(
                "B08 production controller lacks its production capability"
            )
        if current_time_authority is None:
            raise ChildAuthorizationError(
                "B08 test controller requires a typed current-time authority"
            )
        if lifecycle.task_store is not task_store:
            raise ValueError("B08 lifecycle and controller must share the exact Task store")
        if task_store.data_root.resolve() != identity_allocator.data_root.resolve():
            raise ValueError("B08 stores must share one canonical data root")
        if (
            artifact_authority.task_store is not task_store
            or Path(task_store.data_root).resolve()
            != Path(artifact_authority.data_root).resolve()
        ):
            raise ValueError(
                "B08 artifact authority must bind the exact canonical Task store"
            )
        self.lifecycle = lifecycle
        self.task_store = task_store
        self.identity_allocator = identity_allocator
        self.name_catalog = name_catalog
        self.budget_port = budget_port
        self.runtime_port = runtime_port
        self.authorization_port = authorization_port
        self.artifact_authority = artifact_authority
        self.notifier = notifier
        self.allowed_model_refs = allowed_model_refs
        self.route_resolver = route_resolver
        self.parent_capabilities = parent_capabilities
        self.slot_limit = slot_limit or (lambda _view: 3)
        self.clock = clock or (lambda: time.time_ns() // 1_000_000)
        self.current_time_authority = current_time_authority
        self.final_store = final_store or FinalLedgerStore(task_store.data_root)
        if self.final_store.data_root != task_store.data_root:
            raise ValueError("B08 FinalLedger store must share the canonical data root")
        self._production_composition_capability = (
            None if _test_only else composition_capability
        )
        self.data_root = Path(task_store.data_root).resolve()
        # The BUDGET_CLOSED fact is durable authority.  This local index only
        # avoids reopening it on every ordinary Main turn; a fresh controller
        # rebuilds an entry from that fact before it treats a result as settled.
        self._settled_child_results: dict[str, set[tuple[str, str]]] = {}
        self._writer: ChildLifecycleWriterPort = lifecycle._mint_child_lifecycle_writer(
            composition_capability=composition_capability,
        )

    @staticmethod
    def _result_key(result: ChildResultRecord) -> tuple[str, str]:
        return result.assignment_id, result.child_result_record_id

    def _result_budget_is_closed(self, result: ChildResultRecord) -> bool:
        return self._result_key(result) in self._settled_child_results.get(
            result.task_execution_id,
            set(),
        )

    def _mark_result_budget_closed(self, result: ChildResultRecord) -> None:
        self._settled_child_results.setdefault(result.task_execution_id, set()).add(
            self._result_key(result)
        )

    def _now(self, execution_id: str) -> int:
        return _read_trusted_current_time(
            self.current_time_authority,
            execution_id,
        )

    @property
    def production_composed(self) -> bool:
        capability = getattr(
            self,
            "_production_composition_capability",
            None,
        )
        lifecycle = getattr(self, "lifecycle", None)
        try:
            verifier = lifecycle._domain_mutation_verifiers.get(
                CHILD_CONTROLLER_AUTHORITY_REF
            )
            return bool(
                type(lifecycle) is LifecycleController
                and getattr(capability, "_production", False)
                and getattr(verifier, "production_composed", False)
                and lifecycle.task_store is self.task_store
                and lifecycle._validate_child_controller_composition_capability(
                    capability
                )
                is None
            )
        except (AttributeError, RuntimeError, TypeError, ValueError):
            return False

    def _lock_path(self, execution_id: str) -> Path:
        digest = hashlib.sha256(execution_id.encode("utf-8")).hexdigest()
        return self.data_root / "b08" / "child_locks" / f"{digest}.lock"

    def _events(self, execution_id: str):
        return self.lifecycle.read_domain_events(execution_id).events

    def _records(self, execution_id: str, event_type: str, model_type):
        return _child_records_index(
            self.task_store, execution_id, event_type, model_type,
        ).records

    def _latest_by_assignment(self, execution_id: str, event_type: str, model_type):
        records = self._records(execution_id, event_type, model_type)
        return {record.assignment_id: record for record in records}

    @staticmethod
    def _assignment(view: LifecycleView, assignment_id: str) -> ChildAssignment | None:
        return next(
            (
                assignment
                for assignment in view.child_assignments
                if assignment.assignment_id == assignment_id
            ),
            None,
        )

    def _commit(
        self,
        *,
        execution_id: str,
        operation: str,
        command_id: str,
        occurred_at_unix_ms: int,
        build_facts: Callable[[LifecycleView], tuple[DomainMutationFact, ...]],
    ) -> LifecycleView:
        last_error: LifecycleConflictError | None = None
        for _attempt in range(4):
            view = self.lifecycle.read_lifecycle_view(execution_id)
            trusted_now = _read_trusted_current_time(
                self.current_time_authority,
                execution_id,
            )
            proposal_time = max(
                occurred_at_unix_ms,
                view.task_execution.updated_at_unix_ms,
            )
            if proposal_time > trusted_now:
                raise ChildAuthorizationError(
                    "Child lifecycle proposal cannot be future-dated"
                )
            proposal = PerTaskMutationProposal(
                authority_ref=CHILD_CONTROLLER_AUTHORITY_REF,
                operation=operation,
                facts=build_facts(view),
                occurred_at_unix_ms=proposal_time,
            )
            try:
                return self._writer.commit(
                    execution_id=execution_id,
                    expected_head_sequence=view.head_sequence,
                    expected_head_transaction_sha256=view.head_transaction_sha256,
                    expected_generation=view.generation,
                    command_id=command_id,
                    proposal=proposal,
                )
            except LifecycleConflictError as exc:
                last_error = exc
        raise ChildSagaConflictError("Child ledger mutation did not converge") from last_error

    def _spawn_intent(self, execution_id: str, assignment_id: str) -> ChildSpawnIntent | None:
        matches = [
            item
            for item in self._records(execution_id, SPAWN_INTENT_EVENT, ChildSpawnIntent)
            if item.request.assignment_id == assignment_id
        ]
        if len(matches) > 1 and len({item.request_sha256 for item in matches}) != 1:
            raise ChildSagaConflictError("Child spawn intent is ambiguous")
        return matches[-1] if matches else None

    def _spawn_terminal(
        self,
        execution_id: str,
        assignment_id: str,
    ) -> ChildSpawnAborted | UnpublishedChildCompensationFact | None:
        matches: list[ChildSpawnAborted | UnpublishedChildCompensationFact] = []
        for event in self._events(execution_id):
            if event.event_type == SPAWN_ABORTED_EVENT:
                value = _decode(ChildSpawnAborted, event.payload)
            elif event.event_type == SPAWN_COMPENSATED_EVENT:
                value = _decode(UnpublishedChildCompensationFact, event.payload)
            else:
                continue
            if value.assignment_id == assignment_id:
                matches.append(value)
        if len(matches) > 1:
            raise ChildSagaConflictError("Child spawn has multiple terminal facts")
        return matches[0] if matches else None

    def _spawn_compensation_intent(
        self,
        execution_id: str,
        assignment_id: str,
    ) -> ChildSpawnCompensationIntent | None:
        matches = tuple(
            item
            for item in self._records(
                execution_id,
                SPAWN_COMPENSATION_INTENT_EVENT,
                ChildSpawnCompensationIntent,
            )
            if item.assignment_id == assignment_id
        )
        if len(matches) > 1:
            raise ChildSagaConflictError(
                "unpublished Child compensation intent is ambiguous"
            )
        return matches[0] if matches else None

    def _ensure_compensated_identity(
        self,
        *,
        fact: UnpublishedChildCompensationFact,
        reservation: IdentityReservation,
    ) -> None:
        if fact.identity_reservation_id != reservation.reservation_id:
            raise ChildSagaConflictError(
                "Child spawn compensation binds another identity reservation"
            )
        self.identity_allocator.compensate_unpublished_child(
            namespace=reservation.identity.agent_authority_namespace,
            reservation_id=reservation.reservation_id,
            task_store=self.task_store,
            compensated_at_unix_ms=max(
                self._now(reservation.task_execution_id),
                fact.compensated_at_unix_ms,
            ),
        )

    def _allocator_identity_truth(
        self,
        *,
        execution_id: str,
        assignment_id: str,
        prepared: ChildSlotReservation | None,
    ) -> IdentityReservation | None:
        view = self.lifecycle.read_lifecycle_view(execution_id)
        reservation = self.identity_allocator.child_reservation_for_assignment(
            namespace=view.main_agent.identity.agent_authority_namespace,
            task_execution_id=execution_id,
            parent_main_agent=view.main_agent.identity.as_ref(),
            assignment_id=assignment_id,
        )
        if (
            reservation is not None
            and prepared is not None
            and reservation.child_slot_index != prepared.slot_index
        ):
            raise ChildSagaConflictError(
                "durable Child identity is bound to another slot"
            )
        return reservation

    def _restore_identity_fact_locked(
        self,
        intent: ChildSpawnIntent,
    ) -> ChildIdentityReservationFact | None:
        execution_id = intent.request.task_execution_id
        assignment_id = intent.request.assignment_id
        prepared = self._prepared(execution_id, assignment_id)
        durable = self._allocator_identity_truth(
            execution_id=execution_id,
            assignment_id=assignment_id,
            prepared=prepared,
        )
        current = self._identity_fact(execution_id, assignment_id)
        if current is not None:
            if (
                durable is None
                or _reserved_identity_snapshot(durable) != current.reservation
            ):
                raise ChildSagaConflictError(
                    "Child identity fact differs from allocator durable truth"
                )
            return current
        if durable is None:
            return None
        if prepared is None:
            raise ChildSagaConflictError(
                "allocator Child identity lacks its durable slot preparation"
            )
        restored = ChildIdentityReservationFact(
            assignment_id=assignment_id,
            reservation=durable,
        )
        self._commit(
            execution_id=execution_id,
            operation="identity-reserved",
            command_id=_stable_ref("b08-identity", execution_id, assignment_id),
            occurred_at_unix_ms=durable.reserved_at_unix_ms,
            build_facts=lambda _view: (_fact(IDENTITY_RESERVED_EVENT, restored),),
        )
        return restored

    def _restore_budget_fact_locked(
        self,
        intent: ChildSpawnIntent,
        *,
        identity_fact: ChildIdentityReservationFact | None = None,
    ) -> ChildBudgetReservation | None:
        """Restore B08's Task fact from the exact durable B06 tranche truth."""

        execution_id = intent.request.task_execution_id
        assignment_id = intent.request.assignment_id
        identity_fact = identity_fact or self._identity_fact(
            execution_id,
            assignment_id,
        )
        current = self._budget_fact(execution_id, assignment_id)
        if identity_fact is None:
            if current is not None:
                raise ChildSagaConflictError(
                    "Child budget fact exists without its durable identity fact"
                )
            # B06 Child tranches require the exact allocator-issued Child owner.
            # With allocator truth absent, no valid exact B06 lookup key exists.
            return None

        view = self.lifecycle.read_lifecycle_view(execution_id)
        parent = AgentExecutionOwner(
            task_execution_id=execution_id,
            identity=view.main_agent.identity,
        )
        child = AgentExecutionOwner(
            task_execution_id=execution_id,
            identity=identity_fact.reservation.identity,
            parent_main_agent=view.main_agent.identity.as_ref(),
            assignment_id=assignment_id,
        )
        durable = self.budget_port.reservation_for_assignment(
            parent_main=parent,
            child=child,
            assignment_id=assignment_id,
        )
        if current is not None:
            if durable is None or canonical_sha256(durable) != canonical_sha256(current):
                raise ChildSagaConflictError(
                    "Child budget fact differs from exact B06 durable truth"
                )
            return current
        if durable is None:
            return None
        if durable.assignment_id != assignment_id:
            raise ChildSagaConflictError(
                "B06 returned a tranche for another Child assignment"
            )
        prepared = self._prepared(execution_id, assignment_id)
        if prepared is None:
            raise ChildSagaConflictError(
                "durable Child tranche lacks its active slot preparation"
            )
        self._commit(
            execution_id=execution_id,
            operation="budget-reserved",
            command_id=_stable_ref(
                "b08-budget-fact",
                execution_id,
                assignment_id,
            ),
            occurred_at_unix_ms=durable.reserved_at_unix_ms,
            build_facts=lambda _view: (_fact(BUDGET_RESERVED_EVENT, durable),),
        )
        return durable

    def _abort_without_identity(
        self,
        *,
        intent: ChildSpawnIntent,
        prepared: ChildSlotReservation | None,
        reason: str,
        at: int,
    ) -> None:
        execution_id = intent.request.task_execution_id
        if self._allocator_identity_truth(
            execution_id=execution_id,
            assignment_id=intent.request.assignment_id,
            prepared=prepared,
        ) is not None:
            raise ChildSagaConflictError(
                "cannot abort while allocator retains a Child identity"
            )
        terminal = self._spawn_terminal(execution_id, intent.request.assignment_id)
        if terminal is not None:
            return
        aborted = ChildSpawnAborted(
            task_execution_id=execution_id,
            assignment_id=intent.request.assignment_id,
            spawn_intent_sha256=intent.request_sha256,
            terminal_stage="prepared" if prepared is not None else "intent",
            reason=reason,
            aborted_at_unix_ms=at,
        )
        if prepared is None:
            operation = "spawn-aborted"
            facts = (_fact(SPAWN_ABORTED_EVENT, aborted),)
        else:
            release = ChildSlotReleased(
                assignment_id=intent.request.assignment_id,
                slot_index=prepared.slot_index,
                reason=reason,
                released_at_unix_ms=at,
            )
            operation = "prepared-aborted"
            facts = (
                _fact(SPAWN_SLOT_RELEASED_EVENT, release),
                _fact(SPAWN_ABORTED_EVENT, aborted),
            )
        self._commit(
            execution_id=execution_id,
            operation=operation,
            command_id=_stable_ref(
                "b08-spawn-aborted",
                execution_id,
                intent.request.assignment_id,
            ),
            occurred_at_unix_ms=at,
            build_facts=lambda _view: facts,
        )

    def _compensate_unpublished_locked(
        self,
        *,
        intent: ChildSpawnIntent,
        reason: str,
        at: int,
    ) -> None:
        execution_id = intent.request.task_execution_id
        assignment_id = intent.request.assignment_id
        identity_fact = self._restore_identity_fact_locked(intent)
        budget = self._restore_budget_fact_locked(
            intent,
            identity_fact=identity_fact,
        )
        terminal = self._spawn_terminal(execution_id, assignment_id)
        if terminal is not None:
            if (
                isinstance(terminal, UnpublishedChildCompensationFact)
                and identity_fact is not None
            ):
                self._ensure_compensated_identity(
                    fact=terminal,
                    reservation=identity_fact.reservation,
                )
            return
        prepared = self._prepared(execution_id, assignment_id)
        if identity_fact is None:
            self._abort_without_identity(
                intent=intent,
                prepared=prepared,
                reason=reason,
                at=at,
            )
            return
        if prepared is None:
            raise ChildSagaConflictError(
                "unpublished Child identity lacks its durable slot preparation"
            )
        reservation = identity_fact.reservation
        view = self.lifecycle.read_lifecycle_view(execution_id)
        parent = AgentExecutionOwner(
            task_execution_id=execution_id,
            identity=view.main_agent.identity,
        )
        child = AgentExecutionOwner(
            task_execution_id=execution_id,
            identity=reservation.identity,
            parent_main_agent=view.main_agent.identity.as_ref(),
            assignment_id=assignment_id,
        )
        compensation_intent = self._spawn_compensation_intent(
            execution_id,
            assignment_id,
        )
        effective_reason = (
            compensation_intent.reason
            if compensation_intent is not None
            else reason
        )
        reserve_key = _stable_ref(
            "b08-budget-reserve",
            execution_id,
            assignment_id,
        )
        reservation_failure = None
        if effective_reason == "budget_reservation_failed":
            reservation_failure = (
                self.budget_port.reservation_failure_for_assignment(
                    parent_main=parent,
                    child=child,
                    assignment_id=assignment_id,
                    requested=intent.request.allocation.requested_tranche,
                    idempotency_key=reserve_key,
                )
            )
            if (
                reservation_failure is None
                or not self.budget_port.verify_reservation_failure(
                    failure=reservation_failure,
                    parent_main=parent,
                    child=child,
                    assignment_id=assignment_id,
                    requested=intent.request.allocation.requested_tranche,
                    idempotency_key=reserve_key,
                )
            ):
                raise ChildUnpublishedBudgetCompensationError(
                    "Child budget failure lacks its exact durable B06 receipt"
                )
        elif (
            effective_reason != "parent_cancelled"
            or view.task_execution.lifecycle_state
            is not TaskLifecycleState.CANCELLING
            or not view.cancel_intent_recorded
        ):
            raise ChildAuthorizationError(
                "Child compensation lacks a canonical controller reason"
            )
        expected_compensation_intent = ChildSpawnCompensationIntent(
            compensation_intent_ref=_stable_ref(
                "b08-spawn-compensation-intent",
                execution_id,
                assignment_id,
            ),
            task_execution_id=execution_id,
            assignment_id=assignment_id,
            spawn_intent_sha256=intent.request_sha256,
            identity_reservation_id=reservation.reservation_id,
            identity_reservation_sha256=canonical_sha256(reservation),
            name_lease_id=reservation.name_lease.lease_id,
            expected_budget_reservation_id=(
                budget.reservation_id if budget is not None else None
            ),
            expected_budget_reservation_sha256=(
                budget.reservation_sha256 if budget is not None else None
            ),
            budget_reservation_failure=reservation_failure,
            reason=effective_reason,
            requested_at_unix_ms=at,
        )
        if compensation_intent is None:
            self._commit(
                execution_id=execution_id,
                operation="spawn-compensation-intent",
                command_id=_stable_ref(
                    "b08-spawn-compensation-intent-fact",
                    execution_id,
                    assignment_id,
                ),
                occurred_at_unix_ms=at,
                build_facts=lambda _view: (
                    _fact(
                        SPAWN_COMPENSATION_INTENT_EVENT,
                        expected_compensation_intent,
                    ),
                ),
            )
            compensation_intent = expected_compensation_intent
        else:
            immutable_fields = {
                "compensation_intent_ref",
                "task_execution_id",
                "assignment_id",
                "spawn_intent_sha256",
                "identity_reservation_id",
                "identity_reservation_sha256",
                "name_lease_id",
                "expected_budget_reservation_id",
                "expected_budget_reservation_sha256",
                "budget_reservation_failure",
                "reason",
            }
            if any(
                getattr(compensation_intent, field)
                != getattr(expected_compensation_intent, field)
                for field in immutable_fields
            ):
                raise ChildSagaConflictError(
                    "unpublished Child compensation intent conflicts"
                )
            effective_reason = compensation_intent.reason
        compensation = self.budget_port.compensate_unpublished(
            parent_main=parent,
            child=child,
            assignment_id=assignment_id,
            reservation=budget,
            reservation_idempotency_key=reserve_key,
            compensation_intent_ref=(
                compensation_intent.compensation_intent_ref
            ),
            reason=effective_reason,
            idempotency_key=_stable_ref(
                "b08-budget-compensate",
                execution_id,
                assignment_id,
            ),
            compensated_at_unix_ms=at,
        )
        if (
            compensation.task_execution_id != execution_id
            or compensation.assignment_id != assignment_id
            or not compensation.budget_closed
        ):
            raise ChildSagaConflictError(
                "unpublished Child budget compensation is foreign or open"
            )
        if budget is not None and (
            compensation.disposition
            is not ChildBudgetCompensationDisposition.COMPENSATED
            or compensation.reservation_id != budget.reservation_id
            or compensation.reservation_sha256 != budget.reservation_sha256
        ):
            raise ChildSagaConflictError(
                "durable Child tranche was not exactly compensated"
            )

        def build_compensation(
            current: LifecycleView,
        ) -> tuple[DomainMutationFact, ...]:
            fact = UnpublishedChildCompensationFact(
                schema_version="2.0",
                task_execution_id=execution_id,
                assignment_id=assignment_id,
                spawn_intent_sha256=intent.request_sha256,
                identity_reservation_id=reservation.reservation_id,
                identity_reservation_sha256=canonical_sha256(reservation),
                name_lease_id=reservation.name_lease.lease_id,
                name_lease_sha256=canonical_sha256(reservation.name_lease),
                budget_disposition=compensation.disposition.value,
                budget_reservation_id=compensation.reservation_id,
                budget_reservation_sha256=compensation.reservation_sha256,
                budget_compensation_receipt_ref=(
                    compensation.compensation_receipt_ref
                ),
                budget_state_sha256=compensation.budget_state_sha256,
                budget_state_revision=compensation.budget_state_revision,
                compensation_reason=effective_reason,
                no_assignment_predecessor_sequence=current.head_sequence,
                no_assignment_predecessor_sha256=(
                    current.head_transaction_sha256
                ),
                compensated_at_unix_ms=compensation.compensated_at_unix_ms,
            )
            release = ChildSlotReleased(
                assignment_id=assignment_id,
                slot_index=prepared.slot_index,
                reason=effective_reason,
                released_at_unix_ms=fact.compensated_at_unix_ms,
            )
            return (
                _fact(SPAWN_SLOT_RELEASED_EVENT, release),
                _fact(SPAWN_COMPENSATED_EVENT, fact),
            )

        self._commit(
            execution_id=execution_id,
            operation="spawn-compensated",
            command_id=_stable_ref(
                "b08-spawn-compensated",
                execution_id,
                assignment_id,
            ),
            occurred_at_unix_ms=max(at, compensation.compensated_at_unix_ms),
            build_facts=build_compensation,
        )
        durable = self._spawn_terminal(execution_id, assignment_id)
        if not isinstance(durable, UnpublishedChildCompensationFact):
            raise ChildSagaConflictError(
                "unpublished Child compensation did not become durable"
            )
        self._ensure_compensated_identity(
            fact=durable,
            reservation=reservation,
        )

    def _prepared(self, execution_id: str, assignment_id: str) -> ChildSlotReservation | None:
        return self._active_slot_claims(execution_id).get(assignment_id)

    def _active_slot_claims(
        self,
        execution_id: str,
    ) -> dict[str, ChildSlotReservation]:
        claims: dict[str, ChildSlotReservation] = {}
        for event in self._events(execution_id):
            if event.event_type == SPAWN_PREPARED_EVENT:
                claim = _decode(ChildSlotReservation, event.payload)
                claims[claim.assignment_id] = claim
            elif event.event_type == SPAWN_SLOT_RELEASED_EVENT:
                release = _decode(ChildSlotReleased, event.payload)
                claims.pop(release.assignment_id, None)
        return claims

    def _identity_fact(
        self, execution_id: str, assignment_id: str
    ) -> ChildIdentityReservationFact | None:
        return self._latest_by_assignment(
            execution_id,
            IDENTITY_RESERVED_EVENT,
            ChildIdentityReservationFact,
        ).get(assignment_id)

    def _budget_fact(
        self, execution_id: str, assignment_id: str
    ) -> ChildBudgetReservation | None:
        return self._latest_by_assignment(
            execution_id,
            BUDGET_RESERVED_EVENT,
            ChildBudgetReservation,
        ).get(assignment_id)

    def _runtime_lease(
        self, execution_id: str, assignment_id: str
    ) -> ChildRuntimeLease | None:
        return self._latest_by_assignment(
            execution_id,
            RUNTIME_LAUNCHED_EVENT,
            ChildRuntimeLease,
        ).get(assignment_id)

    def _dispatch(
        self, execution_id: str, assignment_id: str
    ) -> ChildDispatchReceipt | None:
        return self._latest_by_assignment(
            execution_id,
            DISPATCH_RECORDED_EVENT,
            ChildDispatchReceipt,
        ).get(assignment_id)

    def _ensure_dispatch(
        self,
        *,
        execution_id: str,
        assignment: ChildAssignment,
        budget: ChildBudgetReservation,
        lease: ChildRuntimeLease,
    ) -> ChildDispatchReceipt:
        existing = self._dispatch(execution_id, assignment.assignment_id)
        if existing is not None:
            bound_launches = tuple(
                item
                for item in self._records(
                    execution_id,
                    RUNTIME_LAUNCHED_EVENT,
                    ChildRuntimeLease,
                )
                if item.task_execution_id == execution_id
                and item.assignment_id == assignment.assignment_id
                and item.launch_receipt_ref == existing.dispatch_receipt_ref
            )
            if (
                len(bound_launches) != 1
                or existing.task_execution_id != execution_id
                or existing.assignment_id != assignment.assignment_id
                or existing.reservation_id != budget.reservation_id
                or not self.runtime_port.verify_dispatch(
                    bound_launches[0],
                    existing,
                )
                or not self.budget_port.verify_dispatch(
                    reservation=budget,
                    runtime_lease=bound_launches[0],
                    receipt=existing,
                )
            ):
                raise ChildSagaConflictError(
                    "Child dispatch fact conflicts with its runtime generation"
                )
            return existing
        dispatch = self.budget_port.record_dispatch(
            reservation=budget,
            runtime_lease=lease,
            idempotency_key=_stable_ref(
                "b08-dispatch",
                execution_id,
                assignment.assignment_id,
            ),
        )
        if (
            dispatch.task_execution_id != execution_id
            or dispatch.assignment_id != assignment.assignment_id
            or dispatch.reservation_id != budget.reservation_id
            or not self.runtime_port.verify_dispatch(lease, dispatch)
            or not self.budget_port.verify_dispatch(
                reservation=budget,
                runtime_lease=lease,
                receipt=dispatch,
            )
        ):
            raise ChildSagaConflictError("Child dispatch receipt is foreign")
        launches = self._records(
            execution_id,
            RUNTIME_LAUNCHED_EVENT,
            ChildRuntimeLease,
        )
        if not any(
            item.task_execution_id == execution_id
            and item.assignment_id == assignment.assignment_id
            and item.launch_receipt_ref == dispatch.dispatch_receipt_ref
            for item in launches
        ):
            raise ChildSagaConflictError(
                "Child dispatch receipt lacks its durable runtime launch"
            )
        self._commit(
            execution_id=execution_id,
            operation="dispatch-recorded",
            command_id=_stable_ref(
                "b08-dispatch-fact",
                execution_id,
                assignment.assignment_id,
            ),
            occurred_at_unix_ms=dispatch.dispatched_at_unix_ms,
            build_facts=lambda _view: (_fact(DISPATCH_RECORDED_EVENT, dispatch),),
        )
        return dispatch

    def _result_intent(
        self, execution_id: str, assignment_id: str
    ) -> ChildResultIntent | None:
        records = self._records(execution_id, RESULT_INTENT_EVENT, ChildResultIntent)
        matches = [item for item in records if item.report.assignment_id == assignment_id]
        if len(matches) > 1 and len({item.report_sha256 for item in matches}) != 1:
            raise ChildSagaConflictError("Child result intent is ambiguous")
        return matches[-1] if matches else None

    def _cleanup(
        self, execution_id: str, assignment_id: str
    ) -> ChildRuntimeCleanupReceipt | None:
        facts = self._records(execution_id, RUNTIME_CLEANED_EVENT, ChildRuntimeCleanupFact)
        matches = [item.cleanup for item in facts if item.cleanup.assignment_id == assignment_id]
        return matches[-1] if matches else None

    def _runtime_observation_by_receipt(
        self,
        execution_id: str,
        receipt_ref: str,
    ) -> ChildRuntimeObservation | None:
        matches = tuple(
            item
            for item in self._records(
                execution_id,
                RUNTIME_OBSERVED_EVENT,
                ChildRuntimeObservation,
            )
            if item.observation_receipt_ref == receipt_ref
        )
        if len(matches) > 1:
            raise ChildSagaConflictError("runtime observation receipt is ambiguous")
        return matches[0] if matches else None

    def _runtime_cancel_by_receipt(
        self,
        execution_id: str,
        receipt_ref: str,
    ) -> ChildRuntimeCancelReceipt | None:
        matches = tuple(
            item
            for item in self._records(
                execution_id,
                RUNTIME_CANCELLED_EVENT,
                ChildRuntimeCancelReceipt,
            )
            if item.cancel_receipt_ref == receipt_ref
        )
        if len(matches) > 1:
            raise ChildSagaConflictError("runtime cancellation receipt is ambiguous")
        return matches[0] if matches else None

    def _runtime_cancel_for_assignment(
        self,
        execution_id: str,
        assignment_id: str,
    ) -> ChildRuntimeCancelReceipt | None:
        matches = tuple(
            item
            for item in self._records(
                execution_id,
                RUNTIME_CANCELLED_EVENT,
                ChildRuntimeCancelReceipt,
            )
            if item.assignment_id == assignment_id
        )
        if len(matches) > 1:
            raise ChildSagaConflictError("Child runtime has multiple cancellations")
        return matches[0] if matches else None

    def _runtime_launch_abort_by_receipt(
        self,
        execution_id: str,
        receipt_ref: str,
    ) -> ChildRuntimeLaunchAbortReceipt | None:
        matches = tuple(
            item
            for item in self._records(
                execution_id,
                RUNTIME_LAUNCH_ABORTED_EVENT,
                ChildRuntimeLaunchAbortReceipt,
            )
            if item.launch_abort_receipt_ref == receipt_ref
        )
        if len(matches) > 1:
            raise ChildSagaConflictError("Child launch-abort receipt is ambiguous")
        return matches[0] if matches else None

    def _runtime_launch_abort_for_assignment(
        self,
        execution_id: str,
        assignment_id: str,
    ) -> ChildRuntimeLaunchAbortReceipt | None:
        matches = tuple(
            item
            for item in self._records(
                execution_id,
                RUNTIME_LAUNCH_ABORTED_EVENT,
                ChildRuntimeLaunchAbortReceipt,
            )
            if item.assignment_id == assignment_id
        )
        if len(matches) > 1:
            raise ChildSagaConflictError("Child has multiple launch-abort receipts")
        return matches[0] if matches else None

    def _validate_report_binding(
        self,
        *,
        assignment: ChildAssignment,
        report: ChildCompletionReport,
        controller_source: bool,
    ) -> None:
        if (
            report.runtime_generation != assignment.current_generation
            or report.runtime_session_id != assignment.current_session_id
        ):
            raise ChildRuntimeEvidenceError(
                "Child report belongs to a stale runtime generation or session"
            )
        if report.completion_source is ChildCompletionSource.CHILD_RUNTIME:
            if controller_source or not self.runtime_port.verify_completion(report):
                raise ChildRuntimeEvidenceError(
                    "Child runtime completion receipt was rejected"
                )
            return
        if not controller_source:
            raise ChildAuthorizationError(
                "controller completion sources are not accepted from Child runtime"
            )
        if report.completion_source is ChildCompletionSource.RUNTIME_OBSERVATION:
            observation = self._runtime_observation_by_receipt(
                report.task_execution_id,
                report.source_receipt_ref,
            )
            if (
                observation is None
                or observation.task_execution_id != report.task_execution_id
                or observation.assignment_id != report.assignment_id
                or observation.generation != report.runtime_generation
                or observation.state
                not in {
                    ChildRuntimeObservationState.MISSING,
                    ChildRuntimeObservationState.TERMINAL,
                }
                or not self.runtime_port.verify_observation(
                    observation,
                    task_execution_id=report.task_execution_id,
                    assignment_id=report.assignment_id,
                    expected_generation=max(1, report.runtime_generation),
                )
            ):
                raise ChildRuntimeEvidenceError(
                    "lost Child report lacks its exact runtime observation"
                )
            return
        if report.completion_source is ChildCompletionSource.LAUNCH_ABORTED:
            abort = self._runtime_launch_abort_by_receipt(
                report.task_execution_id,
                report.source_receipt_ref,
            )
            if (
                abort is None
                or abort.task_execution_id != report.task_execution_id
                or abort.assignment_id != report.assignment_id
                or report.runtime_generation != 0
                or report.runtime_session_id is not None
                or report.terminal_disposition
                is not (
                    ChildWorkDisposition.CANCELLED
                    if abort.reason.value == "parent_cancelled"
                    else ChildWorkDisposition.FAILED
                )
                or not self.runtime_port.verify_launch_abort(
                    abort,
                    task_execution_id=report.task_execution_id,
                    assignment_id=report.assignment_id,
                )
            ):
                raise ChildRuntimeEvidenceError(
                    "not-executed Child report lacks its exact launch-abort receipt"
                )
            return
        cancellation = self._runtime_cancel_by_receipt(
            report.task_execution_id,
            report.source_receipt_ref,
        )
        if (
            cancellation is None
            or cancellation.task_execution_id != report.task_execution_id
            or cancellation.assignment_id != report.assignment_id
            or cancellation.generation != report.runtime_generation
            or cancellation.session_id != report.runtime_session_id
            or not _cancel_report_matches_receipt(
                report=report,
                receipt=cancellation,
            )
            or not self.runtime_port.verify_cancel(
                cancellation,
                task_execution_id=report.task_execution_id,
                assignment_id=report.assignment_id,
                expected_generation=report.runtime_generation,
                session_id=report.runtime_session_id,
            )
        ):
            raise ChildRuntimeEvidenceError(
                "cancelled Child report lacks its exact cancellation receipt"
            )

    def _slot_occupancy(self, view: LifecycleView) -> dict[int, str]:
        prepared = self._active_slot_claims(view.execution_id)
        assignments = {item.assignment_id: item for item in view.child_assignments}
        occupied: dict[int, str] = {}
        for assignment_id, claim in prepared.items():
            assignment = assignments.get(assignment_id)
            if (
                assignment is not None
                and assignment.resource_state is ChildResourceState.RELEASED
            ):
                continue
            if claim.slot_index in occupied and occupied[claim.slot_index] != assignment_id:
                raise ChildSagaConflictError("durable Child slot has multiple owners")
            occupied[claim.slot_index] = assignment_id
        return occupied

    def _validate_request(self, request: ChildSpawnRequest, view: LifecycleView) -> ChildModelRoute:
        if request.proposed_by.identity != view.main_agent.identity:
            raise ChildAuthorizationError("only this task's MainAgent may propose a Child")
        model_ref = request.allocation.proposed_model_option_ref
        if model_ref not in set(self.allowed_model_refs(view)):
            raise ChildAuthorizationError("Child model is outside the configured allowlist")
        requested_caps = set(request.capability_subset)
        if not requested_caps.issubset(set(self.parent_capabilities(view))):
            raise ChildAuthorizationError("Child capability grant exceeds its parent")
        route = self.route_resolver(model_ref)
        if route.model_option_ref != model_ref:
            raise ChildAuthorizationError("Child route resolution changed the model option")
        return route

    def available_slot_count(self, execution_id: str) -> int:
        """Read current durable capacity without reserving or aborting an assignment."""

        with _CrossProcessFileLock(self._lock_path(execution_id)):
            view = self.lifecycle.read_lifecycle_view(execution_id)
            limit = self.slot_limit(view)
            if type(limit) is not int or limit < 0:
                raise ChildAuthorizationError(
                    "configured Child slot limit is invalid"
                )
            return max(0, limit - len(self._slot_occupancy(view)))

    def spawn(
        self,
        request: ChildSpawnRequest,
        *,
        authorization: ChildSpawnAuthorization | None = None,
    ) -> ChildAssignment:
        with _CrossProcessFileLock(self._lock_path(request.task_execution_id)):
            view = self.lifecycle.read_lifecycle_view(request.task_execution_id)
            limit = self.slot_limit(view)
            if type(limit) is not int or limit < 0:
                raise ChildAuthorizationError(
                    "configured Child slot limit is invalid"
                )
            if limit == 0:
                raise ChildDelegationDisabledError(
                    "Child delegation is disabled by managed settings"
                )
            trusted_now = _read_trusted_current_time(
                self.current_time_authority,
                request.task_execution_id,
            )
            if authorization is None or not self.authorization_port.verify_spawn_authorization(
                authorization=authorization,
                request=request,
                view=view,
                trusted_now_unix_ms=trusted_now,
            ):
                raise ChildAuthorizationError(
                    "Child spawn requires a trusted current Main lease capability"
                )
            return self._spawn_locked(request, authorization=authorization)

    def _try_spawn(
        self,
        request: ChildSpawnRequest,
        *,
        authorization_factory: Callable[[], ChildSpawnAuthorization],
        input_envelope: ChildInputEnvelope | None = None,
    ) -> ChildAssignment:
        """Attempt one production acquisition without an advisory capacity race."""

        if not callable(authorization_factory):
            raise ChildAuthorizationError(
                "Child acquisition requires a trusted authorization factory"
            )
        execution_id = request.task_execution_id
        with _CrossProcessFileLock(self._lock_path(execution_id)):
            view = self.lifecycle.read_lifecycle_view(execution_id)
            intent = self._spawn_intent(execution_id, request.assignment_id)
            terminal = self._spawn_terminal(execution_id, request.assignment_id)
            assignment = self._assignment(view, request.assignment_id)
            if terminal is not None:
                raise ChildSpawnTerminatedError(
                    "Child assignment id is bound to a terminal spawn saga"
                )
            if intent is not None:
                if assignment is not None:
                    raise ChildSagaConflictError(
                        "published Child assignment cannot replay its consumed allocation"
                    )
                return self._spawn_locked(request, allow_cancelling=True)
            if assignment is not None:
                raise ChildSagaConflictError(
                    "published Child assignment lacks its durable spawn intent"
                )

            limit = self.slot_limit(view)
            if type(limit) is not int or limit < 0:
                raise ChildAuthorizationError(
                    "configured Child slot limit is invalid"
                )
            if limit == 0:
                raise ChildDelegationDisabledError(
                    "Child delegation is disabled by managed settings"
                )
            if len(self._slot_occupancy(view)) >= limit:
                raise ChildCapacityError("all configured Child slots are occupied")

            authorization = authorization_factory()
            trusted_now = _read_trusted_current_time(
                self.current_time_authority,
                execution_id,
            )
            current = self.lifecycle.read_lifecycle_view(execution_id)
            if (
                type(authorization) is not ChildSpawnAuthorization
                or not self.authorization_port.verify_spawn_authorization(
                    authorization=authorization,
                    request=request,
                    view=current,
                    trusted_now_unix_ms=trusted_now,
                )
            ):
                raise ChildAuthorizationError(
                    "Child acquisition factory returned foreign authorization"
                )
            return self._spawn_locked(
                request, authorization=authorization, input_envelope=input_envelope,
            )

    def _spawn_locked(
        self,
        request: ChildSpawnRequest,
        *,
        authorization: ChildSpawnAuthorization | None = None,
        allow_cancelling: bool = False,
        input_envelope: ChildInputEnvelope | None = None,
    ) -> ChildAssignment:
        execution_id = request.task_execution_id
        view = self.lifecycle.read_lifecycle_view(execution_id)
        intent = self._spawn_intent(execution_id, request.assignment_id)
        if intent is not None and intent.request_sha256 != request.request_sha256:
            raise ChildSagaConflictError("assignment id was reused for another Child intent")
        existing_assignment = self._assignment(view, request.assignment_id)
        terminal = self._spawn_terminal(execution_id, request.assignment_id)
        if terminal is not None:
            identity_fact = self._identity_fact(execution_id, request.assignment_id)
            if (
                isinstance(terminal, UnpublishedChildCompensationFact)
                and identity_fact is not None
            ):
                self._ensure_compensated_identity(
                    fact=terminal,
                    reservation=identity_fact.reservation,
                )
            raise ChildSpawnTerminatedError(
                "Child assignment id is bound to a terminal spawn saga"
            )
        if intent is not None:
            if request.proposed_by.identity != view.main_agent.identity:
                raise ChildAuthorizationError(
                    "only this task's MainAgent may replay Child work"
                )
            prepared_replay = self._prepared(execution_id, request.assignment_id)
            route = (
                prepared_replay.route
                if prepared_replay is not None
                else self._validate_request(request, view)
            )
            if view.task_execution.lifecycle_state not in {
                TaskLifecycleState.ACTIVE,
                TaskLifecycleState.CANCELLING,
            }:
                if existing_assignment is not None:
                    return existing_assignment
                raise ChildAuthorizationError(
                    "unfinished Child recovery requires an active or cancelling task"
                )
        else:
            allowed_states = {TaskLifecycleState.ACTIVE}
            if allow_cancelling:
                allowed_states.add(TaskLifecycleState.CANCELLING)
            if view.task_execution.lifecycle_state not in allowed_states:
                raise ChildAuthorizationError(
                    "new Child work requires an active parent task"
                )
            route = self._validate_request(request, view)
        if intent is None:
            if authorization is None:
                raise ChildAuthorizationError(
                    "new Child spawn intent requires its exact Main authorization"
                )
            intent = ChildSpawnIntent(
                request=request,
                authorization=authorization,
                request_sha256=request.request_sha256,
                input_envelope=input_envelope,
            )
            self._commit(
                execution_id=execution_id,
                operation="spawn-intent",
                command_id=_stable_ref("b08-spawn-intent", execution_id, request.assignment_id),
                occurred_at_unix_ms=request.proposed_at_unix_ms,
                build_facts=lambda _view: (_fact(SPAWN_INTENT_EVENT, intent),),
            )

        view = self.lifecycle.read_lifecycle_view(execution_id)
        prepared = self._prepared(execution_id, request.assignment_id)
        if prepared is None:
            limit = self.slot_limit(view)
            if type(limit) is not int or limit < 0:
                self._abort_without_identity(
                    intent=intent,
                    prepared=None,
                    reason="invalid_slot_limit",
                    at=self._now(execution_id),
                )
                raise ChildAuthorizationError("configured Child slot limit is invalid")
            if limit == 0:
                self._abort_without_identity(
                    intent=intent,
                    prepared=None,
                    reason="delegation_disabled_before_slot_acquisition",
                    at=self._now(execution_id),
                )
                raise ChildDelegationDisabledError(
                    "Child delegation was disabled before slot acquisition"
                )
            occupied = self._slot_occupancy(view)
            free = 0
            while free in occupied:
                free += 1
            if free >= limit:
                self._abort_without_identity(
                    intent=intent,
                    prepared=None,
                    reason="capacity_exhausted",
                    at=self._now(execution_id),
                )
                raise ChildCapacityError("all configured Child slots are occupied")
            prepared = ChildSlotReservation(
                assignment_id=request.assignment_id,
                slot_index=free,
                slot_limit=limit,
                route=route,
                capability_subset_sha256=canonical_sha256(
                    list(sorted(request.capability_subset))
                ),
                spawn_request_sha256=request.request_sha256,
                reserved_at_unix_ms=max(
                    self._now(execution_id),
                    request.proposed_at_unix_ms,
                ),
            )
            self._commit(
                execution_id=execution_id,
                operation="spawn-prepared",
                command_id=_stable_ref(
                    "b08-spawn-prepared",
                    execution_id,
                    request.assignment_id,
                    str(
                        len(
                            self._records(
                                execution_id,
                                SPAWN_PREPARED_EVENT,
                                ChildSlotReservation,
                            )
                        )
                    ),
                ),
                occurred_at_unix_ms=prepared.reserved_at_unix_ms,
                build_facts=lambda _view: (_fact(SPAWN_PREPARED_EVENT, prepared),),
            )
        elif (
            prepared.spawn_request_sha256 != request.request_sha256
            or prepared.route != route
        ):
            raise ChildSagaConflictError("durable Child preparation conflicts")

        view = self.lifecycle.read_lifecycle_view(execution_id)
        assignment = self._assignment(view, request.assignment_id)
        identity_fact = self._restore_identity_fact_locked(intent)
        if identity_fact is None:
            try:
                reservation = self.identity_allocator.reserve_child(
                    namespace=view.main_agent.identity.agent_authority_namespace,
                    task_execution_id=execution_id,
                    parent_main_agent=view.main_agent.identity.as_ref(),
                    assignment_id=request.assignment_id,
                    slot_index=prepared.slot_index,
                    catalog=self.name_catalog.snapshots_for_allocator(pool=NamePool.CHILD),
                    wall_clock=self._now(execution_id),
                    reserved_at_unix_ms=max(
                        self._now(execution_id),
                        request.proposed_at_unix_ms,
                    ),
                )
            except NamePoolExhaustedError:
                self._abort_without_identity(
                    intent=intent,
                    prepared=prepared,
                    reason="name_pool_exhausted",
                    at=self._now(execution_id),
                )
                raise
            identity_fact = ChildIdentityReservationFact(
                assignment_id=request.assignment_id,
                reservation=reservation,
            )
            self._commit(
                execution_id=execution_id,
                operation="identity-reserved",
                command_id=_stable_ref("b08-identity", execution_id, request.assignment_id),
                occurred_at_unix_ms=reservation.reserved_at_unix_ms,
                build_facts=lambda _view: (_fact(IDENTITY_RESERVED_EVENT, identity_fact),),
            )
        reservation = identity_fact.reservation

        budget = self._restore_budget_fact_locked(
            intent,
            identity_fact=identity_fact,
        )
        if budget is None:
            parent = AgentExecutionOwner(
                task_execution_id=execution_id,
                identity=view.main_agent.identity,
            )
            child = AgentExecutionOwner(
                task_execution_id=execution_id,
                identity=reservation.identity,
                parent_main_agent=view.main_agent.identity.as_ref(),
                assignment_id=request.assignment_id,
            )
            reserve_key = _stable_ref(
                "b08-budget-reserve",
                execution_id,
                request.assignment_id,
            )
            try:
                budget = self.budget_port.reserve(
                    parent_main=parent,
                    child=child,
                    assignment_id=request.assignment_id,
                    requested=request.allocation.requested_tranche,
                    idempotency_key=reserve_key,
                    reserved_at_unix_ms=self._now(execution_id),
                )
            except Exception as first_error:
                try:
                    budget = self.budget_port.reserve(
                        parent_main=parent,
                        child=child,
                        assignment_id=request.assignment_id,
                        requested=request.allocation.requested_tranche,
                        idempotency_key=reserve_key,
                        reserved_at_unix_ms=self._now(execution_id),
                    )
                except Exception as retry_error:
                    try:
                        budget = self.budget_port.reservation_for_assignment(
                            parent_main=parent,
                            child=child,
                            assignment_id=request.assignment_id,
                        )
                    except Exception as recovery_error:
                        raise ChildUnpublishedBudgetCompensationError(
                            "Child tranche outcome is unknown; compensation is blocked"
                        ) from recovery_error
                    if budget is None:
                        try:
                            self._compensate_unpublished_locked(
                                intent=intent,
                                reason="budget_reservation_failed",
                                at=self._now(execution_id),
                            )
                        except Exception as compensation_error:
                            raise ChildUnpublishedBudgetCompensationError(
                                "Child tranche failure could not be durably compensated"
                            ) from compensation_error
                        raise retry_error from first_error
            if (
                budget.task_execution_id != execution_id
                or budget.assignment_id != request.assignment_id
            ):
                raise ChildSagaConflictError(
                    "Child budget reservation belongs to another task or assignment"
                )
            self._commit(
                execution_id=execution_id,
                operation="budget-reserved",
                command_id=_stable_ref("b08-budget-fact", execution_id, request.assignment_id),
                occurred_at_unix_ms=budget.reserved_at_unix_ms,
                build_facts=lambda _view: (_fact(BUDGET_RESERVED_EVENT, budget),),
            )

        view = self.lifecycle.read_lifecycle_view(execution_id)
        assignment = self._assignment(view, request.assignment_id)
        if assignment is None:
            created_at = max(request.proposed_at_unix_ms, view.task_execution.updated_at_unix_ms)
            assignment = ChildAssignment(
                schema_version="2.0",
                created_by_controller=True,
                assignment_id=request.assignment_id,
                task_execution_id=execution_id,
                parent_main_agent=view.main_agent.identity,
                child_identity=reservation.identity,
                child_name_lease=reservation.name_lease,
                delegated_objective=request.allocation.objective,
                completion_contract=request.allocation.completion_contract,
                input_artifacts=request.input_artifacts,
                capability_subset_sha256=prepared.capability_subset_sha256,
                budget_grant_id=budget.reservation_id,
                model_option_ref=prepared.route.model_option_ref,
                model_selection_reason=request.allocation.selection_reason,
                private_route_fingerprint=prepared.route.private_route_fingerprint,
                work_disposition=ChildWorkDisposition.STARTING,
                delivery_state=ChildDeliveryState.NONE,
                resource_state=ChildResourceState.RESERVED,
                current_generation=0,
                current_session_id=None,
                child_result_record_id=None,
                report_missing=False,
                parent_review=ParentReviewDisposition.PENDING,
                created_at_unix_ms=created_at,
                updated_at_unix_ms=created_at,
            )
            published = self._commit(
                execution_id=execution_id,
                operation="assignment-published",
                command_id=_stable_ref("b08-assignment", execution_id, request.assignment_id),
                occurred_at_unix_ms=created_at,
                build_facts=lambda _view: (
                    _fact(CHILD_ASSIGNMENT_SNAPSHOT_EVENT, assignment),
                ),
            )
            self.identity_allocator.mark_published(
                namespace=view.main_agent.identity.agent_authority_namespace,
                reservation_id=reservation.reservation_id,
                task_ledger_sequence=published.head_sequence,
                task_store=self.task_store,
                committed_at_unix_ms=created_at,
            )
        elif assignment.child_identity != reservation.identity:
            raise ChildSagaConflictError("assignment was published with another identity")
        else:
            self._ensure_identity_published(assignment, reservation)

        assignment = self._assignment(
            self.lifecycle.read_lifecycle_view(execution_id),
            request.assignment_id,
        )
        assert assignment is not None
        if assignment.work_disposition is ChildWorkDisposition.STARTING:
            lease = self._runtime_lease(execution_id, request.assignment_id)
            if lease is None:
                context = ChildRuntimeContext(
                    task_execution_id=execution_id,
                    assignment_id=request.assignment_id,
                    parent_main_agent=assignment.parent_main_agent.as_ref(),
                    child_identity=assignment.child_identity,
                    delegated_objective=assignment.delegated_objective,
                    completion_contract=assignment.completion_contract,
                    input_artifacts=assignment.input_artifacts,
                    capability_subset=tuple(sorted(request.capability_subset)),
                    model_option_ref=assignment.model_option_ref,
                    budget_reservation_id=budget.reservation_id,
                    input_envelope=intent.input_envelope,
                )
                launch_request = ChildRuntimeLaunchRequest(
                    context=context,
                    generation=1,
                    launch_idempotency_key=_stable_ref(
                        "b08-runtime-launch", execution_id, request.assignment_id, "1"
                    ),
                    requested_at_unix_ms=assignment.updated_at_unix_ms,
                )
                with timing_span("child.spawn.runtime-submit"):
                    try:
                        lease = self.runtime_port.ensure_launched(launch_request)
                    except ChildRuntimeLaunchNotExecutedError as exc:
                        return self._close_launch_aborted_locked(exc.receipt)
                    if not self.runtime_port.verify_launch(launch_request, lease):
                        raise ChildRuntimeEvidenceError(
                            "runtime rejected its Child launch receipt"
                        )
            if (
                lease.task_execution_id != execution_id
                or lease.assignment_id != request.assignment_id
                or lease.child_identity != assignment.child_identity
                or lease.generation != 1
            ):
                raise ChildRuntimeEvidenceError(
                    "runtime launch belongs to another Child task or generation"
                )
            launched_at = max(lease.launched_at_unix_ms, assignment.updated_at_unix_ms)
            running = assignment.model_copy(
                update={
                    "work_disposition": ChildWorkDisposition.RUNNING,
                    "resource_state": ChildResourceState.LEASED,
                    "current_generation": lease.generation,
                    "current_session_id": lease.session_id,
                    "updated_at_unix_ms": launched_at,
                }
            )
            self._commit(
                execution_id=execution_id,
                operation="runtime-launched",
                command_id=_stable_ref("b08-runtime-fact", execution_id, request.assignment_id, str(lease.generation)),
                occurred_at_unix_ms=launched_at,
                build_facts=lambda _view: (
                    _fact(RUNTIME_LAUNCHED_EVENT, lease),
                    _fact(CHILD_ASSIGNMENT_SNAPSHOT_EVENT, running),
                ),
            )
            assignment = running

        lease = self._runtime_lease(execution_id, request.assignment_id)
        if (
            lease is not None
            and self._dispatch(execution_id, request.assignment_id) is None
            and assignment.work_disposition
            in {ChildWorkDisposition.RUNNING, ChildWorkDisposition.REPORTING}
        ):
            self._ensure_dispatch(
                execution_id=execution_id,
                assignment=assignment,
                budget=budget,
                lease=lease,
            )
        current = self._assignment(self.lifecycle.read_lifecycle_view(execution_id), request.assignment_id)
        assert current is not None
        return current

    def _ensure_identity_published(
        self,
        assignment: ChildAssignment,
        reservation: IdentityReservation,
    ) -> None:
        current = self.identity_allocator.child_reservation_for_assignment(
            namespace=assignment.child_identity.agent_authority_namespace,
            task_execution_id=assignment.task_execution_id,
            parent_main_agent=assignment.parent_main_agent.as_ref(),
            assignment_id=assignment.assignment_id,
            slot_index=reservation.child_slot_index,
        )
        if current is None:
            raise ChildSagaConflictError("Child identity reservation disappeared")
        if (
            current.reservation_id != reservation.reservation_id
            or _reserved_identity_snapshot(current) != reservation
        ):
            raise ChildSagaConflictError(
                "Child assignment identity differs from allocator durable truth"
            )
        if current.published_to_task_ledger:
            return
        sequence = None
        for transaction in self.task_store.read_transactions(assignment.task_execution_id):
            if any(
                event.event_type == CHILD_ASSIGNMENT_SNAPSHOT_EVENT
                and event.payload.get("assignment_id") == assignment.assignment_id
                for event in transaction.events
            ):
                sequence = transaction.sequence
                break
        if sequence is None:
            raise ChildSagaConflictError("Child assignment publication is missing")
        self.identity_allocator.mark_published(
            namespace=assignment.child_identity.agent_authority_namespace,
            reservation_id=reservation.reservation_id,
            task_ledger_sequence=sequence,
            task_store=self.task_store,
            committed_at_unix_ms=max(
                self._now(assignment.task_execution_id),
                assignment.updated_at_unix_ms,
            ),
        )

    def _close_launch_aborted_locked(
        self,
        receipt: ChildRuntimeLaunchAbortReceipt,
    ) -> ChildAssignment:
        execution_id = receipt.task_execution_id
        assignment = self._assignment(
            self.lifecycle.read_lifecycle_view(execution_id),
            receipt.assignment_id,
        )
        if assignment is None:
            raise ChildNotFoundError(
                "published Child launch abort lacks its assignment"
            )
        if assignment.child_result_record_id is not None:
            return assignment
        if (
            assignment.work_disposition is not ChildWorkDisposition.STARTING
            or assignment.current_generation != 0
            or assignment.current_session_id is not None
            or not receipt.provider_effect_absent
            or not receipt.outcome_known
            or not self.runtime_port.verify_launch_abort(
                receipt,
                task_execution_id=execution_id,
                assignment_id=assignment.assignment_id,
            )
        ):
            raise ChildRuntimeEvidenceError(
                "launch-aborted closure does not prove a published unstarted Child"
            )
        existing = self._runtime_launch_abort_for_assignment(
            execution_id,
            assignment.assignment_id,
        )
        if existing is None:
            self._commit(
                execution_id=execution_id,
                operation="runtime-launch-aborted",
                command_id=_stable_ref(
                    "b08-runtime-launch-aborted",
                    execution_id,
                    assignment.assignment_id,
                ),
                occurred_at_unix_ms=receipt.aborted_at_unix_ms,
                build_facts=lambda _view: (
                    _fact(RUNTIME_LAUNCH_ABORTED_EVENT, receipt),
                ),
            )
        elif existing != receipt:
            raise ChildSagaConflictError("Child launch-abort receipt changed")
        terminal = (
            ChildWorkDisposition.CANCELLED
            if receipt.reason.value == "parent_cancelled"
            else ChildWorkDisposition.FAILED
        )
        report = ChildCompletionReport(
            task_execution_id=execution_id,
            assignment_id=assignment.assignment_id,
            child_identity=assignment.child_identity,
            runtime_generation=0,
            runtime_session_id=None,
            completion_source=ChildCompletionSource.LAUNCH_ABORTED,
            source_receipt_ref=receipt.launch_abort_receipt_ref,
            terminal_disposition=terminal,
            report_missing=False,
            conclusion_summary=(
                "Parent cancellation closed this Child before physical start."
                if terminal is ChildWorkDisposition.CANCELLED
                else "Child launch authorization became invalid before physical start."
            ),
            outcome_unknown=False,
            responsibility_receipt_refs=(),
            reported_at_unix_ms=receipt.aborted_at_unix_ms,
        )
        self._complete_locked(report, controller_source=True)
        current = self._assignment(
            self.lifecycle.read_lifecycle_view(execution_id),
            assignment.assignment_id,
        )
        assert current is not None
        return current

    def _starting_launch_request(
        self,
        *,
        assignment: ChildAssignment,
        intent: ChildSpawnIntent,
        budget: ChildBudgetReservation,
    ) -> ChildRuntimeLaunchRequest:
        if (
            assignment.work_disposition is not ChildWorkDisposition.STARTING
            or assignment.current_generation != 0
            or assignment.current_session_id is not None
            or intent.request.assignment_id != assignment.assignment_id
            or budget.assignment_id != assignment.assignment_id
        ):
            raise ChildSagaConflictError(
                "not-executed Child closure lacks its published starting facts"
            )
        return ChildRuntimeLaunchRequest(
            context=ChildRuntimeContext(
                task_execution_id=assignment.task_execution_id,
                assignment_id=assignment.assignment_id,
                parent_main_agent=assignment.parent_main_agent.as_ref(),
                child_identity=assignment.child_identity,
                delegated_objective=assignment.delegated_objective,
                completion_contract=assignment.completion_contract,
                input_artifacts=assignment.input_artifacts,
                capability_subset=tuple(sorted(intent.request.capability_subset)),
                model_option_ref=assignment.model_option_ref,
                budget_reservation_id=budget.reservation_id,
                input_envelope=intent.input_envelope,
            ),
            generation=1,
            launch_idempotency_key=_stable_ref(
                "b08-runtime-launch",
                assignment.task_execution_id,
                assignment.assignment_id,
                "1",
            ),
            requested_at_unix_ms=assignment.updated_at_unix_ms,
        )

    def _recover_spawn_intent_locked(
        self,
        intent: ChildSpawnIntent,
        *,
        cancel_unpublished: bool,
        recovered_at_unix_ms: int,
    ) -> ChildAssignment | None:
        execution_id = intent.request.task_execution_id
        assignment_id = intent.request.assignment_id
        identity_fact = self._restore_identity_fact_locked(intent)
        self._restore_budget_fact_locked(
            intent,
            identity_fact=identity_fact,
        )
        terminal = self._spawn_terminal(execution_id, assignment_id)
        if terminal is not None:
            if (
                isinstance(terminal, UnpublishedChildCompensationFact)
                and identity_fact is not None
            ):
                self._ensure_compensated_identity(
                    fact=terminal,
                    reservation=identity_fact.reservation,
                )
            return None
        assignment = self._assignment(
            self.lifecycle.read_lifecycle_view(execution_id),
            assignment_id,
        )
        if assignment is None and cancel_unpublished:
            self._compensate_unpublished_locked(
                intent=intent,
                reason="parent_cancelled",
                at=recovered_at_unix_ms,
            )
            return None
        if assignment is not None:
            if identity_fact is None:
                raise ChildSagaConflictError(
                    "published Child assignment lacks allocator identity truth"
                )
            self._ensure_identity_published(assignment, identity_fact.reservation)
            view = self.lifecycle.read_lifecycle_view(execution_id)
            if (
                view.cancel_requested_by == "workbench:v2:startup:restart_aborted"
                and assignment.work_disposition is ChildWorkDisposition.STARTING
                and assignment.current_generation == 0
            ):
                budget = self._budget_fact(execution_id, assignment_id)
                if budget is None:
                    raise ChildSagaConflictError(
                        "restart-aborted Child lacks its existing budget fact"
                    )
                # The canonical adapter proves NOT_EXECUTED, or recovers an
                # already-physical lease. It may never start cancelled work.
                abort = self.runtime_port.abort_unstarted(
                    self._starting_launch_request(
                        assignment=assignment, intent=intent, budget=budget,
                    )
                )
                if abort is not None:
                    return self._close_launch_aborted_locked(abort)
        try:
            return self._spawn_locked(intent.request, allow_cancelling=True)
        except (ChildCapacityError, ChildDelegationDisabledError):
            terminal = self._spawn_terminal(execution_id, assignment_id)
            if terminal is None:
                raise
            if (
                isinstance(terminal, UnpublishedChildCompensationFact)
                and identity_fact is not None
            ):
                self._ensure_compensated_identity(
                    fact=terminal,
                    reservation=identity_fact.reservation,
                )
            return None

    def recover_spawn_sagas(
        self,
        execution_id: str,
        *,
        recovered_at_unix_ms: int | None = None,
    ) -> tuple[ChildAssignment, ...]:
        """Startup dispatcher for every durable B08 spawn crash window."""

        at = recovered_at_unix_ms or self._now(execution_id)
        with _CrossProcessFileLock(self._lock_path(execution_id)):
            return self._recover_spawn_sagas_locked(
                execution_id,
                recovered_at_unix_ms=at,
            )

    def _recover_spawn_sagas_locked(
        self,
        execution_id: str,
        *,
        recovered_at_unix_ms: int,
        cancel_unpublished: bool | None = None,
    ) -> tuple[ChildAssignment, ...]:
        if cancel_unpublished is None:
            view = self.lifecycle.read_lifecycle_view(execution_id)
            cancel_unpublished = (
                view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
            )
        recovered: list[ChildAssignment] = []
        for intent in self._records(
            execution_id,
            SPAWN_INTENT_EVENT,
            ChildSpawnIntent,
        ):
            assignment = self._recover_spawn_intent_locked(
                intent,
                cancel_unpublished=cancel_unpublished,
                recovered_at_unix_ms=recovered_at_unix_ms,
            )
            if assignment is not None:
                recovered.append(assignment)
        return tuple(recovered)

    def complete(self, report: ChildCompletionReport) -> ChildCompletionReceipt:
        with _CrossProcessFileLock(self._lock_path(report.task_execution_id)):
            return self._complete_locked(report, controller_source=False)

    def _finish_post_final_cleanup_locked(self, final) -> bool:
        if not self.final_store.all_post_final_children_settled(final):
            return False
        cleanup_completed = self.final_store.continue_live_cleanup(
            final_record_id=final.final_record_id,
            task_store=self.task_store,
        )
        if cleanup_completed:
            self.final_store.complete_main_name_lease(
                final_record_id=final.final_record_id,
                identity_allocator=self.identity_allocator,
            )
        return cleanup_completed

    def finish_post_final_cleanup(self, execution_id: str) -> bool:
        """Finish an already-settled detached group without touching Main facts."""

        with _CrossProcessFileLock(self._lock_path(execution_id)):
            final = self.final_store.load_record(execution_id)
            if final is None:
                raise ChildAuthorizationError(
                    "post-final cleanup lacks an immutable FinalLedger"
                )
            return self._finish_post_final_cleanup_locked(final)

    def _complete_post_final_locked(
        self,
        report: ChildCompletionReport,
        *,
        controller_source: bool,
        cleanup_when_settled: bool = True,
    ) -> ChildCompletionReceipt:
        execution_id = report.task_execution_id
        final = self.final_store.load_record(execution_id)
        if final is None or report.assignment_id not in final.unclosed_child_assignment_ids:
            raise ChildAuthorizationError(
                "post-final Child completion is outside the immutable obligations"
            )
        existing, closure = self.final_store.post_final_child_status(
            execution_id,
            report.assignment_id,
        )
        if existing is not None:
            if existing.source_report_sha256 != canonical_sha256(report):
                raise ChildSagaConflictError(
                    "post-final Child completion replay changed its source report"
                )
            if closure is None:
                assignment = existing.terminal_assignment
                released = self.identity_allocator.release_name(
                    namespace=assignment.child_identity.agent_authority_namespace,
                    lease_id=assignment.child_name_lease.lease_id,
                    reason=NameLeaseReleaseReason.CHILD_RESULT_RESOURCE_RELEASED,
                    released_at_unix_ms=max(
                        existing.committed_at_unix_ms,
                        report.reported_at_unix_ms,
                    ),
                    final_store=self.final_store,
                    final_record_id=final.final_record_id,
                    child_result_ref=existing.child_result.child_result_record_id,
                )
                closure = self.final_store.close_post_final_child(
                    final_record_id=final.final_record_id,
                    assignment_id=assignment.assignment_id,
                    released_name_lease=released,
                    closed_at_unix_ms=max(
                        existing.committed_at_unix_ms,
                        released.released_at_unix_ms
                        or existing.committed_at_unix_ms,
                    ),
                )
            if cleanup_when_settled:
                self._finish_post_final_cleanup_locked(final)
            return ChildCompletionReceipt(
                assignment_id=report.assignment_id,
                child_result_record_id=existing.child_result.child_result_record_id,
                result_sha256=canonical_sha256(existing.child_result),
                resources_released=True,
                name_released=True,
                budget_closed=True,
                delivery_pending=False,
            )
        if not self.artifact_authority.verify_report(report):
            raise ChildRuntimeEvidenceError(
                "Child report artifacts or provenance are not canonical and durable"
            )
        view = self.lifecycle.read_lifecycle_view(execution_id)
        assignment = self._assignment(view, report.assignment_id)
        if assignment is None or assignment.child_identity != report.child_identity:
            raise ChildAuthorizationError("Child completion identity is not assigned")
        if (
            report.runtime_generation != assignment.current_generation
            or report.runtime_session_id != assignment.current_session_id
        ):
            raise ChildRuntimeEvidenceError(
                "post-final Child report belongs to another runtime generation"
            )
        if report.completion_source is ChildCompletionSource.CHILD_RUNTIME:
            if controller_source or not self.runtime_port.verify_completion(report):
                raise ChildRuntimeEvidenceError(
                    "post-final Child runtime completion receipt was rejected"
                )
        elif not controller_source:
            raise ChildAuthorizationError(
                "controller completion source cannot enter through Child runtime"
            )
        dispatch = self._dispatch(execution_id, report.assignment_id)
        budget = self._budget_fact(execution_id, report.assignment_id)
        if assignment.current_generation > 0 and dispatch is None:
            raise ChildSagaConflictError(
                "detached Child lacks its pre-final dispatch accounting"
            )
        if budget is None:
            raise ChildSagaConflictError("detached Child lacks its pre-final budget grant")
        cleanup = self.runtime_port.cleanup(
            task_execution_id=execution_id,
            assignment_id=report.assignment_id,
            expected_generation=assignment.current_generation,
            session_id=assignment.current_session_id,
        )
        if (
            not self.runtime_port.verify_cleanup(
                cleanup,
                task_execution_id=execution_id,
                assignment_id=assignment.assignment_id,
                expected_generation=assignment.current_generation,
                session_id=assignment.current_session_id,
            )
            or cleanup.task_execution_id != execution_id
            or cleanup.assignment_id != assignment.assignment_id
            or cleanup.generation != assignment.current_generation
            or cleanup.session_id != assignment.current_session_id
            or not cleanup.runtime_absent
        ):
            raise ChildRuntimeEvidenceError(
                "post-final Child cleanup did not prove the exact runtime absent"
            )
        if (
            report.measurement_method_ref == CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3
            or (
                report.completion_source is ChildCompletionSource.CHILD_RUNTIME
                and (
                    report.measurement_method_ref
                    != CHILD_FRAMEWORK_USAGE_METHOD_V4
                    or cleanup.measurement_method_ref
                    != report.measurement_method_ref
                )
            )
        ):
            raise ChildRuntimeEvidenceError(
                "post-final Child completion requires framework-owned usage"
            )
        at = max(
            report.reported_at_unix_ms,
            cleanup.cleaned_at_unix_ms,
            assignment.updated_at_unix_ms,
            final.finalized_at_unix_ms,
        )
        result_id = _stable_ref("child-result", execution_id, report.assignment_id)
        responsibility_refs = tuple(
            dict.fromkeys(
                (
                    *report.responsibility_receipt_refs,
                    *(
                        (cleanup.responsibility_receipt_ref,)
                        if cleanup.responsibility_receipt_ref is not None
                        else ()
                    ),
                )
            )
        )
        terminal = assignment.model_copy(
            update={
                "work_disposition": report.terminal_disposition,
                "delivery_state": ChildDeliveryState.NOTIFIED,
                "resource_state": ChildResourceState.RELEASED,
                "current_session_id": None,
                "child_result_record_id": result_id,
                "report_missing": report.report_missing,
                "parent_review": ParentReviewDisposition.PENDING,
                "updated_at_unix_ms": at,
            }
        )
        result = ChildResultRecord(
            schema_version="2.0",
            child_result_record_id=result_id,
            assignment_id=report.assignment_id,
            task_execution_id=execution_id,
            parent_main_agent=terminal.parent_main_agent.as_ref(),
            child_identity=terminal.child_identity,
            child_name_snapshot=terminal.child_name_lease.name_snapshot,
            terminal_disposition=report.terminal_disposition,
            report_missing=report.report_missing,
            conclusion_summary=report.conclusion_summary,
            parent_plan_recommendations=report.parent_plan_recommendations,
            evidence=report.evidence,
            artifacts=report.artifacts,
            budget_consumed=(
                BudgetVector(**cleanup.measured_usage.known_values())
                if cleanup.measured_usage is not None
                else report.budget_consumed
            ),
            measured_usage=cleanup.measured_usage,
            measurement_method_ref=cleanup.measurement_method_ref,
            budget_refunded=report.budget_refunded,
            unresolved_items=report.unresolved_items,
            effects=report.effects,
            outcome_unknown=report.outcome_unknown or not cleanup.outcome_known,
            responsibility_receipt_refs=responsibility_refs,
            resource_state=ChildResourceState.RELEASED,
            committed_sequence=1,
            committed_at_unix_ms=at,
            committed_by_controller=True,
        )
        settlement = self.final_store.commit_post_final_child_result(
            final_record_id=final.final_record_id,
            task_store=self.task_store,
            source_assignment=assignment,
            source_report_sha256=canonical_sha256(report),
            terminal_assignment=terminal,
            child_result=result,
            runtime_cleanup=cleanup,
            budget_reservation=budget,
            committed_at_unix_ms=at,
        )
        released = self.identity_allocator.release_name(
            namespace=assignment.child_identity.agent_authority_namespace,
            lease_id=assignment.child_name_lease.lease_id,
            reason=NameLeaseReleaseReason.CHILD_RESULT_RESOURCE_RELEASED,
            released_at_unix_ms=at,
            final_store=self.final_store,
            final_record_id=final.final_record_id,
            child_result_ref=settlement.child_result.child_result_record_id,
        )
        closure = self.final_store.close_post_final_child(
            final_record_id=final.final_record_id,
            assignment_id=assignment.assignment_id,
            released_name_lease=released,
            closed_at_unix_ms=max(at, released.released_at_unix_ms or at),
        )
        if cleanup_when_settled:
            self._finish_post_final_cleanup_locked(final)
        return ChildCompletionReceipt(
            assignment_id=assignment.assignment_id,
            child_result_record_id=settlement.child_result.child_result_record_id,
            result_sha256=canonical_sha256(settlement.child_result),
            resources_released=True,
            name_released=True,
            budget_closed=True,
            delivery_pending=False,
        )

    def _result(
        self,
        execution_id: str,
        assignment_id: str,
    ) -> ChildResultRecord | None:
        projection, _inbox = self.task_store.load_projections(execution_id)
        return next(
            (
                result
                for result in projection.child_results
                if result.assignment_id == assignment_id
            ),
            None,
        )

    def _completion_receipt_for_result(
        self,
        result: ChildResultRecord,
    ) -> ChildCompletionReceipt:
        view = self.lifecycle.read_lifecycle_view(result.task_execution_id)
        assignment = self._assignment(view, result.assignment_id)
        if assignment is None:
            raise ChildNotFoundError("Child result lost its assignment")
        budget_closed = self._latest_by_assignment(
            result.task_execution_id,
            BUDGET_CLOSED_EVENT,
            ChildBudgetClosedFact,
        ).get(result.assignment_id)
        outbox = read_completion_outbox(self.task_store, result.task_execution_id)
        return ChildCompletionReceipt(
            assignment_id=result.assignment_id,
            child_result_record_id=result.child_result_record_id,
            result_sha256=canonical_sha256(result),
            resources_released=(
                result.resource_state is ChildResourceState.RELEASED
            ),
            name_released=(
                assignment.child_name_lease.state is NameLeaseState.RELEASED
            ),
            budget_closed=budget_closed is not None,
            delivery_pending=any(
                envelope.assignment_id == result.assignment_id
                for envelope in outbox.pending
            ),
        )

    def _complete_locked(
        self,
        report: ChildCompletionReport,
        *,
        controller_source: bool = False,
        defer_postcommit: bool = False,
        deliver_completion: bool = True,
    ) -> ChildCompletionReceipt:
        execution_id = report.task_execution_id
        if self.final_store.load_record(execution_id) is not None:
            return self._complete_post_final_locked(
                report,
                controller_source=controller_source,
            )
        if not self.artifact_authority.verify_report(report):
            raise ChildRuntimeEvidenceError(
                "Child report artifacts or provenance are not canonical and durable"
            )
        view = self.lifecycle.read_lifecycle_view(execution_id)
        assignment = self._assignment(view, report.assignment_id)
        if assignment is None:
            raise ChildNotFoundError("Child assignment does not exist")
        if assignment.child_identity != report.child_identity:
            raise ChildAuthorizationError("Child completion identity is not assigned")
        existing_intent = self._result_intent(execution_id, report.assignment_id)
        preexisting_result = self._result(execution_id, report.assignment_id)
        if (
            existing_intent is not None
            and existing_intent.report_sha256 != report.report_sha256
        ):
            raise ChildSagaConflictError("Child assignment has another terminal report")
        if preexisting_result is None and existing_intent is None:
            if (
                report.measurement_method_ref == CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3
                or (
                    report.completion_source is ChildCompletionSource.CHILD_RUNTIME
                    and report.measurement_method_ref
                    != CHILD_FRAMEWORK_USAGE_METHOD_V4
                )
            ):
                raise ChildRuntimeEvidenceError(
                    "new Child terminal reports require framework-owned usage"
                )
            self._validate_report_binding(
                assignment=assignment,
                report=report,
                controller_source=controller_source,
            )

        if preexisting_result is None and assignment.current_generation > 0:
            lease = self._runtime_lease(execution_id, report.assignment_id)
            budget = self._budget_fact(execution_id, report.assignment_id)
            if (
                lease is None
                or budget is None
                or lease.task_execution_id != execution_id
                or budget.task_execution_id != execution_id
                or lease.generation != assignment.current_generation
                or lease.session_id != assignment.current_session_id
            ):
                raise ChildSagaConflictError(
                    "Child completion lacks its current runtime launch facts"
                )
            if self._dispatch(execution_id, report.assignment_id) is None:
                self._ensure_dispatch(
                    execution_id=execution_id,
                    assignment=assignment,
                    budget=budget,
                    lease=lease,
                )

        result = preexisting_result
        if result is None and existing_intent is None:
            intent = ChildResultIntent(report=report, report_sha256=report.report_sha256)
            if assignment.work_disposition is ChildWorkDisposition.RUNNING:
                reporting = assignment.model_copy(
                    update={
                        "work_disposition": ChildWorkDisposition.REPORTING,
                        "updated_at_unix_ms": max(
                            report.reported_at_unix_ms,
                            assignment.updated_at_unix_ms,
                        ),
                    }
                )
                operation = "result-intent"
                facts = (
                    _fact(
                        RESULT_INTENT_EVENT,
                        intent,
                        artifacts=_report_artifact_refs(report),
                    ),
                    _fact(CHILD_ASSIGNMENT_SNAPSHOT_EVENT, reporting),
                )
            elif assignment.work_disposition is ChildWorkDisposition.STARTING:
                operation = "result-intent-starting"
                facts = (
                    _fact(
                        RESULT_INTENT_EVENT,
                        intent,
                        artifacts=_report_artifact_refs(report),
                    ),
                )
            elif assignment.work_disposition in {
                ChildWorkDisposition.COMPLETED,
                ChildWorkDisposition.FAILED,
                ChildWorkDisposition.CANCELLED,
                ChildWorkDisposition.LOST,
            }:
                raise ChildSagaConflictError("terminal assignment lacks its durable result")
            else:
                operation = "result-intent-starting"
                facts = (
                    _fact(
                        RESULT_INTENT_EVENT,
                        intent,
                        artifacts=_report_artifact_refs(report),
                    ),
                )
            self._commit(
                execution_id=execution_id,
                operation=operation,
                command_id=_stable_ref("b08-result-intent", execution_id, report.assignment_id),
                occurred_at_unix_ms=report.reported_at_unix_ms,
                build_facts=lambda _view: facts,
            )

        result = self._result(execution_id, report.assignment_id)
        cleanup = self._cleanup(execution_id, report.assignment_id)
        if result is None and cleanup is None:
            current = self._assignment(
                self.lifecycle.read_lifecycle_view(execution_id),
                report.assignment_id,
            )
            assert current is not None
            cleanup = self.runtime_port.cleanup(
                task_execution_id=execution_id,
                assignment_id=report.assignment_id,
                expected_generation=current.current_generation,
                session_id=current.current_session_id,
            )
            cleanup_verified = self.runtime_port.verify_cleanup(
                cleanup,
                task_execution_id=execution_id,
                assignment_id=current.assignment_id,
                expected_generation=current.current_generation,
                session_id=current.current_session_id,
            )
            if (
                not cleanup_verified
                or cleanup.task_execution_id != execution_id
                or cleanup.assignment_id != current.assignment_id
                or cleanup.generation != current.current_generation
                or cleanup.session_id != current.current_session_id
                or not cleanup.runtime_absent
            ):
                if (
                    cleanup.outcome_known
                    or cleanup.responsibility_receipt_ref is None
                ):
                    raise ChildRuntimeEvidenceError(
                        "rejected cleanup lacks an unknown-liability responsibility receipt"
                    )
                rejected = ChildRuntimeCleanupRejectedFact(
                    assignment_id=current.assignment_id,
                    expected_generation=current.current_generation,
                    expected_session_id=current.current_session_id,
                    cleanup=cleanup,
                    outcome_unknown=True,
                    responsibility_receipt_ref=(
                        cleanup.responsibility_receipt_ref
                    ),
                )
                self._commit(
                    execution_id=execution_id,
                    operation="runtime-cleanup-rejected",
                    command_id=_stable_ref(
                        "b08-cleanup-rejected",
                        execution_id,
                        report.assignment_id,
                        cleanup.cleanup_receipt_ref,
                    ),
                    occurred_at_unix_ms=cleanup.cleaned_at_unix_ms,
                    build_facts=lambda _view: (
                        _fact(RUNTIME_CLEANUP_REJECTED_EVENT, rejected),
                    ),
                )
                raise ChildRuntimeEvidenceError(
                    "runtime cleanup did not prove the exact runtime absent"
                )

        if result is None:
            assert cleanup is not None
            legacy_method = (
                None
                if existing_intent is None
                else existing_intent.report.measurement_method_ref
            )
            if existing_intent is None and (
                cleanup.measurement_method_ref != CHILD_FRAMEWORK_USAGE_METHOD_V4
            ):
                raise ChildRuntimeEvidenceError(
                    "new Child cleanup requires framework-owned usage"
                )
            if legacy_method in {
                CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3,
                CHILD_FRAMEWORK_USAGE_METHOD_V4,
            } and cleanup.measurement_method_ref != legacy_method:
                raise ChildRuntimeEvidenceError(
                    "recovered Child cleanup changed its measurement method"
                )

            def build_result(current_view: LifecycleView) -> tuple[DomainMutationFact, ...]:
                current = self._assignment(current_view, report.assignment_id)
                if current is None:
                    raise ChildNotFoundError("Child assignment disappeared")
                if (
                    cleanup.task_execution_id != execution_id
                    or cleanup.assignment_id != current.assignment_id
                    or cleanup.generation != current.current_generation
                    or cleanup.session_id != current.current_session_id
                    or not cleanup.runtime_absent
                    or report.runtime_generation != current.current_generation
                    or report.runtime_session_id != current.current_session_id
                ):
                    raise ChildRuntimeEvidenceError(
                        "durable cleanup no longer binds the current Child runtime"
                    )
                committed_at = max(
                    report.reported_at_unix_ms,
                    cleanup.cleaned_at_unix_ms,
                    current.updated_at_unix_ms,
                )
                result_id = _stable_ref(
                    "child-result",
                    execution_id,
                    report.assignment_id,
                )
                responsibility_refs = tuple(
                    dict.fromkeys(
                        (
                            *report.responsibility_receipt_refs,
                            *(
                                (cleanup.responsibility_receipt_ref,)
                                if cleanup.responsibility_receipt_ref is not None
                                else ()
                            ),
                        )
                    )
                )
                outcome_unknown = report.outcome_unknown or not cleanup.outcome_known
                terminal = current.model_copy(
                    update={
                        "work_disposition": report.terminal_disposition,
                        "delivery_state": ChildDeliveryState.COMMITTED,
                        "resource_state": ChildResourceState.RELEASED,
                        "current_session_id": None,
                        "child_result_record_id": result_id,
                        "report_missing": report.report_missing,
                        "parent_review": ParentReviewDisposition.PENDING,
                        "updated_at_unix_ms": committed_at,
                    }
                )
                durable_result = ChildResultRecord(
                    schema_version="2.0",
                    child_result_record_id=result_id,
                    assignment_id=report.assignment_id,
                    task_execution_id=execution_id,
                    parent_main_agent=terminal.parent_main_agent.as_ref(),
                    child_identity=terminal.child_identity,
                    child_name_snapshot=terminal.child_name_lease.name_snapshot,
                    terminal_disposition=report.terminal_disposition,
                    report_missing=report.report_missing,
                    conclusion_summary=report.conclusion_summary,
                    parent_plan_recommendations=report.parent_plan_recommendations,
                    evidence=report.evidence,
                    artifacts=report.artifacts,
                    budget_consumed=(
                        BudgetVector(**cleanup.measured_usage.known_values())
                        if cleanup.measured_usage is not None else report.budget_consumed
                    ),
                    measured_usage=cleanup.measured_usage,
                    measurement_method_ref=cleanup.measurement_method_ref,
                    budget_refunded=report.budget_refunded,
                    unresolved_items=report.unresolved_items,
                    effects=report.effects,
                    outcome_unknown=outcome_unknown,
                    responsibility_receipt_refs=responsibility_refs,
                    resource_state=ChildResourceState.RELEASED,
                    committed_sequence=current_view.head_sequence + 1,
                    committed_at_unix_ms=committed_at,
                    committed_by_controller=True,
                )
                result_sha = canonical_sha256(durable_result)
                envelope = CompletionEnvelope(
                    envelope_id=_stable_ref(
                        "child-completion",
                        execution_id,
                        report.assignment_id,
                    ),
                    task_execution_id=execution_id,
                    assignment_id=report.assignment_id,
                    parent_main_agent=terminal.parent_main_agent.as_ref(),
                    child_identity=terminal.child_identity.as_ref(),
                    child_result_record_id=result_id,
                    child_result_sha256=result_sha,
                    enqueued_at_unix_ms=committed_at,
                )
                inbox_payload = {
                    "inbox_id": report.assignment_id,
                    "inbox_kind": "child_result",
                    "payload": {
                        "assignment_id": report.assignment_id,
                        "child_result_record_id": result_id,
                        "child_result_sha256": result_sha,
                    },
                }
                return (
                    _fact(
                        RUNTIME_CLEANED_EVENT,
                        ChildRuntimeCleanupFact(cleanup=cleanup),
                    ),
                    _fact(CHILD_ASSIGNMENT_SNAPSHOT_EVENT, terminal),
                    _fact(
                        CHILD_RESULT_SNAPSHOT_EVENT,
                        durable_result,
                        artifacts=_report_artifact_refs(report),
                    ),
                    _fact(COMPLETION_ENQUEUED_EVENT, envelope),
                    _fact(INBOX_UPSERT_EVENT, inbox_payload),
                )

            self._commit(
                execution_id=execution_id,
                operation="result-committed",
                command_id=_stable_ref("b08-result-commit", execution_id, report.assignment_id),
                occurred_at_unix_ms=max(
                    report.reported_at_unix_ms,
                    cleanup.cleaned_at_unix_ms,
                ),
                build_facts=build_result,
            )
            result = self._result(execution_id, report.assignment_id)
            if result is None:
                raise ChildSagaConflictError("durable Child result did not project")

        if not defer_postcommit:
            self._ensure_name_released(result)
            self._ensure_budget_closed(report, result)
            if deliver_completion:
                self._deliver_pending_locked(execution_id)
        return self._completion_receipt_for_result(result)

    def _durable_name_release(
        self,
        *,
        assignment: ChildAssignment,
        result: ChildResultRecord,
    ):
        released = self.identity_allocator.load_projection(
            assignment.child_identity.agent_authority_namespace
        ).lease_by_id(assignment.child_name_lease.lease_id)
        if released is None:
            raise ChildSagaConflictError("Child name release disappeared")
        release_fact = self.identity_allocator._release_fact_for(
            assignment.child_identity.agent_authority_namespace,
            assignment.child_name_lease.lease_id,
        )
        result_evidence = self.task_store.child_result_evidence(
            result.task_execution_id,
            child_result_record_id=result.child_result_record_id,
        )
        if (
            released.state is not NameLeaseState.RELEASED
            or released.release_reason
            is not NameLeaseReleaseReason.CHILD_RESULT_RESOURCE_RELEASED
            or released.task_execution_id != result.task_execution_id
            or released.assignment_id != result.assignment_id
            or released.agent != result.child_identity.as_ref()
            or release_fact.released_lease != released
            or release_fact.child_result_ref != result.child_result_record_id
            or release_fact.child_result_payload_sha256
            != result_evidence.event_payload_sha256
            or release_fact.child_result_transaction_sha256
            != result_evidence.transaction_sha256
            or release_fact.child_result_ledger_sequence
            != result_evidence.ledger_sequence
        ):
            raise ChildSagaConflictError(
                "Child name release differs from allocator durable evidence"
            )
        return released

    def _ensure_name_released(self, result: ChildResultRecord) -> bool:
        view = self.lifecycle.read_lifecycle_view(result.task_execution_id)
        assignment = self._assignment(view, result.assignment_id)
        if assignment is None:
            raise ChildNotFoundError("Child assignment disappeared before name release")
        if assignment.child_name_lease.state is NameLeaseState.RELEASED:
            # A prior release was already committed into the Child snapshot.
            # Do not reopen allocator/result evidence on every parent pass:
            # the first release below validates that boundary before recording
            # this state.
            return True
        try:
            released = self.identity_allocator.release_name(
                namespace=assignment.child_identity.agent_authority_namespace,
                lease_id=assignment.child_name_lease.lease_id,
                reason=NameLeaseReleaseReason.CHILD_RESULT_RESOURCE_RELEASED,
                released_at_unix_ms=max(
                    self._now(result.task_execution_id),
                    result.committed_at_unix_ms,
                ),
                task_store=self.task_store,
                child_result_ref=result.child_result_record_id,
            )
        except Exception as exc:
            self.identity_allocator.record_release_failure(
                namespace=assignment.child_identity.agent_authority_namespace,
                lease_id=assignment.child_name_lease.lease_id,
                error_code=getattr(exc, "code", "child_name_release_failed"),
                recorded_at_unix_ms=max(
                    self._now(result.task_execution_id),
                    result.committed_at_unix_ms,
                ),
            )
            return False
        durable_release = self._durable_name_release(
            assignment=assignment,
            result=result,
        )
        if durable_release != released:
            raise ChildSagaConflictError(
                "Child name release differs from allocator durable evidence"
            )
        released_at = max(
            released.released_at_unix_ms or result.committed_at_unix_ms,
            assignment.updated_at_unix_ms,
        )
        updated = assignment.model_copy(
            update={
                "child_name_lease": released,
                "updated_at_unix_ms": released_at,
            }
        )
        self._commit(
            execution_id=result.task_execution_id,
            operation="name-released",
            command_id=_stable_ref("b08-name-release", result.task_execution_id, result.assignment_id),
            occurred_at_unix_ms=released_at,
            build_facts=lambda _view: (
                _fact(CHILD_ASSIGNMENT_SNAPSHOT_EVENT, updated),
            ),
        )
        return True

    def _ensure_budget_closed(
        self,
        report: ChildCompletionReport,
        result: ChildResultRecord,
    ) -> bool:
        if self._result_budget_is_closed(result):
            return True
        existing = self._latest_by_assignment(
            result.task_execution_id,
            BUDGET_CLOSED_EVENT,
            ChildBudgetClosedFact,
        ).get(result.assignment_id)
        if existing is not None:
            # The durable BUDGET_CLOSED fact is written only after the first
            # closure verification.  It is the settled boundary on replay;
            # repeated Main turns must not repeat B06/history validation.
            self._mark_result_budget_closed(result)
            return True
        budget = self._budget_fact(result.task_execution_id, result.assignment_id)
        cleanup = self._cleanup(result.task_execution_id, result.assignment_id)
        if budget is None or cleanup is None:
            raise ChildSagaConflictError("Child result lacks budget or cleanup evidence")
        closure = self.budget_port.close(
            reservation=budget,
            report=report,
            child_result_record_id=result.child_result_record_id,
            child_result_sha256=canonical_sha256(result),
            cleanup=cleanup,
            idempotency_key=_stable_ref(
                "b08-budget-close",
                result.task_execution_id,
                result.assignment_id,
            ),
        )
        if (
            closure.task_execution_id != result.task_execution_id
            or closure.assignment_id != result.assignment_id
            or closure.reservation_id != budget.reservation_id
            or closure.cleanup_receipt_refs != (cleanup.cleanup_receipt_ref,)
            or not self.budget_port.is_closed(
                task_execution_id=result.task_execution_id,
                assignment_id=result.assignment_id,
            )
            or not self.budget_port.verify_closure(
                closure=closure,
                reservation=budget,
                report=report,
                result=result,
                cleanup=cleanup,
            )
        ):
            raise ChildSagaConflictError(
                "Child budget closure differs from its durable task evidence"
            )
        self._commit(
            execution_id=result.task_execution_id,
            operation="budget-closed",
            command_id=_stable_ref(
                "b08-budget-closed-fact",
                result.task_execution_id,
                result.assignment_id,
            ),
            occurred_at_unix_ms=closure.closed_at_unix_ms,
            build_facts=lambda _view: (
                _fact(BUDGET_CLOSED_EVENT, ChildBudgetClosedFact(closure=closure)),
            ),
        )
        self._mark_result_budget_closed(result)
        return True

    def _finish_pending_result_postcommit_locked(self, execution_id: str, view: LifecycleView) -> LifecycleView:
        """Finish only durable result-release gaps, not every historical saga."""

        results = {
            item.assignment_id: item
            for item in view.child_results
        }
        candidates: list[tuple[ChildAssignment, ChildResultRecord]] = []
        budget_unknown: list[tuple[ChildAssignment, ChildResultRecord]] = []
        for assignment in view.child_assignments:
            if assignment.child_result_record_id is None:
                continue
            result = results.get(assignment.assignment_id)
            if (
                result is None
                or result.child_result_record_id
                != assignment.child_result_record_id
            ):
                raise ChildSagaConflictError(
                    "Child assignment result differs from its durable projection"
                )
            candidates.append((assignment, result))
            if not self._result_budget_is_closed(result):
                budget_unknown.append((assignment, result))

        # A fresh controller learns the existing terminal boundary once.  The
        # local index then prevents ordinary Main turns from reopening B06
        # closure evidence for already-settled Child results.
        if budget_unknown:
            closed = self._latest_by_assignment(
                execution_id,
                BUDGET_CLOSED_EVENT,
                ChildBudgetClosedFact,
            )
            for _assignment, result in budget_unknown:
                if closed.get(result.assignment_id) is not None:
                    self._mark_result_budget_closed(result)

        pending = tuple(
            (assignment, result)
            for assignment, result in candidates
            if (
                assignment.child_name_lease.state is not NameLeaseState.RELEASED
                or not self._result_budget_is_closed(result)
            )
        )
        if pending and any(
            not self._result_budget_is_closed(result)
            for _assignment, result in pending
        ):
            intents: dict[str, ChildResultIntent] = {}
            for intent in self._records(
                execution_id,
                RESULT_INTENT_EVENT,
                ChildResultIntent,
            ):
                assignment_id = intent.report.assignment_id
                prior = intents.get(assignment_id)
                if (
                    prior is not None
                    and prior.report_sha256 != intent.report_sha256
                ):
                    raise ChildSagaConflictError("Child result intent is ambiguous")
                intents[assignment_id] = intent
        else:
            intents = {}
        if pending:
            for assignment, result in sorted(
                pending,
                key=lambda item: item[0].assignment_id,
            ):
                # Do not let a retryable allocator release failure strand the
                # independent B06 closure.  The next live maintenance pass
                # will retry the missing name snapshot only.
                if assignment.child_name_lease.state is not NameLeaseState.RELEASED:
                    self._ensure_name_released(result)
                if not self._result_budget_is_closed(result):
                    intent = intents.get(result.assignment_id)
                    if intent is None:
                        raise ChildSagaConflictError(
                            "durable Child result lacks its original result intent"
                        )
                    self._ensure_budget_closed(intent.report, result)

        return self.lifecycle.read_lifecycle_view(execution_id) if pending else view

    def maintain_live_children(self, execution_id: str) -> bool:
        """Observe active Child runtimes without replaying historical sagas.

        Startup and explicit cancellation retain their durable saga recovery.
        An ordinary Main turn only completes a result's unfinished postcommit
        responsibilities and observes currently leased Child generations.
        """

        with _CrossProcessFileLock(self._lock_path(execution_id)):
            view = self.lifecycle.read_lifecycle_view(execution_id)
            view = self._finish_pending_result_postcommit_locked(
                execution_id, view,
            )
            delivery_needed = any(
                item.child_result_record_id is not None
                and item.delivery_state is ChildDeliveryState.COMMITTED
                for item in view.child_assignments
            )
            live_assignment_ids = tuple(
                item.assignment_id
                for item in view.child_assignments
                if item.child_result_record_id is None
                and item.resource_state is ChildResourceState.LEASED
                and item.current_generation > 0
            )

        for assignment_id in live_assignment_ids:
            assignment = self.reconcile_runtime(
                execution_id=execution_id,
                assignment_id=assignment_id,
                deliver_completion=False,
            )
            if (
                assignment.child_result_record_id is not None
                and assignment.delivery_state is ChildDeliveryState.COMMITTED
            ):
                delivery_needed = True

        return delivery_needed

    def recover_execution_sagas(
        self,
        execution_id: str,
        *,
        recovered_at_unix_ms: int | None = None,
    ) -> tuple[ChildCompletionReceipt, ...]:
        from .admission import _b04_b08_controller_recovery_is_current

        final = self.final_store.load_record(execution_id)
        if final is not None and final.unclosed_child_assignment_ids:
            receipts = []
            for assignment_id in final.unclosed_child_assignment_ids:
                receipt = self.reconcile_post_final_child(
                    execution_id=execution_id,
                    assignment_id=assignment_id,
                    abandon_after_restart=True,
                    observed_at_unix_ms=recovered_at_unix_ms,
                )
                if receipt is not None:
                    receipts.append(receipt)
            return tuple(receipts)

        if _b04_b08_controller_recovery_is_current(self, execution_id):
            head = self.task_store.load_head(execution_id)
            if head.transaction_sha256 is None:
                raise ChildSagaConflictError(
                    "B08 startup recovery lacks its canonical source head"
                )
            with self.task_store._b08_startup_recovery_mutation_scope(
                controller=self,
                execution_id=execution_id,
                source_head_sha256=head.transaction_sha256,
            ):
                return self._recover_execution_sagas(
                    execution_id,
                    recovered_at_unix_ms=recovered_at_unix_ms,
                )
        return self._recover_execution_sagas(
            execution_id,
            recovered_at_unix_ms=recovered_at_unix_ms,
        )

    def reconcile_post_final_child(
        self,
        *,
        execution_id: str,
        assignment_id: str,
        abandon_after_restart: bool = False,
        observed_at_unix_ms: int | None = None,
    ) -> ChildCompletionReceipt | None:
        """Observe one detached Child without ever re-entering the Main model loop."""

        with _CrossProcessFileLock(self._lock_path(execution_id)):
            final = self.final_store.load_record(execution_id)
            if final is None or assignment_id not in final.unclosed_child_assignment_ids:
                raise ChildAuthorizationError(
                    "post-final observation is outside the FinalLedger obligations"
                )
            result, closure = self.final_store.post_final_child_status(
                execution_id,
                assignment_id,
            )
            if closure is not None:
                assert result is not None
                if not abandon_after_restart:
                    self._finish_post_final_cleanup_locked(final)
                return ChildCompletionReceipt(
                    assignment_id=assignment_id,
                    child_result_record_id=result.child_result.child_result_record_id,
                    result_sha256=canonical_sha256(result.child_result),
                    resources_released=True,
                    name_released=True,
                    budget_closed=True,
                    delivery_pending=False,
                )
            view = self.lifecycle.read_lifecycle_view(execution_id)
            assignment = self._assignment(view, assignment_id)
            if assignment is None:
                raise ChildNotFoundError("detached Child assignment disappeared")
            budget = self._budget_fact(execution_id, assignment_id)
            if budget is None:
                raise ChildSagaConflictError(
                    "detached Child lacks its pre-final budget grant"
                )
            now = observed_at_unix_ms or self._now(execution_id)
            runtime_limits = tuple(
                limit
                for limit in (
                    budget.granted.wall_time_ms,
                    budget.granted.child_lease_ms,
                )
                if limit > 0
            )
            if not runtime_limits:
                raise ChildSagaConflictError(
                    "detached Child budget lacks a finite runtime bound"
                )
            detached_deadline = budget.reserved_at_unix_ms + min(runtime_limits)
            budget_exhausted = False
            if not abandon_after_restart:
                terminal_report = self.runtime_port.terminal_report(
                    task_execution_id=execution_id,
                    assignment_id=assignment_id,
                    expected_generation=assignment.current_generation,
                )
                if terminal_report is not None:
                    if not self.runtime_port.verify_completion(terminal_report):
                        raise ChildRuntimeEvidenceError(
                            "detached Child terminal report is unverifiable"
                        )
                    return self._complete_post_final_locked(
                        terminal_report,
                        controller_source=False,
                        cleanup_when_settled=not abandon_after_restart,
                    )
                observation = self.runtime_port.observe(
                    task_execution_id=execution_id,
                    assignment_id=assignment_id,
                    expected_generation=max(1, assignment.current_generation),
                )
                if not self.runtime_port.verify_observation(
                    observation,
                    task_execution_id=execution_id,
                    assignment_id=assignment_id,
                    expected_generation=max(1, assignment.current_generation),
                ):
                    raise ChildRuntimeEvidenceError(
                        "detached Child observation is unverifiable"
                    )
                if observation.state is ChildRuntimeObservationState.ACTIVE:
                    if now < detached_deadline:
                        return None
                    budget_exhausted = True
                    cancellation = self.runtime_port.cancel(
                        task_execution_id=execution_id,
                        assignment_id=assignment_id,
                        expected_generation=assignment.current_generation,
                        session_id=assignment.current_session_id,
                    )
                    if not self.runtime_port.verify_cancel(
                        cancellation,
                        task_execution_id=execution_id,
                        assignment_id=assignment_id,
                        expected_generation=assignment.current_generation,
                        session_id=assignment.current_session_id,
                    ):
                        raise ChildRuntimeEvidenceError(
                            "detached Child budget expiry could not verify cancellation"
                        )
                    source_receipt_ref = cancellation.cancel_receipt_ref
                    now = max(now, cancellation.cancelled_at_unix_ms)
                else:
                    source_receipt_ref = observation.observation_receipt_ref
            else:
                cancellation = self.runtime_port.cancel(
                    task_execution_id=execution_id,
                    assignment_id=assignment_id,
                    expected_generation=assignment.current_generation,
                    session_id=assignment.current_session_id,
                )
                if not self.runtime_port.verify_cancel(
                    cancellation,
                    task_execution_id=execution_id,
                    assignment_id=assignment_id,
                    expected_generation=assignment.current_generation,
                    session_id=assignment.current_session_id,
                ):
                    raise ChildRuntimeEvidenceError(
                        "restart discard could not verify Child cancellation"
                    )
                source_receipt_ref = cancellation.cancel_receipt_ref
                now = max(now, cancellation.cancelled_at_unix_ms)
            cancellation_known = bool(
                (abandon_after_restart or budget_exhausted)
                and cancellation.outcome_known
            )
            report = ChildCompletionReport(
                task_execution_id=execution_id,
                assignment_id=assignment_id,
                child_identity=assignment.child_identity,
                runtime_generation=assignment.current_generation,
                runtime_session_id=assignment.current_session_id,
                completion_source=(
                    ChildCompletionSource.WORKBENCH_RESTART_DISCARD
                    if abandon_after_restart
                    else ChildCompletionSource.DETACHED_BUDGET_EXHAUSTED
                    if budget_exhausted
                    else ChildCompletionSource.RUNTIME_OBSERVATION
                ),
                source_receipt_ref=source_receipt_ref,
                terminal_disposition=(
                    ChildWorkDisposition.CANCELLED
                    if cancellation_known
                    else ChildWorkDisposition.LOST
                ),
                report_missing=not cancellation_known,
                conclusion_summary=(
                    "Workbench restart discarded the unfinished Child task."
                    if abandon_after_restart
                    else "Detached Child exhausted its approved runtime budget."
                    if budget_exhausted
                    else "Detached Child runtime ended without a terminal report."
                ),
                unresolved_items=(
                    ()
                    if cancellation_known
                    else (
                        "No conclusive Child terminal outcome was recovered; the assignment was closed as lost.",
                    )
                ),
                outcome_unknown=not cancellation_known,
                responsibility_receipt_refs=(
                    ()
                    if cancellation_known
                    else (cancellation.responsibility_receipt_ref,)
                    if (abandon_after_restart or budget_exhausted)
                    and cancellation.responsibility_receipt_ref is not None
                    else (source_receipt_ref,)
                ),
                reported_at_unix_ms=now,
            )
            return self._complete_post_final_locked(
                report,
                controller_source=True,
                cleanup_when_settled=not abandon_after_restart,
            )

    def _recover_execution_sagas(
        self,
        execution_id: str,
        *,
        recovered_at_unix_ms: int | None = None,
    ) -> tuple[ChildCompletionReceipt, ...]:
        """Recover every durable B08 spawn, result, postcommit, and delivery phase."""

        at = recovered_at_unix_ms or self._now(execution_id)
        with _CrossProcessFileLock(self._lock_path(execution_id)):
            self._recover_spawn_sagas_locked(
                execution_id,
                recovered_at_unix_ms=at,
            )
            recovered = self._recover_result_sagas_locked(execution_id)

        # The official B04 B08 adapter calls this method directly. Reconcile
        # every still-live generation after the durable saga pass so a parent
        # restart can recover a committed runtime result or close a genuinely
        # missing runtime without a second scheduler/lifecycle.
        view = self.lifecycle.read_lifecycle_view(execution_id)
        live_assignment_ids = tuple(
            item.assignment_id
            for item in view.child_assignments
            if item.child_result_record_id is None
            and item.resource_state
            in {ChildResourceState.RESERVED, ChildResourceState.LEASED}
            and item.current_generation > 0
        )
        for assignment_id in live_assignment_ids:
            self.reconcile_runtime(
                execution_id=execution_id,
                assignment_id=assignment_id,
                observed_at_unix_ms=at,
            )

        if not live_assignment_ids:
            return recovered
        with _CrossProcessFileLock(self._lock_path(execution_id)):
            return self._recover_result_sagas_locked(execution_id)

    def _recover_result_sagas_locked(
        self,
        execution_id: str,
        *,
        deliver_pending: bool = True,
    ) -> tuple[ChildCompletionReceipt, ...]:
        intents: dict[str, ChildResultIntent] = {}
        for intent in self._records(
            execution_id,
            RESULT_INTENT_EVENT,
            ChildResultIntent,
        ):
            assignment_id = intent.report.assignment_id
            prior = intents.get(assignment_id)
            if prior is not None and prior.report_sha256 != intent.report_sha256:
                raise ChildSagaConflictError("Child result intent is ambiguous")
            intents[assignment_id] = intent

        # First recover cleanup and the atomic result/outbox/inbox commit from
        # the exact durable report. Recovery never synthesizes a replacement.
        for assignment_id in sorted(intents):
            if self._result(execution_id, assignment_id) is not None:
                continue
            intent = intents[assignment_id]
            self._complete_locked(
                intent.report,
                controller_source=(
                    intent.report.completion_source
                    is not ChildCompletionSource.CHILD_RUNTIME
                ),
                defer_postcommit=True,
            )

        projection, inbox = self.task_store.load_projections(execution_id)
        consumed_ids = {
            event.payload["inbox_id"]
            for event in self._events(execution_id)
            if event.event_type == INBOX_CONSUMED_EVENT
            and isinstance(event.payload.get("inbox_id"), str)
        }
        pending_ids = {item.inbox_id for item in inbox.pending_items}
        results = tuple(sorted(projection.child_results, key=lambda item: item.assignment_id))

        # Then finish postcommit for every existing result, including results
        # that predate this controller instance. A result without its original
        # report intent is corruption rather than permission to rebuild one.
        for result in results:
            intent = intents.get(result.assignment_id)
            if intent is None:
                raise ChildSagaConflictError(
                    "durable Child result lacks its original result intent"
                )
            if result.assignment_id not in pending_ids | consumed_ids:
                raise ChildSagaConflictError(
                    "durable Child result lacks its atomic parent inbox fact"
                )
            self._ensure_name_released(result)
            self._ensure_budget_closed(intent.report, result)

        if deliver_pending:
            self._deliver_pending_locked(execution_id)
        return tuple(self._completion_receipt_for_result(result) for result in results)

    def deliver_pending(self, execution_id: str) -> int:
        with _CrossProcessFileLock(self._lock_path(execution_id)):
            return self._deliver_pending_locked(execution_id)

    def _deliver_pending_locked(self, execution_id: str) -> int:
        outbox = read_completion_outbox(self.task_store, execution_id)
        delivered = 0
        for envelope in outbox.pending:
            try:
                receipt = self.notifier.notify(envelope)
                if (
                    receipt.envelope_id != envelope.envelope_id
                    or receipt.assignment_id != envelope.assignment_id
                    or not self.notifier.verify_notification(envelope, receipt)
                ):
                    raise ChildSagaConflictError("completion notifier returned foreign receipt")
            except Exception:
                continue
            view = self.lifecycle.read_lifecycle_view(execution_id)
            assignment = self._assignment(view, envelope.assignment_id)
            if assignment is None:
                raise ChildSagaConflictError("completion outbox lost its assignment")
            if assignment.delivery_state is ChildDeliveryState.COMMITTED:
                updated = assignment.model_copy(
                    update={
                        "delivery_state": ChildDeliveryState.NOTIFIED,
                        "updated_at_unix_ms": max(
                            receipt.notified_at_unix_ms,
                            assignment.updated_at_unix_ms,
                        ),
                    }
                )
                operation = "completion-notified-assignment"
                facts = (
                    _fact(COMPLETION_NOTIFIED_EVENT, receipt),
                    _fact(CHILD_ASSIGNMENT_SNAPSHOT_EVENT, updated),
                )
            else:
                operation = "completion-notified"
                facts = (_fact(COMPLETION_NOTIFIED_EVENT, receipt),)
            self._commit(
                execution_id=execution_id,
                operation=operation,
                command_id=_stable_ref(
                    "b08-notified",
                    execution_id,
                    envelope.assignment_id,
                ),
                occurred_at_unix_ms=receipt.notified_at_unix_ms,
                build_facts=lambda _view, facts=facts: facts,
            )
            delivered += 1
        return delivered

    def consume_result(
        self,
        *,
        execution_id: str,
        assignment_id: str,
        review: ParentReviewDisposition,
        authorization: ChildResultConsumeAuthorization,
        consumed_at_unix_ms: int | None = None,
    ) -> ChildAssignment:
        if review in {
            ParentReviewDisposition.PENDING,
            ParentReviewDisposition.NOT_REVIEWED_DUE_FUSE,
        }:
            raise ChildAuthorizationError("normal Child consumption requires semantic review")
        with _CrossProcessFileLock(self._lock_path(execution_id)):
            view = self.lifecycle.read_lifecycle_view(execution_id)
            assignment = self._assignment(view, assignment_id)
            trusted_consume_time = _read_trusted_current_time(
                self.current_time_authority,
                execution_id,
            )
            if (
                assignment is None
                or authorization.task_execution_id != execution_id
                or authorization.assignment_id != assignment_id
                or authorization.review != review.value
                or authorization.predecessor_sequence != view.head_sequence
                or authorization.predecessor_sha256
                != view.head_transaction_sha256
                or not (
                    authorization.issued_at_unix_ms
                    <= trusted_consume_time
                    < authorization.lease_deadline_unix_ms
                )
                or not self.authorization_port.verify_consume_authorization(
                    authorization=authorization,
                    view=view,
                    assignment=assignment,
                    trusted_now_unix_ms=trusted_consume_time,
                )
            ):
                raise ChildAuthorizationError(
                    "Child consume requires the current Main lease authorization"
                )
            if (
                consumed_at_unix_ms is not None
                and consumed_at_unix_ms != trusted_consume_time
            ):
                raise ChildAuthorizationError(
                    "caller Child consume time differs from trusted current time"
                )
            return self._consume_locked(
                execution_id=execution_id,
                assignment_id=assignment_id,
                review=review,
                operation="result-consumed",
                consumed_at_unix_ms=trusted_consume_time,
                authorization=authorization,
            )

    def _consume_locked(
        self,
        *,
        execution_id: str,
        assignment_id: str,
        review: ParentReviewDisposition,
        operation: str,
        consumed_at_unix_ms: int,
        authorization: ChildResultConsumeAuthorization | None = None,
        fuse: FuseRecord | None = None,
    ) -> ChildAssignment:
        view = self.lifecycle.read_lifecycle_view(execution_id)
        assignment = self._assignment(view, assignment_id)
        if assignment is None:
            raise ChildNotFoundError("Child assignment does not exist")
        if assignment.delivery_state is ChildDeliveryState.RECONCILED:
            if assignment.parent_review is not review:
                raise ChildSagaConflictError("Child result already has another review")
            return assignment
        if assignment.child_result_record_id is None:
            raise ChildSagaConflictError("Child result is not durable")
        updated = assignment.model_copy(
            update={
                "delivery_state": ChildDeliveryState.RECONCILED,
                "parent_review": review,
                "updated_at_unix_ms": max(
                    consumed_at_unix_ms,
                    assignment.updated_at_unix_ms,
                ),
            }
        )
        if operation == "result-consumed":
            if authorization is None:
                raise ChildAuthorizationError(
                    "normal Child consume lacks its durable authorization"
                )
            authority_fact = _fact(
                RESULT_CONSUME_AUTHORIZED_EVENT,
                ChildResultConsumeAuthorizationFact(
                    authorization=authorization,
                    consumed_at_unix_ms=consumed_at_unix_ms,
                ),
            )
        elif operation == "fuse-reconciled":
            if fuse is None:
                raise ChildAuthorizationError(
                    "fuse reconciliation lacks exact B06 fuse evidence"
                )
            authority_fact = _fact(
                FUSE_RECONCILIATION_AUTHORIZED_EVENT,
                ChildFuseReconciliationFact(
                    authorization=ChildFuseReconciliationAuthorization(
                        task_execution_id=execution_id,
                        assignment_id=assignment_id,
                        generation=view.generation,
                        predecessor_sequence=view.head_sequence,
                        predecessor_sha256=view.head_transaction_sha256,
                        fuse_ref=fuse.fuse_ref,
                        fuse_sha256=fuse.fuse_sha256,
                        authorized_at_unix_ms=consumed_at_unix_ms,
                    ),
                    fuse=fuse,
                ),
            )
        elif operation == "cancel-result-consumed":
            authority_fact = _fact(
                CANCEL_RECONCILIATION_AUTHORIZED_EVENT,
                ChildCancelReconciliationFact(
                    task_execution_id=execution_id,
                    assignment_id=assignment_id,
                    generation=view.generation,
                    predecessor_sequence=view.head_sequence,
                    predecessor_sha256=view.head_transaction_sha256,
                    authorized_at_unix_ms=consumed_at_unix_ms,
                ),
            )
        else:
            raise ChildAuthorizationError("unknown Child consume authority")
        return_assignment = self._commit(
            execution_id=execution_id,
            operation=operation,
            command_id=_stable_ref("b08-consume", execution_id, assignment_id),
            occurred_at_unix_ms=consumed_at_unix_ms,
            build_facts=lambda _view: (
                authority_fact,
                _fact(INBOX_CONSUMED_EVENT, {"inbox_id": assignment_id}),
                _fact(CHILD_ASSIGNMENT_SNAPSHOT_EVENT, updated),
            ),
        )
        current = self._assignment(return_assignment, assignment_id)
        assert current is not None
        return current

    def reconcile_due_fuse(
        self,
        *,
        execution_id: str,
        fuse: FuseRecord,
        reconciled_at_unix_ms: int | None = None,
    ) -> tuple[ChildAssignment, ...]:
        at = reconciled_at_unix_ms or self._now(execution_id)
        if not self.budget_port.verify_fuse(
            task_execution_id=execution_id,
            fuse=fuse,
        ):
            raise ChildAuthorizationError(
                "B08 fuse reconciliation requires exact durable B06 evidence"
            )
        reconciled: list[ChildAssignment] = []
        with _CrossProcessFileLock(self._lock_path(execution_id)):
            while True:
                view = self.lifecycle.read_lifecycle_view(execution_id)
                candidate = next(
                    (
                        assignment
                        for assignment in view.child_assignments
                        if assignment.child_result_record_id is not None
                        and assignment.delivery_state is not ChildDeliveryState.RECONCILED
                    ),
                    None,
                )
                if candidate is None:
                    return tuple(reconciled)
                reconciled.append(
                    self._consume_locked(
                        execution_id=execution_id,
                        assignment_id=candidate.assignment_id,
                        review=ParentReviewDisposition.NOT_REVIEWED_DUE_FUSE,
                        operation="fuse-reconciled",
                        consumed_at_unix_ms=at,
                        fuse=fuse,
                    )
                )

    def wait_for_result(
        self,
        *,
        execution_id: str,
        assignment_id: str,
    ) -> ChildWaitOutcome:
        assignment = self._assignment(
            self.lifecycle.read_lifecycle_view(execution_id),
            assignment_id,
        )
        if assignment is None:
            raise ChildNotFoundError("Child assignment does not exist")
        return ChildWaitOutcome(
            assignment_id=assignment_id,
            timed_out=assignment.child_result_record_id is None,
            terminal=assignment.child_result_record_id is not None,
            child_result_record_id=assignment.child_result_record_id,
        )

    def reconcile_runtime(
        self,
        *,
        execution_id: str,
        assignment_id: str,
        observed_at_unix_ms: int | None = None,
        deliver_completion: bool = True,
    ) -> ChildAssignment:
        with _CrossProcessFileLock(self._lock_path(execution_id)):
            view = self.lifecycle.read_lifecycle_view(execution_id)
            assignment = self._assignment(view, assignment_id)
            if assignment is None:
                raise ChildNotFoundError("Child assignment does not exist")
            if assignment.child_result_record_id is not None:
                return assignment
            intent = (
                None if assignment.work_disposition is ChildWorkDisposition.RUNNING
                else self._result_intent(execution_id, assignment_id)
            )
            if intent is not None:
                self._complete_locked(
                    intent.report,
                    controller_source=(
                        intent.report.completion_source
                        is not ChildCompletionSource.CHILD_RUNTIME
                    ),
                    deliver_completion=deliver_completion,
                )
                current = self._assignment(
                    self.lifecycle.read_lifecycle_view(execution_id), assignment_id
                )
                assert current is not None
                return current
            observation = self.runtime_port.observe(
                task_execution_id=execution_id,
                assignment_id=assignment_id,
                expected_generation=max(1, assignment.current_generation),
            )
            if (
                not self.runtime_port.verify_observation(
                    observation,
                    task_execution_id=execution_id,
                    assignment_id=assignment_id,
                    expected_generation=max(1, assignment.current_generation),
                )
                or observation.task_execution_id != execution_id
                or observation.assignment_id != assignment_id
                or observation.generation != max(1, assignment.current_generation)
            ):
                raise ChildRuntimeEvidenceError(
                    "runtime observation belongs to another Child generation"
                )
            if observation.state is ChildRuntimeObservationState.ACTIVE:
                if observation.session_id != assignment.current_session_id:
                    raise ChildRuntimeEvidenceError(
                        "active runtime observation belongs to another session"
                    )
                return assignment
            recoverable_intent: ChildSpawnIntent | None = None
            recoverable_budget: ChildBudgetReservation | None = None
            if observation.state is ChildRuntimeObservationState.RECOVERABLE:
                recoverable_intent = self._spawn_intent(
                    execution_id,
                    assignment_id,
                )
                recoverable_budget = self._budget_fact(
                    execution_id,
                    assignment_id,
                )
                prior_lease = self._runtime_lease(execution_id, assignment_id)
                if (
                    recoverable_intent is None
                    or recoverable_budget is None
                    or prior_lease is None
                    or assignment.current_generation < 1
                    or prior_lease.task_execution_id != execution_id
                    or prior_lease.assignment_id != assignment_id
                    or prior_lease.child_identity != assignment.child_identity
                    or prior_lease.generation != assignment.current_generation
                    or prior_lease.session_id != assignment.current_session_id
                ):
                    raise ChildSagaConflictError(
                        "recoverable Child lacks its exact prior-generation facts"
                    )
                # A response-lost B06 dispatch belongs to this old launch. Repair
                # that fact before a replacement generation can become current.
                self._ensure_dispatch(
                    execution_id=execution_id,
                    assignment=assignment,
                    budget=recoverable_budget,
                    lease=prior_lease,
                )
            self._commit(
                execution_id=execution_id,
                operation="runtime-observed",
                command_id=_stable_ref(
                    "b08-runtime-observed",
                    execution_id,
                    assignment_id,
                    observation.observation_receipt_ref,
                ),
                occurred_at_unix_ms=observation.observed_at_unix_ms,
                build_facts=lambda _view: (
                    _fact(RUNTIME_OBSERVED_EVENT, observation),
                ),
            )
            if observation.state is ChildRuntimeObservationState.TERMINAL:
                terminal_report = self.runtime_port.terminal_report(
                    task_execution_id=execution_id,
                    assignment_id=assignment_id,
                    expected_generation=max(1, assignment.current_generation),
                )
                if terminal_report is not None:
                    if (
                        terminal_report.task_execution_id != execution_id
                        or terminal_report.assignment_id != assignment_id
                        or terminal_report.child_identity != assignment.child_identity
                        or terminal_report.runtime_generation
                        != assignment.current_generation
                        or terminal_report.runtime_session_id
                        != assignment.current_session_id
                        or terminal_report.completion_source
                        is not ChildCompletionSource.CHILD_RUNTIME
                        or not self.runtime_port.verify_completion(terminal_report)
                    ):
                        raise ChildRuntimeEvidenceError(
                            "terminal Child runtime report is foreign or unverifiable"
                        )
                    self._complete_locked(
                        terminal_report,
                        controller_source=False,
                        deliver_completion=deliver_completion,
                    )
                    current = self._assignment(
                        self.lifecycle.read_lifecycle_view(execution_id),
                        assignment_id,
                    )
                    assert current is not None
                    return current
            if observation.state is ChildRuntimeObservationState.RECOVERABLE:
                assert recoverable_intent is not None
                assert recoverable_budget is not None
                context = ChildRuntimeContext(
                    task_execution_id=execution_id,
                    assignment_id=assignment_id,
                    parent_main_agent=assignment.parent_main_agent.as_ref(),
                    child_identity=assignment.child_identity,
                    delegated_objective=assignment.delegated_objective,
                    completion_contract=assignment.completion_contract,
                    input_artifacts=assignment.input_artifacts,
                    capability_subset=tuple(
                        sorted(recoverable_intent.request.capability_subset)
                    ),
                    model_option_ref=assignment.model_option_ref,
                    budget_reservation_id=recoverable_budget.reservation_id,
                    input_envelope=recoverable_intent.input_envelope,
                )
                generation = assignment.current_generation + 1
                launch_request = ChildRuntimeLaunchRequest(
                    context=context,
                    generation=generation,
                    launch_idempotency_key=_stable_ref(
                        "b08-runtime-recover",
                        execution_id,
                        assignment_id,
                        str(generation),
                    ),
                    requested_at_unix_ms=(
                        observed_at_unix_ms or self._now(execution_id)
                    ),
                )
                lease = self.runtime_port.ensure_launched(launch_request)
                if not self.runtime_port.verify_launch(launch_request, lease):
                    raise ChildRuntimeEvidenceError(
                        "runtime rejected its recovered Child launch receipt"
                    )
                if (
                    lease.task_execution_id != execution_id
                    or lease.assignment_id != assignment_id
                    or lease.child_identity != assignment.child_identity
                    or lease.generation != generation
                ):
                    raise ChildRuntimeEvidenceError(
                        "recovered runtime launch belongs to another Child task or generation"
                    )
                recovered = assignment.model_copy(
                    update={
                        "work_disposition": ChildWorkDisposition.RUNNING,
                        "resource_state": ChildResourceState.LEASED,
                        "current_generation": lease.generation,
                        "current_session_id": lease.session_id,
                        "updated_at_unix_ms": max(
                            lease.launched_at_unix_ms,
                            assignment.updated_at_unix_ms,
                        ),
                    }
                )
                committed = self._commit(
                    execution_id=execution_id,
                    operation="runtime-recovered",
                    command_id=_stable_ref(
                        "b08-runtime-recovered-fact",
                        execution_id,
                        assignment_id,
                        str(generation),
                    ),
                    occurred_at_unix_ms=recovered.updated_at_unix_ms,
                    build_facts=lambda _view: (
                        _fact(RUNTIME_LAUNCHED_EVENT, lease),
                        _fact(CHILD_ASSIGNMENT_SNAPSHOT_EVENT, recovered),
                    ),
                )
                current = self._assignment(committed, assignment_id)
                assert current is not None
                return current
            receipt_ref = observation.observation_receipt_ref
            report = ChildCompletionReport(
                task_execution_id=execution_id,
                assignment_id=assignment_id,
                child_identity=assignment.child_identity,
                runtime_generation=assignment.current_generation,
                runtime_session_id=assignment.current_session_id,
                completion_source=ChildCompletionSource.RUNTIME_OBSERVATION,
                source_receipt_ref=receipt_ref,
                terminal_disposition=ChildWorkDisposition.LOST,
                report_missing=True,
                conclusion_summary="Child runtime could not be recovered; no terminal report was available.",
                unresolved_items=("Child runtime outcome requires later reconciliation.",),
                outcome_unknown=True,
                responsibility_receipt_refs=(receipt_ref,),
                reported_at_unix_ms=(
                    observed_at_unix_ms or self._now(execution_id)
                ),
            )
            self._complete_locked(
                report,
                controller_source=True,
                deliver_completion=deliver_completion,
            )
            current = self._assignment(
                self.lifecycle.read_lifecycle_view(execution_id), assignment_id
            )
            assert current is not None
            return current

    def cancel_parent(
        self,
        *,
        execution_id: str,
        cancelled_at_unix_ms: int | None = None,
    ) -> tuple[ChildAssignment, ...]:
        at = cancelled_at_unix_ms or self._now(execution_id)
        with _CrossProcessFileLock(self._lock_path(execution_id)):
            cancel_view = self.lifecycle.read_lifecycle_view(execution_id)
            if (
                cancel_view.task_execution.lifecycle_state
                is not TaskLifecycleState.CANCELLING
                or not cancel_view.cancel_intent_recorded
            ):
                raise ChildAuthorizationError(
                    "Child cancellation requires the canonical parent CANCELLING state"
                )
            for starting in tuple(cancel_view.child_assignments):
                if (
                    starting.child_result_record_id is not None
                    or starting.work_disposition
                    is not ChildWorkDisposition.STARTING
                    or starting.current_generation != 0
                ):
                    continue
                intent = self._spawn_intent(
                    execution_id,
                    starting.assignment_id,
                )
                budget = self._budget_fact(
                    execution_id,
                    starting.assignment_id,
                )
                if intent is None or budget is None:
                    raise ChildSagaConflictError(
                        "published starting Child lacks its spawn or budget fact"
                    )
                abort = self.runtime_port.abort_unstarted(
                    self._starting_launch_request(
                        assignment=starting,
                        intent=intent,
                        budget=budget,
                    )
                )
                if abort is not None:
                    self._close_launch_aborted_locked(abort)
            self._recover_spawn_sagas_locked(
                execution_id,
                recovered_at_unix_ms=at,
                cancel_unpublished=True,
            )
            self._recover_result_sagas_locked(
                execution_id,
                deliver_pending=False,
            )
            completed: list[ChildAssignment] = []
            while True:
                view = self.lifecycle.read_lifecycle_view(execution_id)
                assignment = next(
                    (
                        item
                        for item in view.child_assignments
                        if item.child_result_record_id is None
                    ),
                    None,
                )
                if assignment is None:
                    break
                result_intent = self._result_intent(
                    execution_id,
                    assignment.assignment_id,
                )
                if result_intent is not None:
                    self._complete_locked(
                        result_intent.report,
                        controller_source=(
                            result_intent.report.completion_source
                            is not ChildCompletionSource.CHILD_RUNTIME
                        ),
                    )
                    completed.append(
                        self._consume_locked(
                            execution_id=execution_id,
                            assignment_id=assignment.assignment_id,
                            review=ParentReviewDisposition.NO_LONGER_NEEDED,
                            operation="cancel-result-consumed",
                            consumed_at_unix_ms=at,
                        )
                    )
                    continue
                cancellation = self._runtime_cancel_for_assignment(
                    execution_id,
                    assignment.assignment_id,
                )
                cancellation_was_durable = cancellation is not None
                if cancellation is None:
                    cancellation = self.runtime_port.cancel(
                        task_execution_id=execution_id,
                        assignment_id=assignment.assignment_id,
                        expected_generation=assignment.current_generation,
                        session_id=assignment.current_session_id,
                    )
                if (
                    not self.runtime_port.verify_cancel(
                        cancellation,
                        task_execution_id=execution_id,
                        assignment_id=assignment.assignment_id,
                        expected_generation=assignment.current_generation,
                        session_id=assignment.current_session_id,
                    )
                    or cancellation.task_execution_id != execution_id
                    or cancellation.assignment_id != assignment.assignment_id
                    or cancellation.generation != assignment.current_generation
                    or cancellation.session_id != assignment.current_session_id
                ):
                    raise ChildRuntimeEvidenceError(
                        "runtime cancellation belongs to another Child lease"
                    )
                if not cancellation_was_durable:
                    self._commit(
                        execution_id=execution_id,
                        operation="runtime-cancelled",
                        command_id=_stable_ref(
                            "b08-runtime-cancelled",
                            execution_id,
                            assignment.assignment_id,
                            cancellation.cancel_receipt_ref,
                        ),
                        occurred_at_unix_ms=cancellation.cancelled_at_unix_ms,
                        build_facts=lambda _view, cancellation=cancellation: (
                            _fact(RUNTIME_CANCELLED_EVENT, cancellation),
                        ),
                    )
                terminal_report = self.runtime_port.terminal_report(
                    task_execution_id=execution_id,
                    assignment_id=assignment.assignment_id,
                    expected_generation=assignment.current_generation,
                )
                if terminal_report is not None:
                    if not self.runtime_port.verify_completion(terminal_report):
                        raise ChildRuntimeEvidenceError("cancelled Child terminal report is unverifiable")
                    self._complete_locked(terminal_report, controller_source=False)
                    completed.append(self._consume_locked(
                        execution_id=execution_id,
                        assignment_id=assignment.assignment_id,
                        review=ParentReviewDisposition.NO_LONGER_NEEDED,
                        operation="cancel-result-consumed",
                        consumed_at_unix_ms=at,
                    ))
                    continue
                if cancellation.outcome_known:
                    disposition = ChildWorkDisposition.CANCELLED
                    report_missing = False
                    outcome_unknown = False
                    receipts: tuple[str, ...] = ()
                else:
                    disposition = ChildWorkDisposition.LOST
                    report_missing = True
                    outcome_unknown = True
                    assert cancellation.responsibility_receipt_ref is not None
                    receipts = (cancellation.responsibility_receipt_ref,)
                report = ChildCompletionReport(
                    task_execution_id=execution_id,
                    assignment_id=assignment.assignment_id,
                    child_identity=assignment.child_identity,
                    runtime_generation=assignment.current_generation,
                    runtime_session_id=assignment.current_session_id,
                    completion_source=ChildCompletionSource.PARENT_CANCELLATION,
                    source_receipt_ref=cancellation.cancel_receipt_ref,
                    terminal_disposition=disposition,
                    report_missing=report_missing,
                    conclusion_summary="Parent cancellation closed this Child assignment.",
                    outcome_unknown=outcome_unknown,
                    responsibility_receipt_refs=receipts,
                    reported_at_unix_ms=max(at, cancellation.cancelled_at_unix_ms),
                )
                self._complete_locked(report, controller_source=True)
                completed.append(
                    self._consume_locked(
                        execution_id=execution_id,
                        assignment_id=assignment.assignment_id,
                        review=ParentReviewDisposition.NO_LONGER_NEEDED,
                        operation="cancel-result-consumed",
                        consumed_at_unix_ms=at,
                    )
                )
            view = self.lifecycle.read_lifecycle_view(execution_id)
            already_completed = {item.assignment_id for item in completed}
            for assignment in view.child_assignments:
                if (
                    assignment.child_result_record_id is None
                    or assignment.delivery_state is ChildDeliveryState.RECONCILED
                    or assignment.assignment_id in already_completed
                ):
                    continue
                completed.append(
                    self._consume_locked(
                        execution_id=execution_id,
                        assignment_id=assignment.assignment_id,
                        review=ParentReviewDisposition.NO_LONGER_NEEDED,
                        operation="cancel-result-consumed",
                        consumed_at_unix_ms=at,
                    )
                )
            self._deliver_pending_locked(execution_id)
            return tuple(completed)

    def child_barrier_evidence(
        self,
        *,
        execution_id: str,
        observed_at_unix_ms: int | None = None,
    ) -> BarrierDomainEvidence:
        view = self.lifecycle.read_lifecycle_view(execution_id)
        open_refs = child_barrier_open_refs(
            view=view,
            task_store=self.task_store,
            identity_allocator=self.identity_allocator,
            budget_port=self.budget_port,
        )
        source_head = child_barrier_source_head(
            view=view,
            task_store=self.task_store,
            identity_allocator=self.identity_allocator,
            budget_port=self.budget_port,
        )
        values = {
            "domain": "child",
            "task_execution_id": execution_id,
            "generation": view.generation,
            "source_authority": CHILD_CONTROLLER_AUTHORITY_REF,
            "source_sequence": source_head.sequence,
            "source_head_sha256": source_head.head_sha256,
            "closed": not open_refs,
            "open_obligation_refs": open_refs,
            "observed_at_unix_ms": (
                observed_at_unix_ms or self._now(execution_id)
            ),
        }
        return BarrierDomainEvidence(
            **values,
            evidence_sha256=canonical_sha256(
                {**values, "open_obligation_refs": list(open_refs)}
            ),
        )

    def record_child_barrier(
        self,
        *,
        execution_id: str,
        command_id: str,
        observed_at_unix_ms: int | None = None,
    ) -> LifecycleView:
        with _CrossProcessFileLock(self._lock_path(execution_id)):
            evidence = self.child_barrier_evidence(
                execution_id=execution_id,
                observed_at_unix_ms=observed_at_unix_ms,
            )
            return self.lifecycle.record_barrier_evidence(
                evidence,
                command_id=command_id,
            )


_CHILD_DOMAIN_EVENT_TYPES = frozenset(
    {
        SPAWN_INTENT_EVENT,
        SPAWN_PREPARED_EVENT,
        SPAWN_SLOT_RELEASED_EVENT,
        SPAWN_ABORTED_EVENT,
        SPAWN_COMPENSATED_EVENT,
        SPAWN_COMPENSATION_INTENT_EVENT,
        IDENTITY_RESERVED_EVENT,
        BUDGET_RESERVED_EVENT,
        RUNTIME_LAUNCHED_EVENT,
        RUNTIME_LAUNCH_ABORTED_EVENT,
        DISPATCH_RECORDED_EVENT,
        RESULT_INTENT_EVENT,
        RUNTIME_CLEANED_EVENT,
        RUNTIME_CLEANUP_REJECTED_EVENT,
        RUNTIME_OBSERVED_EVENT,
        RUNTIME_CANCELLED_EVENT,
        BUDGET_CLOSED_EVENT,
        CHILD_ASSIGNMENT_SNAPSHOT_EVENT,
        CHILD_RESULT_SNAPSHOT_EVENT,
        COMPLETION_ENQUEUED_EVENT,
        COMPLETION_NOTIFIED_EVENT,
        INBOX_UPSERT_EVENT,
        INBOX_CONSUMED_EVENT,
    }
)


def child_barrier_source_head(
    *,
    view: LifecycleView,
    task_store: TaskExecutionStore,
    identity_allocator: IdentityAllocator,
    budget_port: ChildTranchePort,
) -> ChildDurableSourceHead:
    task_sequence = 0
    task_head_sha256 = "0" * 64
    for transaction in task_store.read_transactions(view.execution_id):
        if any(
            event.event_type in _CHILD_DOMAIN_EVENT_TYPES
            for event in transaction.events
        ):
            task_sequence = transaction.sequence
            task_head_sha256 = transaction.transaction_sha256
    allocator = identity_allocator.load_projection(
        view.main_agent.identity.agent_authority_namespace
    )
    budget = budget_port.source_head(task_execution_id=view.execution_id)
    composite = {
        "task_execution_id": view.execution_id,
        "task_child_sequence": task_sequence,
        "task_child_head_sha256": task_head_sha256,
        "allocator_sequence": allocator.last_sequence,
        "allocator_head_sha256": allocator.last_transaction_sha256 or "0" * 64,
        "budget_sequence": budget.sequence,
        "budget_head_sha256": budget.head_sha256,
    }
    return ChildDurableSourceHead(
        sequence=task_sequence,
        head_sha256=canonical_sha256(composite),
    )


def _child_open_refs(
    *,
    view: LifecycleView,
    task_store: TaskExecutionStore,
    identity_allocator: IdentityAllocator,
    budget_port: ChildTranchePort,
    delivery_closed_states: frozenset[ChildDeliveryState],
) -> tuple[str, ...]:
    open_refs: list[str] = []
    terminal = {
        ChildWorkDisposition.COMPLETED,
        ChildWorkDisposition.FAILED,
        ChildWorkDisposition.CANCELLED,
        ChildWorkDisposition.LOST,
    }
    for assignment in view.child_assignments:
        reasons: list[str] = []
        if assignment.work_disposition not in terminal:
            reasons.append("work")
        if assignment.resource_state is not ChildResourceState.RELEASED:
            reasons.append("resource")
        if assignment.child_name_lease.state is not NameLeaseState.RELEASED:
            reasons.append("name")
        if assignment.delivery_state not in delivery_closed_states:
            reasons.append("delivery")
        if not budget_port.is_closed(
            task_execution_id=view.execution_id,
            assignment_id=assignment.assignment_id,
        ):
            reasons.append("budget")
        if reasons:
            open_refs.append(
                f"{assignment.assignment_id}-{'-'.join(reasons)}"
            )
    for reservation in identity_allocator.unpublished_reservations(
        view.main_agent.identity.agent_authority_namespace
    ):
        if (
            reservation.task_execution_id == view.execution_id
            and reservation.identity.agent_kind is AgentKind.CHILD
        ):
            open_refs.append(f"{reservation.assignment_id}-identity-publication")
    intents: dict[str, ChildSpawnIntent] = {}
    prepared: set[str] = set()
    identity: dict[str, ChildIdentityReservationFact] = {}
    budget: set[str] = set()
    compensation_intent: set[str] = set()
    terminal: set[str] = set()
    for transaction in task_store.read_transactions(view.execution_id):
        for event in transaction.events:
            if event.event_type == SPAWN_INTENT_EVENT:
                item = _decode(ChildSpawnIntent, event.payload)
                intents[item.request.assignment_id] = item
            elif event.event_type == SPAWN_PREPARED_EVENT:
                item = _decode(ChildSlotReservation, event.payload)
                prepared.add(item.assignment_id)
            elif event.event_type == SPAWN_SLOT_RELEASED_EVENT:
                item = _decode(ChildSlotReleased, event.payload)
                prepared.discard(item.assignment_id)
            elif event.event_type == IDENTITY_RESERVED_EVENT:
                item = _decode(ChildIdentityReservationFact, event.payload)
                identity[item.assignment_id] = item
            elif event.event_type == BUDGET_RESERVED_EVENT:
                item = _decode(ChildBudgetReservation, event.payload)
                budget.add(item.assignment_id)
            elif event.event_type == SPAWN_COMPENSATION_INTENT_EVENT:
                item = _decode(ChildSpawnCompensationIntent, event.payload)
                compensation_intent.add(item.assignment_id)
            elif event.event_type in {
                SPAWN_ABORTED_EVENT,
                SPAWN_COMPENSATED_EVENT,
            }:
                assignment_id = event.payload.get("assignment_id")
                if isinstance(assignment_id, str):
                    terminal.add(assignment_id)
    published = {item.assignment_id for item in view.child_assignments}
    saga_ids = (
        set(intents)
        | prepared
        | set(identity)
        | budget
        | compensation_intent
        | terminal
    )
    for assignment_id in saga_ids:
        if assignment_id in published:
            continue
        if assignment_id not in intents:
            open_refs.append(f"{assignment_id}-orphan-spawn-stage")
            continue
        if assignment_id not in terminal:
            phases = ["intent"]
            if assignment_id in prepared:
                phases.append("prepared")
            if assignment_id in identity:
                phases.append("identity")
            if assignment_id in budget:
                phases.append("budget")
            if assignment_id in compensation_intent:
                phases.append("compensation")
            open_refs.append(f"{assignment_id}-spawn-{'-'.join(phases)}")
            continue
        if assignment_id in prepared:
            open_refs.append(f"{assignment_id}-terminal-slot")
        identity_fact = identity.get(assignment_id)
        if identity_fact is not None and not identity_allocator.is_unpublished_child_compensated(
            namespace=view.main_agent.identity.agent_authority_namespace,
            reservation_id=identity_fact.reservation.reservation_id,
        ):
            open_refs.append(f"{assignment_id}-terminal-identity")
    return tuple(sorted(open_refs))


def child_barrier_open_refs(
    *,
    view: LifecycleView,
    task_store: TaskExecutionStore,
    identity_allocator: IdentityAllocator,
    budget_port: ChildTranchePort,
) -> tuple[str, ...]:
    return _child_open_refs(
        view=view,
        task_store=task_store,
        identity_allocator=identity_allocator,
        budget_port=budget_port,
        delivery_closed_states=frozenset({ChildDeliveryState.RECONCILED}),
    )


def child_startup_recovery_open_refs(
    *,
    view: LifecycleView,
    task_store: TaskExecutionStore,
    identity_allocator: IdentityAllocator,
    budget_port: ChildTranchePort,
) -> tuple[str, ...]:
    """Return physical/saga/outbox work, excluding notified parent review."""

    return _child_open_refs(
        view=view,
        task_store=task_store,
        identity_allocator=identity_allocator,
        budget_port=budget_port,
        delivery_closed_states=frozenset(
            {
                ChildDeliveryState.NOTIFIED,
                ChildDeliveryState.RECONCILED,
            }
        ),
    )


class B08BarrierVerifier:
    def __init__(
        self,
        *,
        task_store: TaskExecutionStore,
        identity_allocator: IdentityAllocator,
        budget_port: ChildTranchePort,
    ) -> None:
        self.task_store = task_store
        self.identity_allocator = identity_allocator
        self.budget_port = budget_port

    def __call__(self, evidence: BarrierDomainEvidence, view: LifecycleView) -> bool:
        open_refs = child_barrier_open_refs(
            view=view,
            task_store=self.task_store,
            identity_allocator=self.identity_allocator,
            budget_port=self.budget_port,
        )
        source_head = child_barrier_source_head(
            view=view,
            task_store=self.task_store,
            identity_allocator=self.identity_allocator,
            budget_port=self.budget_port,
        )
        values = {
            "domain": "child",
            "task_execution_id": view.execution_id,
            "generation": view.generation,
            "source_authority": CHILD_CONTROLLER_AUTHORITY_REF,
            "source_sequence": source_head.sequence,
            "source_head_sha256": source_head.head_sha256,
            "closed": not open_refs,
            "open_obligation_refs": open_refs,
            "observed_at_unix_ms": evidence.observed_at_unix_ms,
        }
        return (
            evidence.domain == "child"
            and evidence.task_execution_id == view.execution_id
            and evidence.generation == view.generation
            and evidence.source_authority == CHILD_CONTROLLER_AUTHORITY_REF
            and evidence.source_sequence == source_head.sequence
            and evidence.source_head_sha256 == source_head.head_sha256
            and evidence.closed == (not open_refs)
            and evidence.open_obligation_refs == open_refs
            and evidence.evidence_sha256
            == canonical_sha256(
                {**values, "open_obligation_refs": list(open_refs)}
            )
        )


class B08DispatchBindingVerifier:
    """B06 verifier joining a Child tranche dispatch to the durable B08 launch."""

    def __init__(self, task_store: TaskExecutionStore) -> None:
        self.task_store = task_store

    def verify_dispatch_binding(
        self,
        *,
        effect_receipt_ref: str,
        reservation: BudgetReservation,
        view: LifecycleView,
    ) -> DispatchBindingVerification | None:
        if reservation.assignment_id is None:
            return None
        launch: ChildRuntimeLease | None = None
        launch_sequence: int | None = None
        intent: ChildSpawnIntent | None = None
        for transaction in self.task_store.read_transactions(view.execution_id):
            for event in transaction.events:
                if event.event_type == RUNTIME_LAUNCHED_EVENT:
                    candidate = _decode(ChildRuntimeLease, event.payload)
                    if (
                        candidate.task_execution_id == view.execution_id
                        and candidate.assignment_id == reservation.assignment_id
                        and candidate.launch_receipt_ref == effect_receipt_ref
                    ):
                        launch = candidate
                        launch_sequence = transaction.sequence
                elif event.event_type == SPAWN_INTENT_EVENT:
                    candidate_intent = _decode(ChildSpawnIntent, event.payload)
                    if (
                        candidate_intent.request.assignment_id
                        == reservation.assignment_id
                    ):
                        intent = candidate_intent
        if launch is None or launch_sequence is None or intent is None:
            return None
        if (
            reservation.execution_id != view.execution_id
            or launch.task_execution_id != view.execution_id
            or reservation.consumer.identity != launch.child_identity
            or reservation.consumer.assignment_id != launch.assignment_id
        ):
            return None
        candidate_ref = intent.request.allocation.candidate_ref
        values = {
            "authority_ref": CHILD_CONTROLLER_AUTHORITY_REF,
            "reservation_id": reservation.reservation_id,
            "reservation_sha256": reservation.reservation_sha256,
            "effect_receipt_ref": effect_receipt_ref,
            "authorization_payload_sha256": canonical_sha256(
                {
                    "task_execution_id": launch.task_execution_id,
                    "assignment_id": launch.assignment_id,
                    "generation": launch.generation,
                    "launch_receipt_ref": launch.launch_receipt_ref,
                }
            ),
            "effect_request_sha256": intent.request_sha256,
            "effect_kind": "child_assignment",
            "effect_owner_sha256": canonical_sha256(reservation.reserved_by),
            "effect_subject_ref": launch.assignment_id,
            "effect_intent_ref": candidate_ref,
            "effect_intent_sha256": intent.request_sha256,
            "step_id": candidate_ref,
            "plan_item_id": candidate_ref,
            "attempt_ref": candidate_ref,
            "authorized_generation": reservation.generation,
            "effect_started_sequence": launch_sequence,
        }
        return DispatchBindingVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


class B08UnpublishedChildTrancheVerifier:
    """Replays B08 abort/identity facts for B06 unpublished compensation."""

    def __init__(self, task_store: TaskExecutionStore) -> None:
        self.task_store = task_store

    def verify_unpublished_child_tranche_compensation(
        self,
        *,
        request: UnpublishedChildTrancheCompensationRequest,
        reservation: BudgetReservation,
        view: LifecycleView,
    ) -> UnpublishedChildTrancheCompensationVerification | None:
        try:
            if (
                request.binding != binding_from_view(view)
                or request.assignment_id != reservation.assignment_id
                or reservation.kind is not ReservationKind.CHILD_TRANCHE
                or reservation.subject_ref != request.assignment_id
                or reservation.consumer.assignment_id != request.assignment_id
                or reservation.execution_id != view.execution_id
            ):
                return None
            compensation_matches: list[
                tuple[object, object, ChildSpawnCompensationIntent]
            ] = []
            spawn_intent: ChildSpawnIntent | None = None
            identity_fact: ChildIdentityReservationFact | None = None
            assignment_published = False
            for transaction in self.task_store.read_transactions(view.execution_id):
                for event in transaction.events:
                    if event.event_type == SPAWN_COMPENSATION_INTENT_EVENT:
                        candidate = _decode(
                            ChildSpawnCompensationIntent,
                            event.payload,
                        )
                        if (
                            candidate.compensation_intent_ref
                            == request.compensation_intent_ref
                        ):
                            compensation_matches.append(
                                (transaction, event, candidate)
                            )
                    elif event.event_type == SPAWN_INTENT_EVENT:
                        candidate = _decode(ChildSpawnIntent, event.payload)
                        if (
                            candidate.request.assignment_id
                            == request.assignment_id
                        ):
                            spawn_intent = candidate
                    elif event.event_type == IDENTITY_RESERVED_EVENT:
                        candidate = _decode(
                            ChildIdentityReservationFact,
                            event.payload,
                        )
                        if candidate.assignment_id == request.assignment_id:
                            identity_fact = candidate
                    elif event.event_type == CHILD_ASSIGNMENT_SNAPSHOT_EVENT and (
                        event.payload.get("assignment_id")
                        == request.assignment_id
                    ):
                        assignment_published = True
            if (
                len(compensation_matches) != 1
                or spawn_intent is None
                or identity_fact is None
                or assignment_published
            ):
                return None
            transaction, event, compensation_intent = compensation_matches[0]
            identity = identity_fact.reservation
            if (
                compensation_intent.task_execution_id != view.execution_id
                or compensation_intent.assignment_id != request.assignment_id
                or compensation_intent.spawn_intent_sha256
                != spawn_intent.request_sha256
                or compensation_intent.identity_reservation_id
                != identity.reservation_id
                or compensation_intent.identity_reservation_sha256
                != canonical_sha256(identity)
                or compensation_intent.name_lease_id
                != identity.name_lease.lease_id
                or compensation_intent.reason != request.reason
                or identity.published_to_task_ledger
                or reservation.consumer.identity != identity.identity
                or reservation.consumer.parent_main_agent
                != view.main_agent.identity.as_ref()
                or (
                    compensation_intent.expected_budget_reservation_id
                    is not None
                    and (
                        compensation_intent.expected_budget_reservation_id
                        != reservation.reservation_id
                        or compensation_intent.expected_budget_reservation_sha256
                        != reservation.reservation_sha256
                    )
                )
            ):
                return None
            values = {
                "authority_ref": CHILD_CONTROLLER_AUTHORITY_REF,
                "request_sha256": canonical_sha256(request),
                "execution_id": view.execution_id,
                "generation": view.generation,
                "reservation_id": reservation.reservation_id,
                "reservation_sha256": reservation.reservation_sha256,
                "assignment_id": request.assignment_id,
                "compensation_intent_ref": request.compensation_intent_ref,
                "compensation_intent_payload_sha256": event.payload_sha256,
                "compensation_intent_ledger_sequence": transaction.sequence,
                "compensation_intent_transaction_sha256": (
                    transaction.transaction_sha256
                ),
                "identity_reservation_id": identity.reservation_id,
                "identity_reservation_sha256": canonical_sha256(identity),
                "assignment_absent": True,
                "dispatch_absent": True,
                "usage_absent": True,
            }
            return UnpublishedChildTrancheCompensationVerification(
                **values,
                verification_sha256=canonical_sha256(values),
            )
        except (StoreError, TypeError, ValueError):
            return None


class B08ChildClosureVerifier:
    """B06 verifier for the exact immutable ChildResult and runtime cleanup pair."""

    def __init__(self, task_store: TaskExecutionStore) -> None:
        self.task_store = task_store

    def verify_child_closure(
        self,
        *,
        evidence: ChildTerminalEvidence,
        reservation: BudgetReservation,
        view: LifecycleView,
    ) -> ChildClosureVerification | None:
        try:
            result_evidence = self.task_store.child_result_evidence(
                view.execution_id,
                child_result_record_id=evidence.child_result_record_ref,
            )
            projection, _inbox = self.task_store.load_projections(view.execution_id)
            assignment = next(
                item
                for item in projection.child_assignments
                if item.assignment_id == evidence.assignment_id
            )
            def records(event_type, model_type, *, assigned=False):
                index = _child_records_index(
                    self.task_store, view.execution_id, event_type, model_type,
                )
                return (
                    index.by_assignment.get(evidence.assignment_id, ())
                    if assigned else index.records
                )

            cleanups = {
                fact.cleanup.cleanup_receipt_ref: fact.cleanup
                for fact in records(RUNTIME_CLEANED_EVENT, ChildRuntimeCleanupFact, assigned=True)
                if fact.cleanup.task_execution_id == view.execution_id
            }
            reports = tuple(
                fact.report
                for fact in records(RESULT_INTENT_EVENT, ChildResultIntent, assigned=True)
            )
            launches = tuple(
                launch
                for launch in records(RUNTIME_LAUNCHED_EVENT, ChildRuntimeLease, assigned=True)
                if launch.task_execution_id == view.execution_id
            )
            launch_aborts = {
                item.launch_abort_receipt_ref: item
                for item in records(RUNTIME_LAUNCH_ABORTED_EVENT, ChildRuntimeLaunchAbortReceipt)
            }
            observations = {
                item.observation_receipt_ref: item
                for item in records(RUNTIME_OBSERVED_EVENT, ChildRuntimeObservation)
            }
            cancellations = {
                item.cancel_receipt_ref: item
                for item in records(RUNTIME_CANCELLED_EVENT, ChildRuntimeCancelReceipt)
            }
        except (StopIteration, StoreError, TypeError, ValueError):
            return None
        result = result_evidence.child_result
        cleanup = cleanups.get(evidence.resource_released_receipt_ref)
        if cleanup is None or len(reports) != 1:
            return None
        report = reports[0]
        source_bound = False
        if report.completion_source is ChildCompletionSource.CHILD_RUNTIME:
            source_bound = any(
                launch.generation == report.runtime_generation
                and launch.task_execution_id == report.task_execution_id
                and launch.session_id == report.runtime_session_id
                for launch in launches
            )
        elif report.completion_source is ChildCompletionSource.RUNTIME_OBSERVATION:
            observation = observations.get(report.source_receipt_ref)
            source_bound = bool(
                observation is not None
                and observation.task_execution_id == report.task_execution_id
                and observation.assignment_id == report.assignment_id
                and observation.generation == report.runtime_generation
                and observation.state
                in {
                    ChildRuntimeObservationState.MISSING,
                    ChildRuntimeObservationState.TERMINAL,
                }
            )
        elif report.completion_source is ChildCompletionSource.LAUNCH_ABORTED:
            abort = launch_aborts.get(report.source_receipt_ref)
            source_bound = bool(
                abort is not None
                and abort.task_execution_id == report.task_execution_id
                and abort.assignment_id == report.assignment_id
                and abort.provider_effect_absent
                and abort.outcome_known
                and report.runtime_generation == 0
                and report.runtime_session_id is None
                and report.terminal_disposition
                is (
                    ChildWorkDisposition.CANCELLED
                    if abort.reason.value == "parent_cancelled"
                    else ChildWorkDisposition.FAILED
                )
            )
        else:
            cancellation = cancellations.get(report.source_receipt_ref)
            source_bound = bool(
                cancellation is not None
                and cancellation.task_execution_id == report.task_execution_id
                and cancellation.assignment_id == report.assignment_id
                and cancellation.generation == report.runtime_generation
                and cancellation.session_id == report.runtime_session_id
            )
        if (
            evidence.execution_id != view.execution_id
            or evidence.assignment_id != reservation.assignment_id
            or evidence.reservation_id != reservation.reservation_id
            or result.assignment_id != evidence.assignment_id
            or report.task_execution_id != view.execution_id
            or evidence.child_result_sha256 != canonical_sha256(result)
            or assignment.child_result_record_id != result.child_result_record_id
            or assignment.budget_grant_id != reservation.reservation_id
            or assignment.resource_state is not ChildResourceState.RELEASED
            or result.resource_state is not ChildResourceState.RELEASED
            or tuple(evidence.cleanup_receipt_refs)
            != (cleanup.cleanup_receipt_ref,)
            or cleanup.task_execution_id != view.execution_id
            or cleanup.assignment_id != assignment.assignment_id
            or cleanup.generation != report.runtime_generation
            or cleanup.session_id != report.runtime_session_id
            or not cleanup.runtime_absent
            or assignment.current_generation != report.runtime_generation
            or assignment.current_session_id is not None
            or report.child_identity != result.child_identity
            or report.terminal_disposition != result.terminal_disposition
            or report.report_missing != result.report_missing
            or (
                report.completion_source is ChildCompletionSource.CHILD_RUNTIME
                and report.measurement_method_ref
                != result.measurement_method_ref
            )
            or result.measured_usage != cleanup.measured_usage
            or result.measurement_method_ref != cleanup.measurement_method_ref
            or not source_bound
        ):
            return None
        values = {
            "authority_ref": CHILD_CONTROLLER_AUTHORITY_REF,
            "evidence_sha256": evidence.evidence_sha256,
            "reservation_sha256": reservation.reservation_sha256,
            "verified_terminal_and_cleanup": True,
        }
        return ChildClosureVerification(
            **values,
            verification_sha256=canonical_sha256(values),
        )


def _child_result_usage(
    task_store: TaskExecutionStore,
    result: ChildResultRecord,
) -> tuple[MeasuredBudgetVector, str | None]:
    if result.measured_usage is None:
        return (
            MeasuredBudgetVector.unknown_all()
            if result.outcome_unknown else _measured_budget(result.budget_consumed),
            None,
        )
    from .child_runtime import _child_meter_free_payload

    if result.measurement_method_ref not in {
        CHILD_LEGACY_ACTUAL_USAGE_METHOD_V3,
        CHILD_FRAMEWORK_USAGE_METHOD_V4,
    }:
        raise ChildRuntimeEvidenceError("Child measurement method is unsupported")
    validate_child_terminal_measurement(
        measured_usage=result.measured_usage,
        measurement_method_ref=result.measurement_method_ref,
    )
    transactions = task_store.read_transactions(result.task_execution_id)
    if not 1 <= result.committed_sequence <= len(transactions):
        raise ChildRuntimeEvidenceError("Child measurement lacks its durable result transaction")
    transaction = transactions[result.committed_sequence - 1]
    if transaction.sequence != result.committed_sequence:
        raise ChildRuntimeEvidenceError("Child measurement lacks its durable result transaction")
    product_event_types = (
        RUNTIME_CLEANED_EVENT, CHILD_ASSIGNMENT_SNAPSHOT_EVENT,
        CHILD_RESULT_SNAPSHOT_EVENT, COMPLETION_ENQUEUED_EVENT, INBOX_UPSERT_EVENT,
    )
    events = tuple(event for event in transaction.events
                   if event.event_type in product_event_types)
    if tuple(event.event_type for event in events) != product_event_types or (
        projection_event_value(ChildResultRecord, events[2]) != result
    ):
        raise ChildRuntimeEvidenceError("Child measurement result products are foreign")
    cleanup = projection_event_value(ChildRuntimeCleanupFact, events[0]).cleanup
    if (
        cleanup.measured_usage != result.measured_usage
        or cleanup.measurement_method_ref != result.measurement_method_ref
        or cleanup.assignment_id != result.assignment_id
        or cleanup.task_execution_id != result.task_execution_id
        or not cleanup.runtime_absent
    ):
        raise ChildRuntimeEvidenceError("Child result measurement is not its verified cleanup")
    # These products exist only after B08 commits. Runtime metering excludes
    # this cleanup receipt and B08 products; meter fields never charge themselves.
    products = [
        {"event_type": events[index].event_type,
         "payload": _child_meter_free_payload(events[index].payload)}
        for index in (0, 2, 3, 4)
    ]
    known = result.measured_usage.known_values()
    if "database_write_bytes" not in known:
        raise ChildRuntimeEvidenceError("Child controller logical usage is not measured")
    additional_database_bytes = sum(
        len(canonical_json_bytes(product["payload"])) for product in products
    )
    if result.measurement_method_ref == CHILD_FRAMEWORK_USAGE_METHOD_V4:
        # V4 is deliberately framework-only.  Rebuild the cumulative usage
        # through the omission-preserving constructor instead of
        # ``add_known_usage``, which materializes provider defaults as fields.
        framework_values = dict(known)
        framework_values["database_write_bytes"] += additional_database_bytes
        cumulative_usage = MeasuredBudgetVector.from_framework_usage(
            **framework_values
        )
    else:
        # V3 remains a read-only legacy path and keeps its provider receipt
        # observations intact while the B08 product bytes are added.
        cumulative_usage = add_known_usage(
            result.measured_usage,
            database_write_bytes=additional_database_bytes,
        )
    return (
        cumulative_usage,
        canonical_sha256(products),
    )


class B08ChildUsageMeasurementVerifier:
    """Recomputes Child settlement usage from the immutable B08 result."""

    verifier_ref = "workbench:v2:b08-child-usage"

    def __init__(self, task_store: TaskExecutionStore) -> None:
        if type(task_store) is not TaskExecutionStore:
            raise ChildAuthorizationError(
                "B08 usage verifier requires the canonical Task store"
            )
        self.task_store = task_store
        self.data_root = task_store.data_root

    def verify_usage_measurement(
        self,
        *,
        measurement_binding,
        cumulative_usage: MeasuredBudgetVector,
        usage_receipt_ref: str,
        responsibility_receipt_ref: str | None,
        disposition: SettlementDisposition | None,
        reservation: BudgetReservation,
        dispatch,
        view: LifecycleView,
    ) -> UsageMeasurementBindingVerification | None:
        try:
            if (
                measurement_binding is not None
                or reservation.kind is not ReservationKind.CHILD_TRANCHE
                or reservation.execution_id != view.execution_id
                or reservation.assignment_id is None
                or reservation.subject_ref != reservation.assignment_id
            ):
                return None
            results = tuple(
                item
                for item in view.child_results
                if item.assignment_id == reservation.assignment_id
            )
            if len(results) != 1:
                return None
            result = results[0]
            if (
                result.task_execution_id != view.execution_id
                or result.child_identity != reservation.consumer.identity
                or result.parent_main_agent != reservation.reserved_by.identity.as_ref()
                or result.resource_state is not ChildResourceState.RELEASED
            ):
                return None
            expected_receipt = _stable_ref(
                "b08-usage",
                view.execution_id,
                reservation.assignment_id,
            )
            if usage_receipt_ref != expected_receipt:
                return None
            expected_usage, logical_products_sha256 = _child_result_usage(self.task_store, result)
            if result.outcome_unknown:
                expected_disposition = SettlementDisposition.OUTCOME_UNKNOWN
                expected_responsibility = next(
                    iter(result.responsibility_receipt_refs),
                    None,
                )
            else:
                expected_responsibility = (
                    next(iter(result.responsibility_receipt_refs), None)
                    if expected_usage.unknown_dimensions() else None
                )
                if result.terminal_disposition is ChildWorkDisposition.COMPLETED:
                    expected_disposition = SettlementDisposition.SUCCEEDED
                elif result.terminal_disposition is ChildWorkDisposition.CANCELLED:
                    expected_disposition = (
                        SettlementDisposition.CANCELLED
                        if dispatch is not None
                        else SettlementDisposition.CANCELLED_NOT_EXECUTED
                    )
                else:
                    expected_disposition = (
                        SettlementDisposition.FAILED
                        if dispatch is not None
                        else SettlementDisposition.FAILED_NOT_EXECUTED
                    )
            if (
                cumulative_usage != expected_usage
                or (
                    disposition is not None
                    and disposition is not expected_disposition
                )
                or (
                    disposition is None
                    and responsibility_receipt_ref is not None
                )
                or (
                    disposition is not None
                    and responsibility_receipt_ref != expected_responsibility
                )
            ):
                return None
            if dispatch is not None and (
                dispatch.reservation_id != reservation.reservation_id
                or dispatch.effect_authorization_receipt_ref is None
            ):
                return None
            binding_sha256 = canonical_sha256(
                {
                    "reservation_id": reservation.reservation_id,
                    "reservation_sha256": reservation.reservation_sha256,
                    "usage_receipt_ref": usage_receipt_ref,
                    "cumulative_usage": cumulative_usage.model_dump(mode="json"),
                    "child_result_record_id": result.child_result_record_id,
                    "child_result_sha256": canonical_sha256(result),
                }
            )
            provenance_values = {
                "authority": self.verifier_ref,
                "child_result_record_id": result.child_result_record_id,
                "usage_receipt_ref": usage_receipt_ref,
            }
            if logical_products_sha256 is not None:
                provenance_values.update(
                    method_ref=result.measurement_method_ref,
                    logical_products_sha256=logical_products_sha256,
                )
            provenance_sha256 = canonical_sha256(provenance_values)
            values = {
                "schema_version": "1.0",
                "verifier_ref": self.verifier_ref,
                "binding_sha256": binding_sha256,
                "execution_id": view.execution_id,
                "generation": view.generation,
                "reservation_id": reservation.reservation_id,
                "reservation_sha256": reservation.reservation_sha256,
                "dispatch_ref": None if dispatch is None else dispatch.dispatch_ref,
                "dispatch_sha256": (
                    None if dispatch is None else dispatch.dispatch_sha256
                ),
                "effect_receipt_ref": (
                    None
                    if dispatch is None
                    else dispatch.effect_authorization_receipt_ref
                ),
                "attempt_ref": reservation.subject_ref,
                "result_ref": result.child_result_record_id,
                "result_sha256": canonical_sha256(result),
                "cumulative_usage_sha256": canonical_sha256(cumulative_usage),
                "measurement_provenance_sha256": provenance_sha256,
                "no_execution_evidence_ref": (
                    _stable_ref(
                        "b08-no-execution",
                        view.execution_id,
                        reservation.assignment_id,
                    )
                    if dispatch is None
                    else None
                ),
                "responsibility_receipt_ref": (
                    responsibility_receipt_ref
                    if disposition is not None
                    else None
                ),
            }
            return create_with_digests(
                UsageMeasurementBindingVerification, digest_fields=("verification_sha256",),
                **values,
            )
        except (AttributeError, KeyError, RuntimeError, TypeError, ValueError):
            return None


def _budget_limits(vector: BudgetVector) -> BudgetLimitVector:
    values = {
        field: getattr(vector, field) for field in FRAMEWORK_BUDGET_DIMENSIONS
    }
    values.update(main_lease_ms=0, ui_projection_bytes=0)
    return BudgetLimitVector(**values)


def _contract_budget(vector: BudgetLimitVector) -> BudgetVector:
    return BudgetVector(
        **{
            field: getattr(vector, field)
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )


def _measured_budget(vector: BudgetVector) -> MeasuredBudgetVector:
    values = {
        field: getattr(vector, field) for field in FRAMEWORK_BUDGET_DIMENSIONS
    }
    values.update(main_lease_ms=0, ui_projection_bytes=0)
    return MeasuredBudgetVector.from_framework_usage(**values)


class B06ChildTranchePort:
    """Typed B06 adapter reserved for a future unique B08 composition root."""

    def __init__(
        self,
        *,
        governor: BudgetGovernor,
        lifecycle: LifecycleController,
        closure_verifier: B08ChildClosureVerifier,
        clock: Callable[[], int] | None = None,
    ) -> None:
        self.governor = governor
        self.lifecycle = lifecycle
        self.closure_verifier = closure_verifier
        self.clock = clock or (lambda: time.time_ns() // 1_000_000)

    def _progress_assessment_ref(
        self,
        *,
        execution_id: str,
        assignment_id: str,
    ) -> str | None:
        candidate_refs = tuple(
            item.request.allocation.candidate_ref
            for item in (
                _decode(ChildSpawnIntent, event.payload)
                for transaction in self.closure_verifier.task_store.read_transactions(
                    execution_id
                )
                for event in transaction.events
                if event.event_type == SPAWN_INTENT_EVENT
            )
            if item.request.assignment_id == assignment_id
        )
        if len(candidate_refs) != 1:
            return None
        assessment = self.governor.assessment_for_step(
            execution_id,
            candidate_refs[0],
        )
        return None if assessment is None else assessment.assessment_id

    def reserve(
        self,
        *,
        parent_main: AgentExecutionOwner,
        child: AgentExecutionOwner,
        assignment_id: str,
        requested: BudgetVector,
        idempotency_key: str,
        reserved_at_unix_ms: int,
    ) -> ChildBudgetReservation:
        del reserved_at_unix_ms
        view = self.lifecycle.read_lifecycle_view(parent_main.task_execution_id)
        reservation = self.governor.reserve_child_tranche(
            ChildTrancheRequest(
                binding=binding_from_view(view),
                parent_main=parent_main,
                child=child,
                assignment_id=assignment_id,
                requested=_budget_limits(requested),
                caller_idempotency_key=idempotency_key,
            )
        )
        return ChildBudgetReservation(
            task_execution_id=parent_main.task_execution_id,
            assignment_id=assignment_id,
            reservation_id=reservation.reservation_id,
            reservation_sha256=reservation.reservation_sha256,
            granted=_contract_budget(reservation.reserved),
            reserved_at_unix_ms=reservation.created_at_unix_ms,
        )

    def reservation_for_assignment(
        self,
        *,
        parent_main: AgentExecutionOwner,
        child: AgentExecutionOwner,
        assignment_id: str,
    ) -> ChildBudgetReservation | None:
        state = self.governor.read_state(parent_main.task_execution_id)
        matches = tuple(
            item.reservation
            for item in state.reservations
            if item.reservation.assignment_id == assignment_id
        )
        if len(matches) > 1:
            raise ChildSagaConflictError("B06 Child tranche truth is ambiguous")
        if not matches:
            return None
        reservation = matches[0]
        if (
            reservation.kind is not ReservationKind.CHILD_TRANCHE
            or reservation.reserved_by != parent_main
            or reservation.consumer != child
        ):
            return None
        return ChildBudgetReservation(
            task_execution_id=parent_main.task_execution_id,
            assignment_id=assignment_id,
            reservation_id=reservation.reservation_id,
            reservation_sha256=reservation.reservation_sha256,
            granted=_contract_budget(reservation.reserved),
            reserved_at_unix_ms=reservation.created_at_unix_ms,
        )

    def reservation_failure_for_assignment(
        self,
        *,
        parent_main: AgentExecutionOwner,
        child: AgentExecutionOwner,
        assignment_id: str,
        requested: BudgetVector,
        idempotency_key: str,
    ) -> ChildBudgetReservationFailure | None:
        failure = self.governor.child_tranche_reservation_failure(
            execution_id=parent_main.task_execution_id,
            parent_main=parent_main,
            child=child,
            assignment_id=assignment_id,
            requested=_budget_limits(requested),
            idempotency_key=idempotency_key,
        )
        return None if failure is None else self._failure_contract(failure)

    def verify_reservation_failure(
        self,
        *,
        failure: ChildBudgetReservationFailure,
        parent_main: AgentExecutionOwner,
        child: AgentExecutionOwner,
        assignment_id: str,
        requested: BudgetVector,
        idempotency_key: str,
    ) -> bool:
        try:
            durable = self.governor.child_tranche_reservation_failure(
                execution_id=parent_main.task_execution_id,
                parent_main=parent_main,
                child=child,
                assignment_id=assignment_id,
                requested=_budget_limits(requested),
                idempotency_key=idempotency_key,
            )
        except (RuntimeError, ValueError):
            return False
        return bool(
            durable is not None
            and failure == self._failure_contract(durable)
        )

    @staticmethod
    def _failure_contract(
        failure: ChildTrancheReservationFailureRecord,
    ) -> ChildBudgetReservationFailure:
        request = failure.request
        return ChildBudgetReservationFailure(
            task_execution_id=request.binding.execution_id,
            assignment_id=request.assignment_id,
            parent_main=request.parent_main,
            child=request.child,
            requested=_contract_budget(request.requested),
            reservation_idempotency_key=request.caller_idempotency_key,
            failure_receipt_ref=failure.failure_ref,
            source_head=ChildDurableSourceHead(
                sequence=failure.source_budget_revision_before,
                head_sha256=failure.source_budget_head_sha256_before,
            ),
            failed_at_unix_ms=failure.failed_at_unix_ms,
        )

    def source_head(
        self,
        *,
        task_execution_id: str,
    ) -> ChildDurableSourceHead:
        state = self.governor.read_state(task_execution_id)
        return ChildDurableSourceHead(
            sequence=state.aggregate_revision,
            head_sha256=state.head_event_sha256 or "0" * 64,
        )

    def record_dispatch(
        self,
        *,
        reservation: ChildBudgetReservation,
        runtime_lease: ChildRuntimeLease,
        idempotency_key: str,
    ) -> ChildDispatchReceipt:
        execution_id = reservation.task_execution_id
        if runtime_lease.task_execution_id != execution_id:
            raise ChildSagaConflictError("Child dispatch runtime belongs to another task")
        state = self.governor.read_state(execution_id)
        snapshot = state.reservation(reservation.reservation_id)
        if snapshot is None:
            raise ChildSagaConflictError("B06 Child tranche disappeared before dispatch")
        if snapshot.dispatch is not None:
            return ChildDispatchReceipt(
                task_execution_id=execution_id,
                assignment_id=reservation.assignment_id,
                reservation_id=reservation.reservation_id,
                dispatch_receipt_ref=(
                    snapshot.dispatch.effect_authorization_receipt_ref
                ),
                dispatched_at_unix_ms=snapshot.dispatch.dispatched_at_unix_ms,
            )
        view = self.lifecycle.read_lifecycle_view(execution_id)
        dispatch = self.governor.record_dispatch(
            DispatchAccountingRequest(
                binding=binding_from_view(view),
                reservation_id=reservation.reservation_id,
                effect_authorization_receipt_ref=runtime_lease.launch_receipt_ref,
                caller_idempotency_key=idempotency_key,
            )
        )
        return ChildDispatchReceipt(
            task_execution_id=execution_id,
            assignment_id=reservation.assignment_id,
            reservation_id=reservation.reservation_id,
            dispatch_receipt_ref=dispatch.effect_authorization_receipt_ref,
            dispatched_at_unix_ms=dispatch.dispatched_at_unix_ms,
        )

    def verify_dispatch(
        self,
        *,
        reservation: ChildBudgetReservation,
        runtime_lease: ChildRuntimeLease,
        receipt: ChildDispatchReceipt,
    ) -> bool:
        state = self.governor.read_state(reservation.task_execution_id)
        snapshot = state.reservation(reservation.reservation_id)
        return bool(
            snapshot is not None
            and snapshot.reservation.assignment_id == reservation.assignment_id
            and snapshot.reservation.reservation_sha256
            == reservation.reservation_sha256
            and snapshot.dispatch is not None
            and receipt
            == ChildDispatchReceipt(
                task_execution_id=reservation.task_execution_id,
                assignment_id=reservation.assignment_id,
                reservation_id=reservation.reservation_id,
                dispatch_receipt_ref=(
                    snapshot.dispatch.effect_authorization_receipt_ref
                ),
                dispatched_at_unix_ms=snapshot.dispatch.dispatched_at_unix_ms,
            )
            and receipt.dispatch_receipt_ref == runtime_lease.launch_receipt_ref
        )

    def compensate_unpublished(
        self,
        *,
        parent_main: AgentExecutionOwner,
        child: AgentExecutionOwner,
        assignment_id: str,
        reservation: ChildBudgetReservation | None,
        reservation_idempotency_key: str,
        compensation_intent_ref: str,
        reason: str,
        idempotency_key: str,
        compensated_at_unix_ms: int,
    ) -> ChildBudgetCompensation:
        execution_id = parent_main.task_execution_id

        def current_match():
            state = self.governor.read_state(execution_id)
            matches = tuple(
                item
                for item in state.reservations
                if item.reservation.assignment_id == assignment_id
            )
            if len(matches) > 1:
                raise ChildSagaConflictError(
                    "B06 unpublished Child tranche is ambiguous"
                )
            return state, (matches[0] if matches else None)

        state, snapshot = current_match()
        if snapshot is None:
            failures = tuple(
                item
                for item in state.child_tranche_reservation_failures
                if item.request.assignment_id == assignment_id
            )
            if len(failures) != 1:
                raise ChildUnpublishedBudgetCompensationError(
                    "absence of a B06 reservation is not zero-liability evidence"
                )
            failure = failures[0]
            failed_request = failure.request
            if (
                failed_request.parent_main != parent_main
                or failed_request.child != child
                or failed_request.caller_idempotency_key
                != reservation_idempotency_key
            ):
                raise ChildSagaConflictError(
                    "B06 failed reserve fact belongs to another Child request"
                )
            return ChildBudgetCompensation(
                task_execution_id=execution_id,
                assignment_id=assignment_id,
                reservation_id=None,
                reservation_sha256=None,
                disposition=ChildBudgetCompensationDisposition.NOT_RESERVED,
                compensation_receipt_ref=failure.failure_ref,
                budget_state_sha256=canonical_sha256(state),
                budget_state_revision=state.aggregate_revision,
                budget_closed=True,
                compensated_at_unix_ms=failure.failed_at_unix_ms,
            )
        durable_reservation = snapshot.reservation
        if (
            durable_reservation.consumer != child
            or durable_reservation.reserved_by != parent_main
            or durable_reservation.assignment_id != assignment_id
            or (
                reservation is not None
                and (
                    reservation.reservation_id
                    != durable_reservation.reservation_id
                    or reservation.reservation_sha256
                    != durable_reservation.reservation_sha256
                )
            )
        ):
            raise ChildSagaConflictError(
                "B06 unpublished Child tranche binds another owner or reservation"
            )

        def as_compensation(current_state, current_snapshot):
            record = current_snapshot.unpublished_child_compensation
            if record is None:
                return None
            return ChildBudgetCompensation(
                task_execution_id=execution_id,
                assignment_id=assignment_id,
                reservation_id=durable_reservation.reservation_id,
                reservation_sha256=durable_reservation.reservation_sha256,
                disposition=ChildBudgetCompensationDisposition.COMPENSATED,
                compensation_receipt_ref=record.compensation_ref,
                budget_state_sha256=canonical_sha256(current_state),
                budget_state_revision=current_state.aggregate_revision,
                budget_closed=True,
                compensated_at_unix_ms=record.compensated_at_unix_ms,
            )

        existing = as_compensation(state, snapshot)
        if existing is not None:
            return existing
        view = self.lifecycle.read_lifecycle_view(execution_id)
        request = UnpublishedChildTrancheCompensationRequest(
            binding=binding_from_view(view),
            assignment_id=assignment_id,
            reservation_id=durable_reservation.reservation_id,
            compensation_intent_ref=compensation_intent_ref,
            reason=reason,
            caller_idempotency_key=idempotency_key,
        )
        try:
            self.governor.compensate_unpublished_child_tranche(request)
        except Exception:
            recovered_state, recovered_snapshot = current_match()
            if recovered_snapshot is None:
                raise
            recovered = as_compensation(
                recovered_state,
                recovered_snapshot,
            )
            if recovered is None:
                raise
            return recovered
        closed_state, closed_snapshot = current_match()
        assert closed_snapshot is not None
        closed = as_compensation(closed_state, closed_snapshot)
        if closed is None:
            raise ChildSagaConflictError(
                "B06 unpublished Child compensation did not become durable"
            )
        return closed

    def verify_compensation(
        self,
        *,
        compensation: ChildBudgetCompensation,
        reservation: ChildBudgetReservation | None,
        assignment_id: str,
    ) -> bool:
        state = self.governor.read_state(compensation.task_execution_id)
        matches = tuple(
            item
            for item in state.reservations
            if item.reservation.assignment_id == assignment_id
        )
        if reservation is None:
            failures = tuple(
                item
                for item in state.child_tranche_reservation_failures
                if item.request.assignment_id == assignment_id
            )
            return bool(
                not matches
                and len(failures) == 1
                and compensation.disposition
                is ChildBudgetCompensationDisposition.NOT_RESERVED
                and compensation.reservation_id is None
                and compensation.compensation_receipt_ref
                == failures[0].failure_ref
                and compensation.budget_state_revision == state.aggregate_revision
                and compensation.budget_state_sha256 == canonical_sha256(state)
                and compensation.compensated_at_unix_ms
                == failures[0].failed_at_unix_ms
            )
        if len(matches) != 1:
            return False
        snapshot = matches[0]
        record = snapshot.unpublished_child_compensation
        return bool(
            record is not None
            and snapshot.reservation.reservation_id == reservation.reservation_id
            and snapshot.reservation.reservation_sha256
            == reservation.reservation_sha256
            and compensation.disposition
            is ChildBudgetCompensationDisposition.COMPENSATED
            and compensation.reservation_id == reservation.reservation_id
            and compensation.reservation_sha256 == reservation.reservation_sha256
            and compensation.compensation_receipt_ref == record.compensation_ref
            and compensation.budget_state_revision == state.aggregate_revision
            and compensation.budget_state_sha256 == canonical_sha256(state)
            and compensation.compensated_at_unix_ms
            == record.compensated_at_unix_ms
        )

    def close(
        self,
        *,
        reservation: ChildBudgetReservation,
        report: ChildCompletionReport,
        child_result_record_id: str,
        child_result_sha256: str,
        cleanup: ChildRuntimeCleanupReceipt,
        idempotency_key: str,
    ) -> ChildBudgetClosure:
        if (
            reservation.task_execution_id != report.task_execution_id
            or cleanup.task_execution_id != report.task_execution_id
            or cleanup.assignment_id != report.assignment_id
            or cleanup.generation != report.runtime_generation
            or cleanup.session_id != report.runtime_session_id
            or not cleanup.runtime_absent
        ):
            raise ChildRuntimeEvidenceError(
                "B06 Child closure requires exact absent-runtime cleanup"
            )
        view = self.lifecycle.read_lifecycle_view(report.task_execution_id)
        state = self.governor.read_state(report.task_execution_id)
        snapshot = state.reservation(reservation.reservation_id)
        if snapshot is None:
            raise ChildSagaConflictError("B06 Child tranche disappeared")
        if snapshot.settlement is not None:
            settlement = snapshot.settlement
            return ChildBudgetClosure(
                task_execution_id=report.task_execution_id,
                assignment_id=reservation.assignment_id,
                reservation_id=reservation.reservation_id,
                settlement_ref=settlement.settlement_ref,
                cleanup_receipt_refs=(cleanup.cleanup_receipt_ref,),
                outcome_unknown=(
                    settlement.terminal_state
                    is ReservationTerminalState.UNKNOWN_LIABILITY
                ),
                responsibility_receipt_ref=settlement.responsibility_receipt_ref,
                closed_at_unix_ms=settlement.settled_at_unix_ms,
            )
        evidence_values = {
            "schema_version": "1.0",
            "execution_id": report.task_execution_id,
            "assignment_id": reservation.assignment_id,
            "reservation_id": reservation.reservation_id,
            "child_result_record_ref": child_result_record_id,
            "child_result_sha256": child_result_sha256,
            "resource_released_receipt_ref": cleanup.cleanup_receipt_ref,
            "cleanup_receipt_refs": (cleanup.cleanup_receipt_ref,),
        }
        evidence = ChildTerminalEvidence(
            **evidence_values,
            evidence_sha256=canonical_sha256(
                {
                    **evidence_values,
                    "cleanup_receipt_refs": [cleanup.cleanup_receipt_ref],
                }
            ),
        )
        verification = self.closure_verifier.verify_child_closure(
            evidence=evidence,
            reservation=snapshot.reservation,
            view=view,
        )
        if verification is None:
            raise ChildSagaConflictError("B08 Child closure evidence was rejected")
        result = next((item for item in view.child_results
                       if item.child_result_record_id == child_result_record_id), None)
        if result is None or canonical_sha256(result) != child_result_sha256:
            raise ChildSagaConflictError("Child settlement lacks its exact durable result")
        usage, _ = _child_result_usage(self.lifecycle.task_store, result)
        execution_unknown = report.outcome_unknown or not cleanup.outcome_known
        unknown = execution_unknown or bool(usage.unknown_dimensions())
        responsibility_ref = next(
            iter(result.responsibility_receipt_refs),
            cleanup.responsibility_receipt_ref,
        )
        if unknown and responsibility_ref is None:
            raise ChildSagaConflictError("unknown Child settlement lacks responsibility")
        if snapshot.dispatch is None and report.runtime_generation > 0:
            raise ChildSagaConflictError(
                "executed Child cannot settle as not-executed without dispatch reconciliation"
            )
        if snapshot.dispatch is None:
            disposition = (
                SettlementDisposition.CANCELLED_NOT_EXECUTED
                if report.terminal_disposition is ChildWorkDisposition.CANCELLED
                else SettlementDisposition.FAILED_NOT_EXECUTED
            )
        elif execution_unknown:
            disposition = SettlementDisposition.OUTCOME_UNKNOWN
        elif report.terminal_disposition is ChildWorkDisposition.COMPLETED:
            disposition = SettlementDisposition.SUCCEEDED
        elif report.terminal_disposition is ChildWorkDisposition.CANCELLED:
            disposition = SettlementDisposition.CANCELLED
        else:
            disposition = SettlementDisposition.FAILED
        progress_ref = None
        if disposition in {
            SettlementDisposition.CANCELLED_NOT_EXECUTED,
            SettlementDisposition.FAILED_NOT_EXECUTED,
            SettlementDisposition.OUTCOME_UNKNOWN,
        }:
            progress_ref = self._progress_assessment_ref(
                execution_id=report.task_execution_id,
                assignment_id=reservation.assignment_id,
            )
            if (
                progress_ref is None
                and disposition is not SettlementDisposition.OUTCOME_UNKNOWN
                and report.completion_source
                is not ChildCompletionSource.LAUNCH_ABORTED
            ):
                raise ChildSagaConflictError("Child progress evidence is not durable")
        settlement = self.governor.settle_child_tranche(
            ChildSettlementRequest(
                settlement=SettlementRequest(
                    binding=binding_from_view(view),
                    reservation_id=reservation.reservation_id,
                    settlement_ref=_stable_ref(
                        "b08-settlement",
                        report.task_execution_id,
                        reservation.assignment_id,
                    ),
                    disposition=disposition,
                    cumulative_usage=usage,
                    usage_receipt_ref=_stable_ref(
                        "b08-usage",
                        report.task_execution_id,
                        reservation.assignment_id,
                    ),
                    responsibility_receipt_ref=(
                        responsibility_ref if unknown else None
                    ),
                    progress_assessment_ref=progress_ref,
                    caller_idempotency_key=idempotency_key,
                ),
                evidence=evidence,
                verification=verification,
            )
        )
        return ChildBudgetClosure(
            task_execution_id=report.task_execution_id,
            assignment_id=reservation.assignment_id,
            reservation_id=reservation.reservation_id,
            settlement_ref=settlement.settlement_ref,
            cleanup_receipt_refs=(cleanup.cleanup_receipt_ref,),
            outcome_unknown=(
                settlement.terminal_state
                is ReservationTerminalState.UNKNOWN_LIABILITY
            ),
            responsibility_receipt_ref=settlement.responsibility_receipt_ref,
            closed_at_unix_ms=settlement.settled_at_unix_ms,
        )

    def is_closed(self, *, task_execution_id: str, assignment_id: str) -> bool:
        state = self.governor.read_state(task_execution_id)
        matches = tuple(
            item
            for item in state.reservations
            if item.reservation.assignment_id == assignment_id
        )
        return bool(
            len(matches) == 1
            and matches[0].terminal_state is not ReservationTerminalState.ACTIVE
        )

    def verify_closure(
        self,
        *,
        closure: ChildBudgetClosure,
        reservation: ChildBudgetReservation,
        report: ChildCompletionReport,
        result: ChildResultRecord,
        cleanup: ChildRuntimeCleanupReceipt,
    ) -> bool:
        view = self.lifecycle.read_lifecycle_view(closure.task_execution_id)
        state = self.governor.read_state(closure.task_execution_id)
        snapshot = state.reservation(reservation.reservation_id)
        if snapshot is None or snapshot.settlement is None:
            return False
        evidence_values = {
            "schema_version": "1.0",
            "execution_id": closure.task_execution_id,
            "assignment_id": closure.assignment_id,
            "reservation_id": closure.reservation_id,
            "child_result_record_ref": result.child_result_record_id,
            "child_result_sha256": canonical_sha256(result),
            "resource_released_receipt_ref": cleanup.cleanup_receipt_ref,
            "cleanup_receipt_refs": (cleanup.cleanup_receipt_ref,),
        }
        evidence = ChildTerminalEvidence(
            **evidence_values,
            evidence_sha256=canonical_sha256(
                {**evidence_values, "cleanup_receipt_refs": [cleanup.cleanup_receipt_ref]}
            ),
        )
        verification = self.closure_verifier.verify_child_closure(
            evidence=evidence,
            reservation=snapshot.reservation,
            view=view,
        )
        settlement = snapshot.settlement
        expected = ChildBudgetClosure(
            task_execution_id=closure.task_execution_id,
            assignment_id=reservation.assignment_id,
            reservation_id=reservation.reservation_id,
            settlement_ref=settlement.settlement_ref,
            cleanup_receipt_refs=(cleanup.cleanup_receipt_ref,),
            outcome_unknown=(
                settlement.terminal_state
                is ReservationTerminalState.UNKNOWN_LIABILITY
            ),
            responsibility_receipt_ref=settlement.responsibility_receipt_ref,
            closed_at_unix_ms=settlement.settled_at_unix_ms,
        )
        return bool(
            verification is not None
            and report.report_sha256
            == self._report_sha_for_assignment(
                closure.task_execution_id,
                closure.assignment_id,
            )
            and closure == expected
        )

    def _report_sha_for_assignment(
        self,
        execution_id: str,
        assignment_id: str,
    ) -> str | None:
        matches = tuple(
            _decode(ChildResultIntent, event.payload).report_sha256
            for event in self.lifecycle.read_domain_events(execution_id).events
            if event.event_type == RESULT_INTENT_EVENT
            and event.payload.get("report", {}).get("assignment_id") == assignment_id
        )
        return matches[0] if len(matches) == 1 else None

    def verify_fuse(
        self,
        *,
        task_execution_id: str,
        fuse: FuseRecord,
    ) -> bool:
        state = self.governor.read_state(task_execution_id)
        return state.fuse == fuse


__all__ = [
    "B06ChildTranchePort",
    "B08BarrierVerifier",
    "B08ChildClosureVerifier",
    "B08ChildUsageMeasurementVerifier",
    "B08DispatchBindingVerifier",
    "B08DomainVerifier",
    "B08UnpublishedChildTrancheVerifier",
    "BUDGET_CLOSED_EVENT",
    "BUDGET_RESERVED_EVENT",
    "ChildAuthorizationError",
    "ChildCapacityError",
    "ChildDelegationDisabledError",
    "ChildDelegationController",
    "ChildNotFoundError",
    "ChildSagaConflictError",
    "ChildRuntimeEvidenceError",
    "ChildSpawnTerminatedError",
    "ChildUnpublishedBudgetCompensationError",
    "DISPATCH_RECORDED_EVENT",
    "IDENTITY_RESERVED_EVENT",
    "RESULT_INTENT_EVENT",
    "RUNTIME_CLEANED_EVENT",
    "RUNTIME_LAUNCHED_EVENT",
    "RUNTIME_LAUNCH_ABORTED_EVENT",
    "SPAWN_INTENT_EVENT",
    "SPAWN_ABORTED_EVENT",
    "SPAWN_COMPENSATED_EVENT",
    "SPAWN_COMPENSATION_INTENT_EVENT",
    "SPAWN_PREPARED_EVENT",
    "SPAWN_SLOT_RELEASED_EVENT",
    "child_barrier_open_refs",
]
