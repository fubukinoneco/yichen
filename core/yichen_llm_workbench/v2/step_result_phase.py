"""Fixed local Step-result candidate; no durable or external-effect authority."""
from __future__ import annotations

import asyncio
import hashlib
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass, replace
from threading import get_ident

from .contracts import canonical_sha256
from .lifecycle import LifecycleAuthorizationError, LifecycleConflictError


_active_result: ContextVar[StepResultCandidate | None] = ContextVar("workbench_step_result_candidate", default=None)
_RESULT_OPERATIONS = ("budget.progress", "budget.settle", "budget.continuation")


def _execution_owner():
    try:
        task = asyncio.current_task()
    except RuntimeError:
        task = None
    return get_ident(), task


@dataclass(frozen=True, slots=True)
class ProviderStepAccountingCandidate:
    """Verified accounting material, deliberately not a physical commit proof."""

    assessment: object
    settlement: object
    predecessor: object


def active_result_candidate(governor, execution_id):
    candidate = _active_result.get()
    if candidate is None:
        return None
    candidate.assert_owner()
    if candidate.governor is not governor or candidate.view.execution_id != execution_id:
        raise LifecycleAuthorizationError("result candidate cannot cross governor or Task ownership")
    return candidate


def result_command_binding(candidate, proposals, accounting_only):
    command_id = candidate.command_id if not accounting_only else (
        "step-accounting-" + hashlib.sha256(candidate.prepared.step.step_id.encode("utf-8")).hexdigest()[:48]
    )
    return command_id, ("step.result.accounting_only" if accounting_only else "step.result.accept"), {
        "schema_version": "1.0",
        "step_id": candidate.prepared.step.step_id,
        "predecessor_head_sequence": candidate.view.head_sequence,
        "predecessor_head_transaction_sha256": candidate.view.head_transaction_sha256,
        "operations": [{
            "authority_ref": proposal.authority_ref, "operation": proposal.operation,
            "task_phase": proposal.task_phase.value if proposal.task_phase is not None else None,
            "current_plan_revision_id": proposal.current_plan_revision_id,
            "occurred_at_unix_ms": proposal.occurred_at_unix_ms,
            "facts": [{"event_type": fact.event_type, "event_sha256": fact.payload["event_sha256"]}
                      for fact in proposal.facts],
        } for proposal in proposals],
    }


