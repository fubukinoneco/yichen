from __future__ import annotations

import time
from collections.abc import Callable, Iterable, Mapping
from dataclasses import dataclass
from typing import Protocol

from .budget import (
    B06ControllerEventBasis,
    B06EventCodec,
    BudgetLedgerState,
    BudgetLedgerProjector,
    ContinuationDecisionEventData,
    FuseActivatedEventData,
    FuseTriggerKind,
    ReservationKind,
    ReservationTerminalState,
    RootOpenedEventData,
    b06_event_registry,
    framework_budget_projection_from_state,
    _read_budget_projection,
)
from .contracts import (
    AgentSessionState,
    ArtifactRef,
    BudgetVector,
    ChildContributionSummary,
    ChildResourceState,
    ChildWorkDisposition,
    CleanupTarget,
    CleanupTargetKind,
    FinalLedgerErrorSummary,
    FinalLedgerRecord,
    FinalMainAgentSnapshot,
    FrameworkBudgetProjection,
    FrameworkBudgetVector,
    FrameworkRemainingBudgetVector,
    ProvenanceRef,
    TaskLifecycleState,
    TerminalDisposition,
    ToolExecutionDisposition,
    ToolEffectSummary,
    canonical_json_bytes,
    canonical_sha256,
)
from .lifecycle import (
    ControllerTerminalClosure,
    DomainEventView,
    FinalizationBlockedError,
    LifecycleController,
    LifecycleView,
)
from .identity_contracts import NameLeaseState
from .finalization_barriers import cancelled_tool_intent_is_settled
from .main_agent import (
    FINALIZATION_READY_EVENT,
    TERMINAL_PROPOSED_EVENT,
    FinalizationReadyEventData,
    TerminalProposedEventData,
    b05_event_registry,
)
from .measurements import FRAMEWORK_BUDGET_DIMENSIONS, BudgetMeasurement
from .planning import B05EventCodec, PlanCommittedEventData, latest_plan_revision
from .steps import (
    CursorKind,
    StepClosedEventData,
    StepCursorEventData,
    open_prepared_steps,
)
from .store.final_records import (
    FinalLedgerCandidate,
    FinalLedgerConflictError,
    FinalLedgerStore,
)
from .store.identity_allocator import IdentityAllocator
from .store.store import TaskExecutionStore
from .tool_artifacts import (
    attachment_delivery_evidence_payload,
    canonical_tool_attachment_lineage,
    unique_tool_artifact_refs,
)
from .timing_diagnostics import record_release_probe, record_timeline_event
from .tools.execution_gateway import (
    B03DurableToolAttemptLedger,
    GatewayAttemptPhase,
)
from .tools.tool_attempt_records import NoExecutionEvidenceKind
from .tools.web import (
    WEB_ATTEMPT_SNAPSHOT_EVENT,
    WEB_OPEN_DESCRIPTOR_REF,
    WEB_SEARCH_DESCRIPTOR_REF,
    WebToolAttemptPhase,
    WebToolAttemptRecord,
    _B12WebToolAttemptFact,
    _apply_b12_web_attempt_fact,
    _parse_b12_web_attempt_fact,
)


_WEB_DESCRIPTOR_REFS = frozenset(
    {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}
)


class FinalizationError(RuntimeError):
    code = "llm.workbench.v2.finalization_error"


class FinalizationFactsError(FinalizationError):
    code = "llm.workbench.v2.finalization_facts_invalid"


def _final_tool_artifacts(*, task_store, attempt, budget_state):
    pair = attempt.call_result_pair
    result = pair.projected_result.result
    delivery = attempt.attachment_delivery
    if delivery is None:
        return result.artifacts, result.provenance
    refs, provenance = canonical_tool_attachment_lineage(
        pair.projected_result.artifact_bundle.descriptor, delivery.readbacks(),
    )
    artifacts = unique_tool_artifact_refs((*result.artifacts, *refs, *delivery.artifact_refs()))
    for artifact in artifacts:
        task_store.read_artifact(attempt.invocation.execution_id, artifact)
    evidence = delivery.final_evidence_artifact
    if evidence is not None:
        reservations = () if budget_state is None else tuple(
            item for item in budget_state.reservations
            if item.reservation.reservation_id == attempt.reservation.reservation_id
        )
        if len(reservations) != 1:
            raise FinalizationFactsError("attachment evidence lacks its original B06 reservation")
        snapshot = reservations[0]
        reservation = snapshot.reservation
        if (
            reservation.reservation_sha256 != attempt.reservation.reservation_sha256
            or reservation.execution_id != attempt.invocation.execution_id
            or reservation.generation != attempt.invocation.generation
            or reservation.consumer != attempt.invocation.owner
            or reservation.subject_ref != attempt.invocation.attempt_ref
            or snapshot.terminal_state is not ReservationTerminalState.UNKNOWN_LIABILITY
            or pair.projected_result.lossless_measurement.artifact_bytes.value is not None
        ):
            raise FinalizationFactsError("attachment evidence escaped its unknown artifact liability")
        committed = {artifact.sha256: artifact.size_bytes for artifact in artifacts}
        pending = {item.source_sha256: item.source_size_bytes for item in delivery.commitments if item.source_sha256 not in committed}
        if sum(committed.values()) + sum(pending.values()) > reservation.reserved.artifact_bytes:
            raise FinalizationFactsError("attachment evidence exceeds its original reserved byte bound")
        expected = canonical_json_bytes(attachment_delivery_evidence_payload(attempt))
        if task_store.read_artifact(attempt.invocation.execution_id, evidence) != expected:
            raise FinalizationFactsError("attachment evidence differs from its final Attempt facts")
    return artifacts, (result.provenance[0], *provenance)


class B12WebFinalizationAuthorityPort(Protocol):
    """B12-owned writer-MAC verifier; G1 never substitutes a permissive stub."""

    canonical_data_root_sha256: str
    execution_id: str
    authority_ref: str

    def verify_snapshot_fact(self, fact: _B12WebToolAttemptFact) -> bool: ...


class ProviderFailureFinalizationPort(Protocol):
    """Narrow read-only view over the kernel-owned provider Attempt resolver."""

    data_root: object

    def read_terminal_receipt(
        self,
        *,
        prepared: object,
        cursor: object,
        allow_cancelled_intent: bool = False,
    ) -> object: ...


class _TaskStoreDomainReader:
    """Read-only domain view over the exact task store, without a second lifecycle."""

    def __init__(
        self,
        task_store: TaskExecutionStore,
        lifecycle: LifecycleController,
    ) -> None:
        if lifecycle.task_store is not task_store:
            raise FinalizationFactsError(
                "domain reader is not bound to the canonical lifecycle"
            )
        self.task_store = task_store
        self.lifecycle = lifecycle
        self.data_root = task_store.data_root

    def _project_live_value(self, execution_id, namespace, lineage, **kwargs):
        return self.task_store._project_live_value(
            execution_id, namespace, lineage, **kwargs,
        )

    def read_domain_events(
        self,
        execution_id: str,
        *,
        event_types: Iterable[str] | None = None,
    ) -> DomainEventView:
        transactions = self.task_store.read_transactions(execution_id)
        return self.lifecycle._domain_event_view_from_transactions(
            execution_id,
            transactions,
            event_types=event_types,
        )


class _BoundedDomainReader(_TaskStoreDomainReader):
    def __init__(
        self,
        task_store: TaskExecutionStore,
        lifecycle: LifecycleController,
        *,
        execution_id: str,
        source_head_sequence: int,
        source_head_transaction_sha256: str,
    ) -> None:
        super().__init__(task_store, lifecycle)
        transactions = task_store.read_transactions(execution_id)
        if len(transactions) < source_head_sequence:
            raise FinalizationFactsError("candidate source task head is missing")
        bounded = transactions[:source_head_sequence]
        head = bounded[-1]
        if (
            head.sequence != source_head_sequence
            or head.transaction_sha256 != source_head_transaction_sha256
        ):
            raise FinalizationFactsError("candidate source task head digest changed")
        self.execution_id = execution_id
        self.transactions = bounded

    def read_domain_events(
        self,
        execution_id: str,
        *,
        event_types: Iterable[str] | None = None,
    ) -> DomainEventView:
        if execution_id != self.execution_id:
            raise FinalizationFactsError("bounded reader received a foreign task")
        return self.lifecycle._domain_event_view_from_transactions(
            execution_id,
            self.transactions,
            event_types=event_types,
        )