class StepResultCandidate:
    def __init__(self, controller, prepared, *, command_id, lease_fence, lease_owner_ref, occurred_at_unix_ms):
        from .budget import BudgetGovernor, ReservationKind
        from .leases import MainSessionLeaseManager
        from .steps import PreparedStepSnapshot, StepController

        if type(controller) is not StepController or type(prepared) is not PreparedStepSnapshot:
            raise LifecycleAuthorizationError("result phase requires exact B05 Step material")
        governor = controller._progress_budget
        writer = controller._writer
        if type(governor) is not BudgetGovernor or type(writer) is not MainSessionLeaseManager:
            raise LifecycleAuthorizationError("result phase requires the composed B05 and B06 owners")
        governor._require_composed()
        if governor._writer is not writer or governor._reader is not controller._reader:
            raise LifecycleAuthorizationError("result phase owners do not share one lifecycle")
        self.controller = controller
        self.governor = governor
        self.writer = writer
        self.prepared = prepared
        self.command_id = command_id
        self.lease_fence = lease_fence
        self.lease_owner_ref = lease_owner_ref
        self.occurred_at_unix_ms = occurred_at_unix_ms
        self.view, self.cursor = governor._read_projection_cursor(prepared.activation.execution_id)
        self.initial_cursor = self.cursor
        reservation = self.cursor.state.reservation(prepared.budget_grant.reservation_id)
        if (reservation is None or reservation.reservation.kind is not ReservationKind.STEP
                or reservation.reservation.reservation_sha256 != prepared.budget_grant.reservation_sha256
                or reservation.reservation.subject_ref != prepared.activation.active_plan_item_id):
            raise LifecycleAuthorizationError("result phase does not own its exact STEP reservation")
        self.owner = _execution_owner()
        self.operations = []
        self.accounting = None
        self.accounting_operations = ()
        self.accounting_cursor = None
        self.close_proposal = None
        self.publishing = False
        self.published = False
        self.active = False
        self.verified_publication = None
        self.verified_close_verifier = None

    def assert_owner(self):
        if not self.active or _active_result.get() is not self or self.owner != _execution_owner():
            raise LifecycleAuthorizationError("result candidate ownership expired or changed")

    def accept_budget_operation(self, proposal, scope):
        from .budget import ContinuationDecisionEventData, SettlementRecordedEventData, UsageRecordedEventData
        from .leases import _main_session_fenced_verification_scope
        from .progress import ProgressAssessmentRecorded, ProgressObservationRecorded

        self.assert_owner()
        if (self.publishing or proposal.operation not in _RESULT_OPERATIONS
                or (self.operations and _RESULT_OPERATIONS.index(proposal.operation)
                    <= _RESULT_OPERATIONS.index(self.operations[-1][0].operation))
                or (proposal.operation == "budget.continuation" and self.accounting is None)
                or scope.cursor is not self.cursor):
            raise LifecycleAuthorizationError("result phase rejected an unordered or unrelated budget operation")
        verifier = self.governor._production_verifier
        with verifier._replay_verification_scope(scope), _main_session_fenced_verification_scope():
            if not verifier(proposal, self.view) or scope.accepted_cursor is None:
                raise LifecycleAuthorizationError("result phase budget candidate was not verified")
        for item in scope.accepted_cursor.fold.decoded_events[len(scope.fold.decoded_events):]:
            body = item.body
            if isinstance(body, (ProgressObservationRecorded, ProgressAssessmentRecorded)):
                progress = body.observation if isinstance(body, ProgressObservationRecorded) else body.assessment
                if (progress.step_id != self.prepared.step.step_id
                        or progress.plan_item_id != self.prepared.activation.active_plan_item_id):
                    raise LifecycleAuthorizationError("result phase contains another Step's progress")
            elif isinstance(body, (UsageRecordedEventData, SettlementRecordedEventData)):
                accounting = body.usage if isinstance(body, UsageRecordedEventData) else body.settlement
                if accounting.reservation_id != self.prepared.budget_grant.reservation_id:
                    raise LifecycleAuthorizationError("result phase cannot settle another reservation")
            elif isinstance(body, ContinuationDecisionEventData):
                if body.decision.review_request.step_id != self.prepared.step.step_id:
                    raise LifecycleAuthorizationError("result phase cannot review another Step")
        self.cursor = scope.accepted_cursor
        self.operations.append((proposal, scope))

    def confirm_accounting(self, *, prepared, assessment, settlement):
        self.assert_owner()
        if (prepared is not self.prepared or assessment.step_id != prepared.step.step_id
                or settlement.reservation_id != prepared.budget_grant.reservation_id
                or settlement.progress_assessment_ref != assessment.assessment_id
                or any(proposal.operation == "budget.continuation" for proposal, _ in self.operations)):
            raise LifecycleAuthorizationError("result phase accounting checkpoint is foreign")
        self.accounting = ProviderStepAccountingCandidate(assessment, settlement, self.view)
        self.accounting_operations = tuple(self.operations)
        self.accounting_cursor = self.cursor
        return self.accounting

    def accept_close(self, execution_id, *, proposal, expected_head_transaction_sha256, lease_fence, lease_owner_ref, command_id, observed_wall_clock_unix_ms):
        self.assert_owner()
        if (execution_id != self.view.execution_id or self.accounting is None or self.close_proposal is not None
                or command_id != self.command_id or proposal.operation != "b05.step.close_progress"
                or expected_head_transaction_sha256 != self.view.head_transaction_sha256
                or lease_fence != self.lease_fence or lease_owner_ref != self.lease_owner_ref
                or proposal.authority_ref != self.controller._authority_ref):
            raise LifecycleAuthorizationError("result phase close does not bind the exact predecessor")
        allowed = {"b05.step.closed", "b05.progress.committed", "b05.plan.committed", "b05.provider.proposal_applied"}
        types = tuple(fact.event_type for fact in proposal.facts)
        if len(set(types)) != len(types) or not set(types) <= allowed or not {"b05.step.closed", "b05.progress.committed"} <= set(types):
            raise LifecycleAuthorizationError("result phase close event shape is invalid")
        self.close_proposal = proposal

    def verify_for_publication(self, lifecycle, *, accounting_only):
        self.assert_owner()
        if (lifecycle is not self.governor._reader or self.accounting is None
                or self.published or (not accounting_only and self.close_proposal is None)
                or (accounting_only and not self.accounting_operations)):
            raise LifecycleAuthorizationError("result phase does not hold an exact publishable candidate")
        operations = self.accounting_operations if accounting_only else tuple(self.operations)
        verifier = self.governor._production_verifier
        if lifecycle._domain_mutation_verifiers.get(self.governor._authority_ref) is not verifier:
            raise LifecycleAuthorizationError("result phase B06 authority was replaced")
        cursor = self.initial_cursor
        for proposal, scope in operations:
            if (scope.cursor is not cursor or scope.accepted_cursor is None
                    or not scope.accepts(verifier=verifier, proposal=proposal, view=self.view)):
                raise LifecycleAuthorizationError("result phase lost its accepted B06 candidate chain")
            cursor = scope.accepted_cursor
        if cursor is not (self.accounting_cursor if accounting_only else self.cursor):
            raise LifecycleAuthorizationError("result phase B06 candidate suffix is incomplete")
        if not accounting_only:
            verifier = lifecycle._domain_mutation_verifiers.get(self.controller._authority_ref)
            from .main_agent import B05DomainVerifier

            if type(verifier) is not B05DomainVerifier or not verifier(self.close_proposal, self.view):
                raise LifecycleAuthorizationError("result phase B05 verifier rejected its candidate")
            self.verified_close_verifier = verifier
        proposals = tuple(proposal for proposal, _ in operations) + (() if accounting_only else (self.close_proposal,))
        self.verified_publication = (lifecycle, accounting_only, proposals)
        return proposals

    def publish(self, *, accounting_only=False):
        self.assert_owner()
        if self.publishing or self.published:
            raise LifecycleConflictError("result phase cannot publish twice")
        # Set this before any writer call: uncertain storage outcomes never enter
        # the accounting-only branch, even if the original return was lost.
        proposals = self.verify_for_publication(self.governor._reader, accounting_only=accounting_only)
        self.publishing = True
        try:
            result = self.writer._commit_step_result_candidate(self, proposals=proposals, accounting_only=accounting_only)
        except Exception:
            # A lost return can recover only the exact recorded command. Never
            # interpret an unreadable ledger as permission to write a fallback.
            lifecycle = self.governor._reader
            command_id, operation, payload = result_command_binding(self, proposals, accounting_only)
            try:
                transactions = lifecycle.task_store.read_transactions(self.view.execution_id)
                replay = lifecycle._command_receipt_in(transactions, command_id=command_id)
            except Exception:
                replay = None
            if (replay is None or replay[1].operation != operation
                    or replay[1].command_payload_sha256 != canonical_sha256(payload)):
                raise
            result = replay[1]
        self.published = True
        self._publish_budget_cursor(accounting_only=accounting_only)
        return result

    def _publish_budget_cursor(self, *, accounting_only):
        cursor = self.accounting_cursor if accounting_only else self.cursor
        _publish_accepted_budget_cursor(self.governor, self.view, self.initial_cursor, cursor)