@dataclass(frozen=True)
class _B05FinalFacts:
    state: object
    plan: object | None
    terminal: TerminalProposedEventData | None
    ready: FinalizationReadyEventData | None
    controller_closure: ControllerTerminalClosure | None
    terminal_disposition: TerminalDisposition
    terminal_reason: str
    acceptance_coverage_verified: bool
    required_evidence_committed: bool
    structured_self_review_committed: bool
    terminal_event_sha256: str
    ready_event_sha256: str
    evidence_artifacts: tuple[ArtifactRef, ...]


@dataclass(frozen=True)
class _CollectedMaterial:
    b05: _B05FinalFacts
    budget_projection: FrameworkBudgetProjection
    b06_head_sha256: str
    child_contributions: tuple[ChildContributionSummary, ...]
    unclosed_child_assignment_ids: tuple[str, ...]
    tool_effects: tuple[ToolEffectSummary, ...]
    evidence: tuple[ProvenanceRef, ...]
    artifacts: tuple[ArtifactRef, ...]
    errors: tuple[FinalLedgerErrorSummary, ...]
    b08_head_sha256: str
    b09_head_sha256: str
    b12_head_sha256: str


def _now_ms() -> int:
    return time.time_ns() // 1_000_000


def _trimmed(value: str, limit: int) -> str:
    result = value[:limit].strip()
    if not result:
        raise FinalizationFactsError("final summary text became empty")
    return result


def _add_budget_values(left: dict[str, int], vector) -> None:
    for field in FRAMEWORK_BUDGET_DIMENSIONS:
        left[field] += int(getattr(vector, field))


def _empty_framework_budget_projection(
    *,
    state_sha256: str,
    emergency_fused: bool = False,
) -> FrameworkBudgetProjection:
    zero = FrameworkBudgetVector()
    remaining = FrameworkRemainingBudgetVector(
        **{
            field: BudgetMeasurement.known(0)
            for field in FRAMEWORK_BUDGET_DIMENSIONS
        }
    )
    return FrameworkBudgetProjection(
        source="final-ledger",
        hard_envelope_sha256=state_sha256,
        total_granted=zero,
        total_consumed=zero,
        total_refunded=zero,
        remaining=remaining,
        grant_count=0,
        reservation_count=0,
        dispatch_count=0,
        settlement_count=0,
        emergency_fused=emergency_fused,
        canonical_budget_state_sha256=state_sha256,
    )


def _unique_artifacts(values: Iterable[ArtifactRef]) -> tuple[ArtifactRef, ...]:
    indexed: dict[str, ArtifactRef] = {}
    for value in values:
        existing = indexed.get(value.artifact_ref)
        if existing is not None and existing != value:
            raise FinalizationFactsError(
                "artifact ref is bound to conflicting immutable descriptors"
            )
        indexed[value.artifact_ref] = value
    return tuple(indexed[key] for key in sorted(indexed))


def _unique_provenance(
    values: Iterable[ProvenanceRef],
) -> tuple[ProvenanceRef, ...]:
    indexed: dict[str, ProvenanceRef] = {}
    for value in values:
        existing = indexed.get(value.provenance_ref)
        if existing is not None and existing != value:
            raise FinalizationFactsError(
                "provenance ref is bound to conflicting immutable evidence"
            )
        indexed[value.provenance_ref] = value
    return tuple(indexed[key] for key in sorted(indexed))


def _error_summary(
    *,
    error_ref: str,
    code: str,
    summary: str,
    retryable: bool,
    cause_ref: str | None = None,
    diagnostic_artifact: ArtifactRef | None = None,
) -> FinalLedgerErrorSummary:
    return FinalLedgerErrorSummary(
        error_ref=error_ref,
        code=code,
        sanitized_summary=_trimmed(summary, 2_048),
        retryable=retryable,
        cause_ref=cause_ref,
        diagnostic_artifact=diagnostic_artifact,
        redacted_for_final_ledger=True,
    )