def _publish_accepted_budget_cursor(governor, view, initial_cursor, cursor):
    """Transfer a fixed phase's accepted B06 cursor after its real publication."""
    from .budget import B06EventCodec, B06FoldState, DecodedB06Event

    reader = governor._reader
    stream = reader.read_domain_events(view.execution_id, event_types=None)
    if stream.head_sequence != view.head_sequence + 1:
        return
    initial = initial_cursor
    if (initial.source_event_count > len(stream.events)
            or (initial.source_event_count and stream.events[initial.source_event_count - 1] is not initial.source_tail)):
        raise LifecycleConflictError("committed phase no longer extends its accepted budget source")
    records = tuple(record for record in stream.events[initial.source_event_count:]
                    if record.event_type.startswith("b06."))
    suffix = cursor.fold.decoded_events[len(initial.fold.decoded_events):]
    if len(records) != len(suffix) or any(
        record.payload is not decoded.record.payload for record, decoded in zip(records, suffix)
    ):
        # Cold recovery has distinct payload ownership; let its input
        # boundary decode normally rather than claiming a hot transfer.
        return
    rebound = tuple(DecodedB06Event(record=record, envelope=decoded.envelope, body=decoded.body)
                    for record, decoded in zip(records, suffix))
    fold = B06FoldState.model_construct(**{
        **cursor.fold.__dict__, "decoded_events": initial.fold.decoded_events + rebound,
    })
    published = replace(cursor, fold=fold, source_event_count=len(stream.events),
                        source_tail=stream.events[-1] if stream.events else None)
    codec, projector = governor._codec, governor._projector
    lineage = (B06EventCodec, codec._registry_lineage, projector._projection_lineage)
    reader._project_live_value(
        view.execution_id, "lifecycle.b06-current-state.v2", lineage,
        head_sequence=stream.head_sequence, head_transaction_sha256=stream.head_transaction_sha256,
        builder=lambda _previous: published,
    )


@contextmanager
def step_result_candidate(controller, prepared, **kwargs):
    from .step_preparation_phase import _active_preparation

    if _active_result.get() is not None or _active_preparation.get() is not None:
        raise LifecycleAuthorizationError("nested Step result phases are not allowed")
    candidate = StepResultCandidate(controller, prepared, **kwargs)
    token = _active_result.set(candidate)
    candidate.active = True
    try:
        yield candidate
    finally:
        candidate.active = False
        _active_result.reset(token)
        candidate.operations.clear()
        candidate.accounting_operations = ()
        candidate.cursor = candidate.initial_cursor = candidate.accounting_cursor = None
        candidate.close_proposal = candidate.accounting = None
        candidate.verified_publication = None
        candidate.verified_close_verifier = None
        candidate.prepared = candidate.controller = candidate.governor = candidate.writer = None
        candidate.view = candidate.lease_fence = None