class FinalizationController:
    """G1 single-writer finalization and crash recovery coordinator."""

    def __init__(
        self,
        *,
        lifecycle: LifecycleController,
        final_store: FinalLedgerStore,
        identity_allocator: IdentityAllocator,
        b12_authority: B12WebFinalizationAuthorityPort | None = None,
        provider_failure_resolver: ProviderFailureFinalizationPort | None = None,
        now_ms: Callable[[], int] | None = None,
    ) -> None:
        roots = {
            lifecycle.data_root,
            final_store.data_root,
            identity_allocator.data_root,
        }
        if len(roots) != 1:
            raise FinalizationFactsError(
                "finalization authorities use different canonical roots"
            )
        if type(lifecycle.task_store) is not TaskExecutionStore:
            raise TypeError("finalization requires the exact B03 task store")
        self.lifecycle = lifecycle
        self.task_store = lifecycle.task_store
        self.final_store = final_store
        self.identity_allocator = identity_allocator
        if (
            provider_failure_resolver is not None
            and getattr(provider_failure_resolver, "data_root", None)
            != self.task_store.data_root
        ):
            raise FinalizationFactsError(
                "provider failure resolver uses another canonical root"
            )
        self.provider_failure_resolver = provider_failure_resolver
        if b12_authority is None:
            self.b12_authority = None
        else:
            from .kernel import _unwrap_kernel_b12_finalization_authority

            self.b12_authority = _unwrap_kernel_b12_finalization_authority(
                b12_authority,
                task_store=self.task_store,
                lifecycle=lifecycle,
                final_store=final_store,
            )
        self._now_ms = now_ms or _now_ms

    def _provider_failure_artifact(
        self,
        b05: _B05FinalFacts,
    ) -> tuple[ArtifactRef | None, str | None]:
        closure = b05.controller_closure
        if closure is None or closure.reason_code != "provider.failed":
            return None, None
        resolver = self.provider_failure_resolver
        if resolver is None:
            # Compatibility-only finalizers without a provider runtime retain
            # the stable closure error, but cannot claim auxiliary evidence.
            return None, None
        prepared_steps = tuple(open_prepared_steps(b05.state))
        if len(prepared_steps) != 1:
            raise FinalizationFactsError(
                "provider failure closure lacks one open prepared Step"
            )
        prepared = prepared_steps[0]
        cursors = tuple(
            item.body.cursor
            for item in b05.state.decoded_events
            if isinstance(item.body, StepCursorEventData)
            and item.body.cursor.step_id == prepared.step.step_id
            and item.body.cursor.kind is CursorKind.PROVIDER_COMPLETED
        )
        if len(cursors) != 1:
            raise FinalizationFactsError(
                "provider failure closure lacks one known terminal cursor"
            )
        cursor = cursors[0]
        try:
            terminal = resolver.read_terminal_receipt(
                prepared=prepared,
                cursor=cursor,
                allow_cancelled_intent=True,
            )
        except Exception as exc:
            raise FinalizationFactsError(
                "provider failure closure cannot verify its terminal receipt"
            ) from exc
        failure = getattr(terminal, "failure", None)
        artifact = getattr(terminal, "result_artifact", None)
        outcome_kind = getattr(getattr(terminal, "outcome_kind", None), "value", None)
        receipt_ref = getattr(terminal, "receipt_ref", None)
        if (
            outcome_kind != "failed"
            or failure is None
            or artifact is None
            or not isinstance(artifact, ArtifactRef)
            or receipt_ref != cursor.receipt_ref
            or artifact.sha256 != cursor.result_sha256
        ):
            raise FinalizationFactsError(
                "provider failure closure resolved a foreign terminal result"
            )
        # The resolver has already re-read and validated the canonical failure
        # envelope. FinalLedgerStore promotes this exact ref before live cleanup.
        return artifact, receipt_ref

    def _read_b05(self, reader, view: LifecycleView) -> _B05FinalFacts:
        state = B05EventCodec(b05_event_registry()).read_fold(
            reader,
            view.execution_id,
        )
        plans = tuple(
            item.body.plan
            for item in state.decoded_events
            if isinstance(item.body, PlanCommittedEventData)
        )
        closure = view.controller_terminal_closure
        if closure is not None:
            open_step_ids = tuple(
                item.step.step_id for item in open_prepared_steps(state)
            )
            if closure.open_step_ids != open_step_ids:
                raise FinalizationBlockedError(
                    "controller closure open Step snapshot is not canonical"
                )
            plan = plans[-1] if plans else None
            if closure.plan_revision_id is None:
                if plan is not None:
                    raise FinalizationBlockedError(
                        "controller closure omitted an existing durable plan"
                    )
            elif (
                plan is None
                or closure.plan_revision_id != plan.plan_revision_id
                or closure.plan_sha256 != canonical_sha256(plan)
                or view.task_execution.current_plan_revision_id
                != plan.plan_revision_id
            ):
                raise FinalizationBlockedError(
                    "controller closure plan snapshot is not canonical"
                )
            closed_steps = tuple(
                item
                for item in state.decoded_events
                if isinstance(item.body, StepClosedEventData)
            )
            artifacts = [
                artifact
                for item in closed_steps
                for artifact in (*item.record.artifact_refs, *item.body.evidence_refs)
            ]
            return _B05FinalFacts(
                state=state,
                plan=plan,
                terminal=None,
                ready=None,
                controller_closure=closure,
                terminal_disposition=closure.disposition,
                terminal_reason=closure.reason,
                acceptance_coverage_verified=False,
                required_evidence_committed=bool(artifacts),
                structured_self_review_committed=False,
                terminal_event_sha256=closure.closure_sha256,
                ready_event_sha256=closure.closure_sha256,
                evidence_artifacts=_unique_artifacts(artifacts),
            )

        if state.generation != view.generation:
            raise FinalizationBlockedError(
                "B05 finalization facts use another Task generation"
            )
        plan = latest_plan_revision(state)
        if (
            plan.plan_revision_id != view.task_execution.current_plan_revision_id
            or plan.generation_fence != view.generation
        ):
            raise FinalizationBlockedError(
                "B05 final plan is not the canonical Task plan"
            )
        terminal_events = tuple(
            item
            for item in state.decoded_events
            if item.record.event_type == TERMINAL_PROPOSED_EVENT
            and isinstance(item.body, TerminalProposedEventData)
            and item.body.generation == view.generation
        )
        ready_events = tuple(
            item
            for item in state.decoded_events
            if item.record.event_type == FINALIZATION_READY_EVENT
            and isinstance(item.body, FinalizationReadyEventData)
            and item.body.generation == view.generation
        )
        if not terminal_events or len(ready_events) != 1:
            raise FinalizationBlockedError(
                "B05 lacks one durable current-generation FINALIZATION_READY fact"
            )
        ready_item = ready_events[0]
        ready = ready_item.body
        matching_terminal = tuple(
            item
            for item in terminal_events
            if item.body.proposal_sha256 == ready.terminal_proposal_sha256
        )
        if len(matching_terminal) != 1:
            raise FinalizationBlockedError(
                "B05 FINALIZATION_READY has no unique terminal proposal"
            )
        terminal_item = matching_terminal[0]
        terminal = terminal_item.body
        barrier_sha256 = canonical_sha256(
            [item.model_dump(mode="json") for item in view.barrier_evidence]
        )
        if (
            ready.plan_revision_id != plan.plan_revision_id
            or ready.plan_sha256 != canonical_sha256(plan)
            or ready.generation != view.generation
            or ready.b04_barrier_evidence_sha256 != barrier_sha256
            or terminal.plan_revision_id != plan.plan_revision_id
            or terminal.plan_sha256 != ready.plan_sha256
            or terminal.generation != view.generation
            or terminal.lineage_verification.execution_id != view.execution_id
            or terminal.lineage_verification.generation != view.generation
            or terminal.terminal_policy_verification.execution_id
            != view.execution_id
            or terminal.lineage_verification_sha256
            != ready.acceptance_lineage_sha256
            or terminal.terminal_policy_sha256 != ready.terminal_policy_sha256
        ):
            raise FinalizationBlockedError(
                "B05 plan, evidence, policy, generation, or barrier facts conflict"
            )
        artifacts: list[ArtifactRef] = list(terminal_item.record.artifact_refs)
        artifacts.extend(terminal.proposal.overall_evidence_refs)
        artifacts.extend(terminal.lineage_verification.verified_artifact_refs)
        for review in terminal.proposal.acceptance_review:
            artifacts.extend(review.evidence_refs)
        return _B05FinalFacts(
            state=state,
            plan=plan,
            terminal=terminal,
            ready=ready,
            controller_closure=None,
            terminal_disposition=terminal.proposal.disposition,
            terminal_reason=terminal.proposal.summary,
            acceptance_coverage_verified=True,
            required_evidence_committed=True,
            structured_self_review_committed=True,
            terminal_event_sha256=terminal_item.envelope.event_sha256,
            ready_event_sha256=ready_item.envelope.event_sha256,
            evidence_artifacts=_unique_artifacts(artifacts),
        )

    def _read_budget(
        self,
        reader,
        view: LifecycleView,
        *,
        allowed_active_child_assignment_ids: tuple[str, ...] = (),
    ) -> tuple[FrameworkBudgetProjection, str, BudgetLedgerState | None]:
        stream = reader.read_domain_events(view.execution_id, event_types=None)
        codec = B06EventCodec(b06_event_registry())
        state = None
        if any(record.event_type.startswith("b06.") for record in stream.events):
            fold, state = _read_budget_projection(reader, codec, BudgetLedgerProjector(), stream)
        else:
            fold = codec.fold(DomainEventView(
                execution_id=stream.execution_id, head_sequence=stream.head_sequence,
                head_transaction_sha256=stream.head_transaction_sha256,
                generation=stream.generation, events=(),
            ))
        if (
            not fold.decoded_events
            and view.controller_terminal_closure is not None
            and view.current_session is None
        ):
            # A caller may cancel a queued Task before it ever acquires a Main
            # session. No B06 writer was then authorized, so the truthful final
            # projection is an unallocated zero budget rather than a fabricated
            # root envelope.
            state_sha256 = canonical_sha256(
                {
                    "schema_version": "1.0",
                    "execution_id": view.execution_id,
                    "generation": view.generation,
                    "state": "not_initialized_before_activation",
                }
            )
            return (
                _empty_framework_budget_projection(state_sha256=state_sha256),
                state_sha256,
                None,
            )
        if state is None:
            state = BudgetLedgerProjector().project(fold)
        controller_fuses = tuple(
            item
            for item in fold.decoded_events
            if (
                type(item.body) is FuseActivatedEventData
                and type(item.envelope.basis) is B06ControllerEventBasis
                and item.body.fuse.effective_trigger_kind
                is FuseTriggerKind.CONTROL_EMERGENCY
                and item.body.fuse.triggering_dimensions == ()
                and item.body.fuse.root_remaining_at_fuse is None
            )
        )
        if (
            state.envelope is None
            and len(fold.decoded_events) == 1
            and len(controller_fuses) == 1
            and state.fuse == controller_fuses[0].body.fuse
            and state.generation == view.generation
            and view.controller_terminal_closure is not None
            and view.current_session is None
            and fold.head_event_sha256 is not None
        ):
            # The only no-root B06 finalization shape is the controller-owned
            # emergency fuse.  It creates no fictitious grant/envelope, yet
            # the FinalLedger remains bound to the real one-event B06 head.
            fuse = controller_fuses[0].body.fuse
            state_sha256 = canonical_sha256(
                {
                    "schema_version": "1.0",
                    "execution_id": view.execution_id,
                    "generation": view.generation,
                    "state": "not_initialized_control_emergency_fused",
                    "b06_head_sha256": fold.head_event_sha256,
                    "fuse_ref": fuse.fuse_ref,
                    "fuse_sha256": fuse.fuse_sha256,
                }
            )
            return (
                _empty_framework_budget_projection(
                    state_sha256=state_sha256,
                    emergency_fused=True,
                ),
                fold.head_event_sha256,
                state,
            )
        if (
            state.envelope is None
            or state.execution_id != view.execution_id
            or state.generation != view.generation
        ):
            raise FinalizationBlockedError(
                "B06 root budget is missing or bound to another generation"
            )
        active = tuple(
            item
            for item in state.reservations
            if item.terminal_state is ReservationTerminalState.ACTIVE
        )
        allowed_child_ids = frozenset(allowed_active_child_assignment_ids)
        unauthorized_active = tuple(
            item.reservation.reservation_id
            for item in active
            if (
                item.reservation.kind is not ReservationKind.CHILD_TRANCHE
                or item.reservation.assignment_id not in allowed_child_ids
            )
        )
        if unauthorized_active:
            raise FinalizationBlockedError(
                "B06 has an active reservation outside detached Child obligations: "
                + ", ".join(unauthorized_active)
            )
        root_events = tuple(
            item.body
            for item in fold.decoded_events
            if isinstance(item.body, RootOpenedEventData)
        )
        if len(root_events) != 1 or root_events[0].envelope != state.envelope:
            raise FinalizationFactsError("B06 root envelope is missing or ambiguous")
        live_projection = framework_budget_projection_from_state(state)
        totals = dict.fromkeys(FRAMEWORK_BUDGET_DIMENSIONS, 0)
        _add_budget_values(totals, root_events[0].initial_grant.granted_tranche)
        for item in fold.decoded_events:
            if not isinstance(item.body, ContinuationDecisionEventData):
                continue
            decision = item.body.decision
            _add_budget_values(totals, decision.granted_tranche)
            _add_budget_values(totals, decision.closure_tranche)
        refunds = dict.fromkeys(FRAMEWORK_BUDGET_DIMENSIONS, 0)
        liability_refs: set[str] = set()
        for snapshot in state.reservations:
            if snapshot.settlement is not None:
                _add_budget_values(refunds, snapshot.settlement.released_unused)
                if snapshot.settlement.responsibility_receipt_ref is not None:
                    liability_refs.add(
                        snapshot.settlement.responsibility_receipt_ref
                    )
            if snapshot.unpublished_child_compensation is not None:
                _add_budget_values(
                    refunds,
                    snapshot.unpublished_child_compensation.released_unused,
                )
        unknown_dimensions = live_projection.remaining.unknown_dimensions()
        if unknown_dimensions and not liability_refs:
            raise FinalizationBlockedError(
                "B06 unknown root budget lacks a responsibility receipt"
            )
        projection = FrameworkBudgetProjection(
            source="final-ledger",
            hard_envelope_sha256=state.envelope.hard_envelope_sha256,
            total_granted=FrameworkBudgetVector(**totals),
            total_consumed=live_projection.total_consumed,
            total_refunded=FrameworkBudgetVector(**refunds),
            remaining=live_projection.remaining,
            grant_count=live_projection.grant_count,
            reservation_count=live_projection.reservation_count,
            dispatch_count=live_projection.dispatch_count,
            settlement_count=live_projection.settlement_count,
            unknown_liability_refs=tuple(sorted(liability_refs)),
            emergency_fused=live_projection.emergency_fused,
            canonical_budget_state_sha256=live_projection.canonical_budget_state_sha256,
        )
        return projection, state.head_event_sha256 or "0" * 64, state

    def _read_children(
        self,
        view: LifecycleView,
    ) -> tuple[
        tuple[ChildContributionSummary, ...],
        tuple[ProvenanceRef, ...],
        tuple[ArtifactRef, ...],
        tuple[ToolEffectSummary, ...],
        tuple[FinalLedgerErrorSummary, ...],
        tuple[str, ...],
        str,
    ]:
        results_by_id = {
            item.child_result_record_id: item for item in view.child_results
        }
        contributions: list[ChildContributionSummary] = []
        evidence: list[ProvenanceRef] = []
        artifacts: list[ArtifactRef] = []
        effects: list[ToolEffectSummary] = []
        errors: list[FinalLedgerErrorSummary] = []
        unclosed: list[str] = []
        head_facts: list[dict[str, object]] = []
        for assignment in sorted(
            view.child_assignments,
            key=lambda item: item.assignment_id,
        ):
            result = (
                results_by_id.get(assignment.child_result_record_id)
                if assignment.child_result_record_id is not None
                else None
            )
            settled = bool(
                result is not None
                and assignment.work_disposition
                in {
                    ChildWorkDisposition.COMPLETED,
                    ChildWorkDisposition.FAILED,
                    ChildWorkDisposition.CANCELLED,
                    ChildWorkDisposition.LOST,
                }
                and assignment.resource_state is ChildResourceState.RELEASED
                and assignment.child_name_lease.state is NameLeaseState.RELEASED
            )
            if result is not None:
                try:
                    result.validate_against_assignment(assignment=assignment)
                except ValueError as exc:
                    raise FinalizationFactsError(
                        "B08 ChildResultRecord conflicts with its assignment"
                    ) from exc
            if not settled:
                unclosed.append(assignment.assignment_id)
                head_facts.append(
                    {
                        "assignment_sha256": canonical_sha256(assignment),
                        "result_sha256": (
                            None if result is None else canonical_sha256(result)
                        ),
                        "settlement_deferred": True,
                    }
                )
                continue
            assert result is not None
            contribution = ChildContributionSummary(
                assignment_id=result.assignment_id,
                task_execution_id=result.task_execution_id,
                parent_main_agent=result.parent_main_agent,
                child_identity=result.child_identity,
                child_name_snapshot=result.child_name_snapshot,
                terminal_disposition=result.terminal_disposition,
                report_missing=result.report_missing,
                conclusion_summary=_trimmed(result.conclusion_summary, 16_384),
                artifacts=result.artifacts,
                budget_consumed=BudgetVector(
                    **{
                        dimension: getattr(result.budget_consumed, dimension)
                        for dimension in FRAMEWORK_BUDGET_DIMENSIONS
                    }
                ),
                parent_review=assignment.parent_review,
                delivery_state=assignment.delivery_state,
                resource_state=ChildResourceState.RELEASED,
            )
            evidence.extend(result.evidence)
            artifacts.extend(result.artifacts)
            effects.extend(result.effects)
            if result.outcome_unknown:
                errors.append(
                        _error_summary(
                            error_ref=(
                                "final-child-unknown-"
                                + canonical_sha256(result.child_result_record_id)[:48]
                            ),
                            code="llm.workbench.v2.child_outcome_unknown",
                            summary=(
                                "Child result retained an unknown external outcome "
                                "and its responsibility receipt."
                            ),
                            retryable=False,
                            cause_ref=result.responsibility_receipt_refs[0],
                        )
                )
            head_facts.append(
                {
                    "assignment_sha256": canonical_sha256(assignment),
                    "result_sha256": canonical_sha256(result),
                    "settlement_deferred": False,
                }
            )
            contributions.append(contribution)
        referenced_ids = {
            item.child_result_record_id
            for item in view.child_assignments
            if item.child_result_record_id is not None
        }
        orphan_results = set(results_by_id) - referenced_ids
        if orphan_results:
            raise FinalizationFactsError(
                "B08 contains orphan ChildResultRecords: "
                + ", ".join(sorted(orphan_results))
            )
        return (
            tuple(contributions),
            _unique_provenance(evidence),
            _unique_artifacts(artifacts),
            tuple(effects),
            tuple(errors),
            tuple(unclosed),
            canonical_sha256(head_facts),
        )

    def _read_b12(
        self,
        reader,
        view: LifecycleView,
    ) -> tuple[dict[str, WebToolAttemptRecord], str]:
        stream = reader.read_domain_events(
            view.execution_id,
            event_types=(WEB_ATTEMPT_SNAPSHOT_EVENT,),
        )
        current: dict[str, WebToolAttemptRecord] = {}
        writer_bindings: dict[str, tuple[str, str]] = {}
        fact_heads: list[dict[str, object]] = []
        for event in stream.events:
            try:
                fact = _parse_b12_web_attempt_fact(event.payload)
            except ValueError as exc:
                raise FinalizationFactsError(
                    "B12 web Attempt fact is not canonical"
                ) from exc
            authority = self.b12_authority
            if (
                authority is None
                or authority.execution_id != view.execution_id
                or authority.canonical_data_root_sha256
                != self.final_store.canonical_data_root_sha256()
                or authority.authority_ref != fact.authority_ref
                or not authority.verify_snapshot_fact(fact)
            ):
                raise FinalizationBlockedError(
                    "B12 web facts lack their exact production writer verifier"
                )
            if (
                fact.execution_id != view.execution_id
                or event.generation != view.generation
                or event.transaction_sequence > view.head_sequence
            ):
                raise FinalizationFactsError(
                    "B12 web fact belongs to another task generation or source head"
                )
            prior = current.get(fact.attempt_ref)
            binding = writer_bindings.get(fact.attempt_ref)
            if binding not in {None, (fact.authority_ref, fact.writer_epoch)}:
                raise FinalizationFactsError("B12 web writer epoch changed")
            try:
                current[fact.attempt_ref] = _apply_b12_web_attempt_fact(prior, fact)
            except ValueError as exc:
                raise FinalizationFactsError("B12 web fact chain is broken") from exc
            writer_bindings[fact.attempt_ref] = (
                fact.authority_ref,
                fact.writer_epoch,
            )
            fact_heads.append(
                {
                    "transaction_sequence": event.transaction_sequence,
                    "transaction_sha256": event.transaction_sha256,
                    "fact_sha256": fact.fact_sha256,
                }
            )
        return current, canonical_sha256(fact_heads)

    def _read_tools(
        self,
        reader,
        view: LifecycleView,
        b05_state,
        budget_state: BudgetLedgerState | None = None,
    ) -> tuple[
        tuple[ToolEffectSummary, ...],
        tuple[ProvenanceRef, ...],
        tuple[ArtifactRef, ...],
        tuple[FinalLedgerErrorSummary, ...],
        str,
        str,
    ]:
        attempts = B03DurableToolAttemptLedger(
            store=self.task_store,
            execution_id=view.execution_id,
        ).list_attempts()
        attempts_by_ref = {
            item.invocation.attempt_ref: item for item in attempts
        }
        latest_tool_cursors = {}
        for decoded in b05_state.decoded_events:
            if not isinstance(decoded.body, StepCursorEventData):
                continue
            cursor = decoded.body.cursor
            if cursor.kind not in {
                CursorKind.TOOL_INTENT,
                CursorKind.TOOL_COMPLETED,
                CursorKind.TOOL_OUTCOME_UNKNOWN,
            }:
                continue
            prior = latest_tool_cursors.get(cursor.attempt_id)
            if prior is not None and cursor.cursor_revision <= prior.cursor_revision:
                raise FinalizationFactsError(
                    "B05 tool cursor revision is duplicated or regressed"
                )
            latest_tool_cursors[cursor.attempt_id] = cursor
        for attempt_ref, cursor in latest_tool_cursors.items():
            attempt = attempts_by_ref.get(attempt_ref)
            if cursor.kind is CursorKind.TOOL_INTENT:
                closure = view.controller_terminal_closure
                if (
                    closure is not None
                    and cursor.step_id in closure.open_step_ids
                    and cancelled_tool_intent_is_settled(view, cursor, attempt)
                ):
                    continue
                raise FinalizationBlockedError(
                    "B05 tool intent lacks a terminal B09 outcome"
                )
            binding = cursor.tool_terminal_binding
            pair = None if attempt is None else attempt.call_result_pair
            if attempt is None or pair is None or binding is None:
                raise FinalizationBlockedError(
                    "B05 tool terminal lacks its exact durable B09 binding"
                )
            result = pair.projected_result.result
            cursor_known = cursor.kind is CursorKind.TOOL_COMPLETED
            pair_refusal = pair.reservation_refusal
            binding_refusal = binding.reservation_refusal
            if (
                attempt.phase is not GatewayAttemptPhase.TERMINAL
                or binding.call_result_pair_ref != pair.pair_ref
                or binding.call_result_pair_sha256 != pair.pair_sha256
                or binding.result != result
                or binding.projected_result_sha256
                != pair.projected_result.projected_result_sha256
                or binding.measurement_binding != pair.measurement_binding
                or binding.settlement != pair.settlement
                or (pair_refusal is None) != (binding_refusal is None)
                or (
                    pair_refusal is not None
                    and binding_refusal is not None
                    and binding_refusal.model_dump(mode="json")
                    != pair_refusal.model_dump(mode="json")
                )
                or cursor.outcome_known != cursor_known
                or result.outcome_known != cursor_known
            ):
                raise FinalizationFactsError(
                    "B05 terminal cursor conflicts with canonical B09 outcome"
                )
        b12, b12_head = self._read_b12(reader, view)
        effects: list[ToolEffectSummary] = []
        evidence: list[ProvenanceRef] = []
        artifacts: list[ArtifactRef] = []
        errors: list[FinalLedgerErrorSummary] = []
        web_attempt_ids: set[str] = set()
        attempt_failures = (
            {}
            if budget_state is None
            else {
                item.request.attempt_id: item
                for item in budget_state.attempt_reservation_failures
            }
        )
        for attempt in attempts:
            invocation = attempt.invocation
            if (
                invocation.execution_id != view.execution_id
                or invocation.generation != view.generation
                or attempt.phase is not GatewayAttemptPhase.TERMINAL
                or attempt.call_result_pair is None
            ):
                raise FinalizationBlockedError(
                    "B09 tool Attempt is open, foreign, or generation-stale"
                )
            pair = attempt.call_result_pair
            result = pair.projected_result.result
            refusal = pair.reservation_refusal
            failure = attempt_failures.get(invocation.attempt_ref)
            if refusal is not None:
                if budget_state is None or budget_state.envelope is None:
                    raise FinalizationBlockedError(
                        "B09 reservation refusal lacks its canonical B06 root"
                    )
                authority = None if failure is None else failure.request.tool_authority
                policy = budget_state.envelope.policy
                profile = policy.tool_attempt_profile(invocation.descriptor_ref)
                reason_map = {
                    "budget_mode_closed": "budget_mode_closed",
                    "root_remaining_unknown": "root_capacity_unknown",
                    "insufficient_root_remaining": "insufficient_root_capacity",
                    "insufficient_soft_tranche": "insufficient_soft_capacity",
                }
                if (
                    failure is None
                    or authority is None
                    or profile is None
                    or failure.failure_ref != refusal.refusal_ref
                    or failure.failure_sha256 != refusal.b06_failure_sha256
                    or failure.request_sha256
                    != refusal.reservation_request_sha256
                    or reason_map.get(failure.reason.value)
                    != refusal.reason_code
                    or refusal.retryable
                    != (failure.reason.value == "insufficient_soft_tranche")
                    or authority.task_envelope_sha256
                    != invocation.task_envelope_sha256
                    or authority.descriptor_ref != invocation.descriptor_ref
                    or authority.descriptor_sha256 != attempt.descriptor_sha256
                    or authority.budget_policy_sha256 != policy.policy_sha256
                    or authority.management_registry_sha256
                    != policy.management_tool_registry_sha256
                    or authority.profile_ref != profile.profile_ref
                    or authority.profile_sha256 != profile.profile_sha256
                    or failure.request.requested != profile.reservation
                    or authority.b04_effect_receipt_ref
                    != pair.b04_effect_receipt_ref
                    or authority.b04_effect_receipt_sha256
                    != pair.b04_effect_receipt_sha256
                    or any(
                        item.reservation.subject_ref == invocation.attempt_ref
                        for item in budget_state.reservations
                    )
                ):
                    raise FinalizationFactsError(
                        "B09 reservation refusal conflicts with canonical B06 facts"
                    )
            elif failure is not None:
                raise FinalizationFactsError(
                    "B06 Attempt refusal lacks its exact B09 terminal projection"
                )
            if invocation.descriptor_ref in _WEB_DESCRIPTOR_REFS:
                web_attempt_ids.add(invocation.attempt_ref)
                web = b12.get(invocation.attempt_ref)
                local_no_execution = (
                    attempt.no_execution_evidence is not None
                    and attempt.no_execution_evidence.evidence_kind in {
                        NoExecutionEvidenceKind.POLICY_REJECTED,
                        NoExecutionEvidenceKind.CANCELLED_BEFORE_PHYSICAL_DISPATCH,
                    }
                    and pair.no_execution_evidence
                    == attempt.no_execution_evidence
                    and result.disposition is ToolExecutionDisposition.NOT_EXECUTED
                    and result.executed is False
                    and pair.measurement_binding is not None
                    and pair.measurement_binding
                    .no_execution_evidence_ref
                    == attempt.no_execution_evidence.evidence_ref
                    and pair.settlement is not None
                    and pair.settlement
                    .measurement_verification.no_execution_evidence_ref
                    == attempt.no_execution_evidence.evidence_ref
                    and pair.settlement.terminal_state
                    == "settled"
                )
                budget_no_execution = (
                    refusal is not None
                    and attempt.no_execution_evidence is not None
                    and pair.no_execution_evidence
                    == attempt.no_execution_evidence
                    and attempt.no_execution_evidence.evidence_kind
                    is NoExecutionEvidenceKind.BUDGET_RESERVATION_REFUSED
                    and attempt.no_execution_evidence.reservation_refusal_sha256
                    == refusal.refusal_sha256
                    and result.disposition
                    is ToolExecutionDisposition.NOT_EXECUTED
                    and result.executed is False
                    and result.effect is False
                    and pair.measurement_binding is None
                    and pair.settlement is None
                )
                no_execution = local_no_execution or budget_no_execution
                gateway_unknown = (
                    web is None and not result.outcome_known
                    and pair.settlement is not None
                    and pair.settlement.terminal_state == "unknown_liability"
                    and pair.settlement.responsibility_receipt_ref is not None
                )
                if no_execution:
                    if web is not None:
                        raise FinalizationFactsError(
                            "not-executed B09 web Attempt must not create B12 execution facts"
                        )
                elif not gateway_unknown:
                    if web is None:
                        raise FinalizationBlockedError(
                            "B09 web Attempt lacks its canonical B12 outcome"
                        )
                    if web.descriptor_ref != invocation.descriptor_ref:
                        raise FinalizationFactsError(
                            "B12 web descriptor conflicts with B09"
                        )
                    if web.phase is WebToolAttemptPhase.CLAIMED:
                        raise FinalizationBlockedError(
                            "B12 web Attempt retains an active claim"
                        )
                    if web.phase is WebToolAttemptPhase.COMMITTED:
                        if (
                            web.outcome is None
                            or attempt.backend_outcome is None
                            or web.outcome.outcome_sha256
                            != attempt.backend_outcome.outcome_sha256
                            or not result.outcome_known
                        ):
                            raise FinalizationFactsError(
                                "B12 committed web outcome conflicts with B09"
                            )
                    elif result.outcome_known:
                        raise FinalizationFactsError(
                            "B12 outcome_unknown was promoted to a known B09 success"
                        )
            final_artifacts, final_provenance = _final_tool_artifacts(
                task_store=self.task_store, attempt=attempt, budget_state=budget_state,
            )
            effect = ToolEffectSummary(
                tool_attempt_id=result.tool_attempt_id,
                owner=invocation.owner,
                state=result.attempt_state,
                disposition=result.disposition,
                requested=True,
                executed=result.executed,
                effect=result.effect,
                effect_ref=result.effect_ref,
                outcome_known=result.outcome_known,
                idempotency_key=result.idempotency_key,
                retryable=result.retryable,
                retry_after_unix_ms=result.retry_after_unix_ms,
                measured_cost=result.measured_cost,
                measured_usage=result.measured_usage,
                receipt_ref=result.receipt_ref,
                artifacts=final_artifacts,
            )
            effects.append(effect)
            evidence.extend(final_provenance)
            artifacts.extend(final_artifacts)
            if result.error is not None:
                errors.append(
                    _error_summary(
                        error_ref=(
                            "final-tool-error-"
                            + canonical_sha256(result.tool_attempt_id)[:48]
                        ),
                        code=result.error.code,
                        summary=result.error.message,
                        retryable=result.error.retryable,
                        cause_ref=result.error.cause_ref,
                    )
                )
        orphan_b12 = set(b12) - web_attempt_ids
        if orphan_b12:
            raise FinalizationFactsError(
                "B12 contains orphan web Attempts: "
                + ", ".join(sorted(orphan_b12))
            )
        return (
            tuple(effects),
            _unique_provenance(evidence),
            _unique_artifacts(artifacts),
            tuple(errors),
            canonical_sha256([item.record_sha256 for item in attempts]),
            b12_head,
        )

    @staticmethod
    def _merge_tool_effects(
        *groups: Iterable[ToolEffectSummary],
    ) -> tuple[ToolEffectSummary, ...]:
        indexed: dict[str, ToolEffectSummary] = {}
        for group in groups:
            for effect in group:
                existing = indexed.get(effect.tool_attempt_id)
                if existing is not None and existing != effect:
                    raise FinalizationFactsError(
                        "tool Attempt has conflicting B08/B09 summaries"
                    )
                indexed[effect.tool_attempt_id] = effect
        return tuple(indexed[key] for key in sorted(indexed))

    def _collect_material(
        self,
        *,
        reader,
        view: LifecycleView,
    ) -> _CollectedMaterial:
        b05 = self._read_b05(reader, view)
        (
            children,
            child_evidence,
            child_artifacts,
            child_effects,
            child_errors,
            unclosed_children,
            b08_head,
        ) = self._read_children(view)
        guard = view.finalization_guard
        if unclosed_children and (
            guard is None
            or not guard.allow_unclosed_children
            or b05.terminal_disposition is not TerminalDisposition.COMPLETED
        ):
            raise FinalizationBlockedError(
                "unclosed Child settlement lacks successful Main detachment authority"
            )
        budget_projection, b06_head, budget_state = self._read_budget(
            reader,
            view,
            allowed_active_child_assignment_ids=unclosed_children,
        )
        active_child_reservations = {
            item.reservation.assignment_id: item.reservation
            for item in (() if budget_state is None else budget_state.reservations)
            if (
                item.terminal_state is ReservationTerminalState.ACTIVE
                and item.reservation.kind is ReservationKind.CHILD_TRANCHE
                and item.reservation.assignment_id is not None
            )
        }
        if not frozenset(unclosed_children) <= frozenset(active_child_reservations):
            raise FinalizationBlockedError(
                "a detached Child lacks its exact active pre-final budget"
            )
        for assignment_id in unclosed_children:
            reservation = active_child_reservations[assignment_id]
            if (
                reservation.reserved.wall_time_ms <= 0
                and reservation.reserved.child_lease_ms <= 0
            ):
                raise FinalizationBlockedError(
                    "a detached Child budget lacks a finite runtime bound"
                )
        (
            gateway_effects,
            tool_evidence,
            tool_artifacts,
            tool_errors,
            b09_head,
            b12_head,
        ) = self._read_tools(reader, view, b05.state, budget_state)
        closure_errors: tuple[FinalLedgerErrorSummary, ...] = ()
        if b05.controller_closure is not None:
            closure = b05.controller_closure
            diagnostic_artifact, provider_cause_ref = (
                self._provider_failure_artifact(b05)
            )
            closure_errors = (
                _error_summary(
                    error_ref=(
                        "final-controller-closure-"
                        + closure.closure_sha256[:48]
                    ),
                    code=closure.reason_code,
                    summary=closure.reason,
                    retryable=False,
                    cause_ref=(
                        provider_cause_ref
                        or (closure.cause_refs[0] if closure.cause_refs else None)
                    ),
                    diagnostic_artifact=diagnostic_artifact,
                ),
            )
        return _CollectedMaterial(
            b05=b05,
            budget_projection=budget_projection,
            b06_head_sha256=b06_head,
            child_contributions=children,
            unclosed_child_assignment_ids=unclosed_children,
            tool_effects=self._merge_tool_effects(
                gateway_effects,
                child_effects,
            ),
            evidence=_unique_provenance((*child_evidence, *tool_evidence)),
            artifacts=_unique_artifacts(
                (
                    *b05.evidence_artifacts,
                    *child_artifacts,
                    *tool_artifacts,
                )
            ),
            errors=tuple((*child_errors, *tool_errors, *closure_errors)),
            b08_head_sha256=b08_head,
            b09_head_sha256=b09_head,
            b12_head_sha256=b12_head,
        )

    @staticmethod
    def _plan_summary(plan) -> str:
        if plan is None:
            return "Task closed before a PlanRevision was activated."
        items = "; ".join(
            f"{item.item_id}={item.state.value}: {item.objective}"
            for item in plan.items
        )
        return _trimmed(
            f"Plan {plan.plan_revision_id} revision {plan.revision}. "
            f"Reason: {plan.reason}. Items: {items}",
            32_768,
        )

    @staticmethod
    def _cleanup_targets(view: LifecycleView) -> tuple[CleanupTarget, ...]:
        owner = view.main_agent.identity.as_ref()
        targets: list[CleanupTarget] = [
            CleanupTarget(
                target_ref=view.execution_id,
                target_kind=CleanupTargetKind.TASK_EXECUTION,
                task_execution_id=view.execution_id,
                agent_owner=None,
            ),
            CleanupTarget(
                target_ref=view.main_agent.identity.agent_id,
                target_kind=CleanupTargetKind.MAIN_AGENT,
                task_execution_id=view.execution_id,
                agent_owner=owner,
            ),
        ]
        for session in sorted(
            view.agent_sessions,
            key=lambda item: item.session_id,
        ):
            if session.state in {AgentSessionState.RELEASED, AgentSessionState.LOST}:
                continue
            targets.append(
                CleanupTarget(
                    target_ref=session.session_id,
                    target_kind=CleanupTargetKind.AGENT_SESSION,
                    task_execution_id=view.execution_id,
                    agent_owner=owner,
                )
            )
        targets.append(
            CleanupTarget(
                target_ref=view.main_agent.name_lease.lease_id,
                target_kind=CleanupTargetKind.NAME_LEASE,
                task_execution_id=view.execution_id,
                agent_owner=owner,
            )
        )
        return tuple(targets)

    def _build_candidate(
        self,
        *,
        view: LifecycleView,
        material: _CollectedMaterial,
        finalized_at_unix_ms: int,
        prepared_at_unix_ms: int,
    ) -> FinalLedgerCandidate:
        guard = view.finalization_guard
        if guard is None:
            raise FinalizationBlockedError(
                "FINALIZING TaskExecution lacks its durable guard"
            )
        authority_heads = {
            "task_execution_id": view.execution_id,
            "generation": view.generation,
            "source_head_sequence": view.head_sequence,
            "source_head_transaction_sha256": view.head_transaction_sha256,
            "b05_head_sha256": material.b05.state.head_event_sha256,
            "b05_terminal_event_sha256": material.b05.terminal_event_sha256,
            "b05_finalization_ready_event_sha256": (
                material.b05.ready_event_sha256
            ),
            "b06_head_sha256": material.b06_head_sha256,
            "b08_head_sha256": material.b08_head_sha256,
            "b09_head_sha256": material.b09_head_sha256,
            "b12_head_sha256": material.b12_head_sha256,
        }
        authority_heads_sha256 = canonical_sha256(authority_heads)
        seed = canonical_sha256(
            {
                "task_execution_id": view.execution_id,
                "generation": view.generation,
                "finalization_ready_event_sha256": (
                    material.b05.ready_event_sha256
                ),
            }
        )
        final_record_id = f"final-record-{seed[:48]}"
        cleanup_id = f"final-cleanup-{seed[:48]}"
        terminal_command_id = f"final-terminal-{seed[:48]}"
        candidate_id = f"final-candidate-{seed[:48]}"
        main = view.main_agent
        record = FinalLedgerRecord(
            schema_version="2.0",
            final_record_id=final_record_id,
            task_execution_id=view.execution_id,
            external_task_ref=view.task_execution.external_task_ref,
            owner=view.task_execution.owner,
            origin_kind=view.task_execution.origin.origin_kind,
            caller_ref=view.task_execution.origin.caller_ref,
            task_port_ref=view.task_execution.task_port_ref,
            main_agent=FinalMainAgentSnapshot(
                task_execution_id=view.execution_id,
                task_port_ref=main.task_port_ref,
                identity=main.identity,
                name_lease_id=main.name_lease.lease_id,
                name_lease_state_at_finalization=main.name_lease.state,
                name_snapshot=main.name_lease.name_snapshot,
                title_snapshot=main.title_snapshot,
            ),
            lifecycle_state=TaskLifecycleState.TERMINAL,
            terminal_disposition=material.b05.terminal_disposition,
            terminal_reason=material.b05.terminal_reason,
            goal_summary=_trimmed(view.task_execution.goal, 16_384),
            final_plan_summary=self._plan_summary(material.b05.plan),
            budget_summary=material.budget_projection,
            evidence=material.evidence,
            artifacts=material.artifacts,
            tool_effects=material.tool_effects,
            child_contributions=material.child_contributions,
            errors=material.errors,
            cleanup_continuation_id=cleanup_id,
            pending_cleanup_targets=self._cleanup_targets(view),
            finalization_barrier_committed=True,
            acceptance_coverage_verified=(
                material.b05.acceptance_coverage_verified
            ),
            required_evidence_committed=(
                material.b05.required_evidence_committed
            ),
            structured_self_review_committed=(
                material.b05.structured_self_review_committed
            ),
            open_consultation_request_id=None,
            unclosed_child_assignment_ids=material.unclosed_child_assignment_ids,
            unclosed_tool_attempt_ids=(),
            continuation_allowed=False,
            committed_by_controller=True,
            finalization_barrier_sequence=guard.committed_sequence,
            finalization_barrier_at_unix_ms=guard.occurred_at_unix_ms,
            finalization_barrier_transaction_sha256=(
                guard.committed_transaction_sha256
            ),
            authority_heads_sha256=authority_heads_sha256,
            last_ledger_sequence=view.head_sequence + 1,
            created_at_unix_ms=view.task_execution.created_at_unix_ms,
            finalized_at_unix_ms=finalized_at_unix_ms,
        )
        values = {
            "schema_version": "2.0",
            "candidate_id": candidate_id,
            "task_execution_id": view.execution_id,
            "final_record_id": final_record_id,
            "canonical_data_root_sha256": (
                self.final_store.canonical_data_root_sha256()
            ),
            "source_head_sequence": view.head_sequence,
            "source_head_transaction_sha256": view.head_transaction_sha256,
            "source_generation": view.generation,
            "finalization_guard_transaction_sha256": (
                guard.committed_transaction_sha256
            ),
            "authority_heads_sha256": authority_heads_sha256,
            "terminal_command_id": terminal_command_id,
            "record": record,
            "record_sha256": canonical_sha256(record),
            "prepared_at_unix_ms": prepared_at_unix_ms,
            "prepared_by_controller": True,
        }
        return FinalLedgerCandidate(
            **values,
            candidate_sha256=canonical_sha256(
                {
                    **values,
                    "record": record.model_dump(mode="json"),
                }
            ),
        )

    def verify_candidate_for_recovery(
        self,
        candidate: FinalLedgerCandidate,
    ) -> None:
        reader = _BoundedDomainReader(
            self.task_store,
            self.lifecycle,
            execution_id=candidate.task_execution_id,
            source_head_sequence=candidate.source_head_sequence,
            source_head_transaction_sha256=(
                candidate.source_head_transaction_sha256
            ),
        )
        source_view = self.lifecycle._view_from_transactions(
            candidate.task_execution_id,
            reader.transactions,
        )
        if source_view.generation != candidate.source_generation:
            raise FinalizationFactsError(
                "candidate recovery source generation changed"
            )
        material = self._collect_material(reader=reader, view=source_view)
        rebuilt = self._build_candidate(
            view=source_view,
            material=material,
            finalized_at_unix_ms=candidate.record.finalized_at_unix_ms,
            prepared_at_unix_ms=candidate.prepared_at_unix_ms,
        )
        if rebuilt != candidate:
            raise FinalLedgerConflictError(
                "durable candidate does not match re-read B05/B06/B08/B09/B12 facts"
            )

    def recover(
        self,
        execution_id: str,
        *,
        release_task_session: Callable[[str], object],
    ) -> FinalLedgerRecord | None:
        return self._complete(
            execution_id, release_task_session=release_task_session,
        )

    def _complete(
        self,
        execution_id: str,
        *,
        release_task_session: Callable[[str], object],
        prepared_candidate: FinalLedgerCandidate | None = None,
    ) -> FinalLedgerRecord | None:
        def verify_candidate(candidate: FinalLedgerCandidate) -> None:
            record_timeline_event(
                "finalization.candidate-verify-begin",
                caller="main",
                outcome="started",
                critical=True,
            )
            try:
                if prepared_candidate is None:
                    self.verify_candidate_for_recovery(candidate)
                elif candidate != prepared_candidate:
                    raise FinalLedgerConflictError(
                        "prepared candidate changed before completion"
                    )
            except Exception:
                record_timeline_event(
                    "finalization.candidate-verify-end",
                    caller="main",
                    outcome="failed",
                    block_reason_code="candidate-verification-error",
                    critical=True,
                )
                raise
            record_timeline_event(
                "finalization.candidate-verify-end",
                caller="main",
                outcome="verified",
                critical=True,
            )

        def release_candidate_session(candidate_execution_id: str) -> object:
            record_release_probe(
                "provider-session",
                phase="before-terminal",
                outcome="started",
            )
            record_timeline_event(
                "finalization.main-session-release-begin",
                caller="main",
                outcome="started",
                critical=True,
            )
            try:
                result = release_task_session(candidate_execution_id)
            except Exception:
                record_release_probe(
                    "provider-session",
                    phase="before-terminal",
                    outcome="failed",
                )
                record_timeline_event(
                    "finalization.main-session-release-end",
                    caller="main",
                    outcome="failed",
                    block_reason_code="session-release-error",
                    critical=True,
                )
                raise
            record_timeline_event(
                "finalization.main-session-release-end",
                caller="main",
                outcome=(
                    "released"
                    if isinstance(result, Mapping) and result.get("released") is True
                    else "returned"
                ),
                critical=True,
            )
            record_release_probe(
                "provider-session",
                phase="before-terminal",
                outcome=(
                    "released"
                    if isinstance(result, Mapping) and result.get("released") is True
                    else "returned"
                ),
            )
            return result

        completion = dict(
            task_store=self.task_store,
            lifecycle_controller=self.lifecycle,
            identity_allocator=self.identity_allocator,
            candidate_verifier=verify_candidate,
            candidate_session_releaser=release_candidate_session,
        )
        if prepared_candidate is None:
            self.final_store.recover_execution(execution_id, **completion)
        else:
            self.final_store._complete_prepared_candidate(
                prepared_candidate, **completion,
            )
        return self.final_store.load_record(execution_id)

    def finalize(
        self,
        execution_id: str,
        *,
        release_task_session: Callable[[str], object],
    ) -> FinalLedgerRecord:
        """Durably prepare, physically release, then publish terminal state.

        The durable candidate is the retry obligation.  A failed physical
        release leaves the Task FINALIZING and live; re-entry repeats the
        idempotent release before any terminal lifecycle or cleanup mutation.
        """

        if not callable(release_task_session):
            raise TypeError("finalization requires a physical session releaser")
        existing = self.final_store.load_record(execution_id)
        candidate = self.final_store.load_final_candidate(
            execution_id=execution_id
        )
        prepared_candidate = None
        if existing is None and candidate is None:
            record_timeline_event(
                "finalization.candidate-prepare-begin",
                caller="main",
                outcome="started",
                critical=True,
            )
            try:
                preflight = self.lifecycle.read_lifecycle_view(execution_id)
                guard = preflight.finalization_guard
                view = self.lifecycle.assert_finalization_allowed(
                    execution_id,
                    allow_unclosed_children=(
                        False if guard is None else guard.allow_unclosed_children
                    ),
                )
                if (
                    view.task_execution.lifecycle_state
                    is not TaskLifecycleState.FINALIZING
                ):
                    raise FinalizationBlockedError(
                        "controller finalization requires a FINALIZING TaskExecution"
                    )
                reader = _BoundedDomainReader(
                    self.task_store,
                    self.lifecycle,
                    execution_id=execution_id,
                    source_head_sequence=view.head_sequence,
                    source_head_transaction_sha256=view.head_transaction_sha256,
                )
                material = self._collect_material(reader=reader, view=view)
                after = self.lifecycle.read_lifecycle_view(execution_id)
                if (
                    after.head_sequence != view.head_sequence
                    or after.head_transaction_sha256
                    != view.head_transaction_sha256
                    or after.generation != view.generation
                ):
                    raise FinalLedgerConflictError(
                        "TaskExecution head changed while final facts were re-read"
                    )
                now = max(
                    self._now_ms(),
                    view.task_execution.updated_at_unix_ms,
                    view.main_agent.updated_at_unix_ms,
                    view.finalization_guard.occurred_at_unix_ms
                    if view.finalization_guard is not None
                    else 0,
                )
                candidate = self._build_candidate(
                    view=view,
                    material=material,
                    finalized_at_unix_ms=now,
                    prepared_at_unix_ms=now,
                )
                prepared_candidate = self.final_store.prepare_final_candidate(
                    candidate,
                    task_store=self.task_store,
                    lifecycle_controller=self.lifecycle,
                )
            except Exception:
                record_timeline_event(
                    "finalization.candidate-prepare-end",
                    caller="main",
                    outcome="failed",
                    block_reason_code="candidate-prepare-error",
                    critical=True,
                )
                raise
            record_timeline_event(
                "finalization.candidate-prepare-end",
                caller="main",
                outcome="prepared",
                critical=True,
            )

        record = self._complete(
            execution_id,
            release_task_session=release_task_session,
            prepared_candidate=prepared_candidate,
        )
        if record is None:
            raise FinalLedgerConflictError(
                "terminal TaskExecution lacks its immutable FinalLedger record"
            )
        return record


__all__ = [
    "B12WebFinalizationAuthorityPort",
    "FinalizationController",
    "FinalizationError",
    "FinalizationFactsError",
]
