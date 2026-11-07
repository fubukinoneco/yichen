"""One fixed preparation candidate, with no dispatch authority before publication."""
from __future__ import annotations

import asyncio
from contextlib import contextmanager
from contextvars import ContextVar
from threading import get_ident

from .contracts import TaskLifecycleState, TaskPhase, canonical_sha256
from .lifecycle import LifecycleAuthorizationError, LifecycleConflictError, PerTaskMutationProposal


_active_preparation: ContextVar[StepPreparationCandidate | None] = ContextVar(
    "workbench_step_preparation_candidate", default=None
)
PREPARATION_OPERATION = "b05.step.prepare_phase"


def _owner():
    try:
        task = asyncio.current_task()
    except RuntimeError:
        task = None
    return get_ident(), task


def current_preparation_candidate(reader, execution_id):
    candidate = _active_preparation.get()
    if candidate is None:
        return None
    candidate.assert_owner()
    if candidate.controller._reader is not reader or candidate.view.execution_id != execution_id:
        raise LifecycleAuthorizationError("preparation candidate crossed lifecycle ownership")
    return candidate


def active_preparation_candidate(governor, execution_id):
    candidate = current_preparation_candidate(governor._reader, execution_id)
    if candidate is not None and candidate.governor is not governor:
        raise LifecycleAuthorizationError("preparation candidate crossed budget ownership")
    return candidate


def preparation_command_binding(candidate, proposals):
    return candidate.command_id, PREPARATION_OPERATION, {
        "schema_version": "2.0",
        "phase_id": candidate.authority.phase_id,
        "predecessor_head_sequence": candidate.view.head_sequence,
        "predecessor_head_transaction_sha256": candidate.view.head_transaction_sha256,
        "operations": [{
            "authority_ref": proposal.authority_ref,
            "operation": proposal.operation,
            "facts": [{"event_type": fact.event_type,
                       "event_sha256": fact.payload["event_sha256"]}
                      for fact in proposal.facts],
        } for proposal in proposals],
    }


class StepPreparationCandidate:
    def __init__(self, controller, *, intent, projection, command_id, semantic_digest,
                 lease_owner_ref, occurred_at_unix_ms):
        from .budget import BudgetGovernor
        from .leases import MainSessionLeaseManager, _fence, _verify_lease_renewal_suffix
        from .steps import (
            StepPreparationPhaseAuthorityRef, STEP_PROJECTION_INTENT_EVENT,
            STEP_PROJECTION_PREPARED_EVENT,
        )

        governor, writer = controller._budget, controller._writer
        if (type(governor) is not BudgetGovernor or type(writer) is not MainSessionLeaseManager
                or governor._writer is not writer or governor._reader is not controller._reader):
            raise LifecycleAuthorizationError("preparation phase requires its composed domain owners")
        governor._require_composed()
        self.controller, self.governor, self.writer = controller, governor, writer
        self.view, self.cursor = governor._read_projection_cursor(intent.execution_id)
        self.initial_cursor = self.cursor
        self.lease_fence = _fence(self.view)
        if (self.view.task_execution.lifecycle_state is not TaskLifecycleState.ACTIVE
                or self.lease_fence.lease_owner_ref != lease_owner_ref
                or self.lease_fence.session_id != intent.session_id
                or self.lease_fence.lease_id != intent.lease_id
                or self.view.generation != intent.generation
                or not _verify_lease_renewal_suffix(
                    controller._reader, execution_id=intent.execution_id,
                    predecessor_sequence=intent.source_b04_head_sequence,
                    predecessor_sha256=intent.source_b04_head_transaction_sha256,
                    successor=self.view)):
            raise LifecycleConflictError("preparation candidate source changed")
        self.intent, self.projection = intent, projection
        self.command_id, self.semantic_digest = command_id, semantic_digest
        self.lease_owner_ref, self.occurred_at_unix_ms = lease_owner_ref, occurred_at_unix_ms
        self.owner, self.active = _owner(), False
        self.publishing = self.published = False
        self.budget_operation = self.budget_scope = self.prepared = self.grant = None
        self.verified_publication = self.verified_b05_verifier = None
        self.state = controller._codec.read_fold(controller._reader, intent.execution_id)
        self.chain = self.state
        self.b05_facts, self.b05_items = [], []
        intent_sha256 = canonical_sha256(intent)
        self.authority = StepPreparationPhaseAuthorityRef(
            phase_id="step-preparation-" + canonical_sha256([
                intent.execution_id, intent.step_id, self.view.head_transaction_sha256,
                intent_sha256, projection.prepared.record_sha256,
            ])[:48],
            predecessor_b04_sequence=self.view.head_sequence,
            predecessor_b04_transaction_sha256=self.view.head_transaction_sha256,
            intent_sha256=intent_sha256,
            projection_prepared_ref=projection.prepared.projection_prepared_ref,
            record_sha256=projection.prepared.record_sha256,
            authority_artifact=projection.authority_artifact,
        )
        catalog = intent.tool_authority.task_catalog_ref
        self._append_b05(STEP_PROJECTION_INTENT_EVENT, intent,
                         () if catalog is None else (catalog.catalog_artifact,))
        self._append_b05(STEP_PROJECTION_PREPARED_EVENT, projection,
                         (projection.authority_artifact,))

    def assert_owner(self):
        if not self.active or _active_preparation.get() is not self or self.owner != _owner():
            raise LifecycleAuthorizationError("preparation candidate owner expired or changed")

    def _append_b05(self, event_type, body, artifacts=()):
        from .main_agent import _synthetic_record
        from .planning import advance_fold_for_fact, basis_from_view

        codec = self.controller._codec
        fact = codec.make_fact(
            event_type=event_type, body=body, command_id=self.command_id,
            command_payload_sha256=self.semantic_digest,
            basis=basis_from_view(self.view, self.lease_fence), previous_state=self.chain,
            artifact_refs=artifacts,
        )
        item = codec.decode_record(
            _synthetic_record(fact=fact, view=self.view, event_index=len(self.b05_facts)),
            prior_event_sources=(self.state.decoded_events, self.b05_items),
            artifact_store=self.controller._reader.task_store,
        )
        self.b05_facts.append(fact)
        self.b05_items.append(item)
        self.chain = advance_fold_for_fact(self.chain, fact, generation=self.view.generation)

    def accept_budget_operation(self, proposal, scope):
        from .leases import _main_session_fenced_verification_scope

        self.assert_owner()
        if (self.publishing or self.budget_operation is not None
                or proposal.operation != "budget.step-grant" or scope.cursor is not self.cursor):
            raise LifecycleAuthorizationError("preparation accepts exactly one Step grant")
        verifier = self.governor._production_verifier
        with verifier._replay_verification_scope(scope), _main_session_fenced_verification_scope():
            if not verifier(proposal, self.view) or scope.accepted_cursor is None:
                raise LifecycleAuthorizationError("preparation budget grant was not verified")
        self.budget_operation, self.budget_scope = proposal, scope
        self.cursor = scope.accepted_cursor

    def accept_prepared(self, prepared):
        from .steps import STEP_PREPARED_EVENT, StepPreparedEventData

        self.assert_owner()
        if self.prepared is not None or prepared.projection_prepared_authority != self.authority:
            raise LifecycleAuthorizationError("preparation Step is foreign or duplicated")
        self.prepared = prepared
        self._append_b05(STEP_PREPARED_EVENT, StepPreparedEventData(prepared=prepared))

    def publish(self):
        from .main_agent import B05DomainVerifier

        self.assert_owner()
        if self.publishing or self.published or self.budget_operation is None:
            raise LifecycleConflictError("preparation publication is unavailable")
        if (self.grant is None
                or self.grant.allows_step_execution != (self.prepared is not None)
                or (self.prepared is not None and self.prepared.budget_grant != self.grant)
                or (self.prepared is None and self.grant.reservation_id is not None)):
            raise LifecycleAuthorizationError("preparation decision and Step publication disagree")
        lifecycle = self.controller._reader
        if not self.controller._context.verify_step_projection_intent(self.intent):
            raise LifecycleConflictError("preparation semantic inputs changed before publication")
        proposal = PerTaskMutationProposal(
            authority_ref=self.controller._authority_ref, operation=PREPARATION_OPERATION,
            task_phase=TaskPhase.EXECUTING, facts=tuple(self.b05_facts),
            occurred_at_unix_ms=self.occurred_at_unix_ms,
        )
        verifier = lifecycle._domain_mutation_verifiers.get(self.controller._authority_ref)
        if type(verifier) is not B05DomainVerifier or not verifier(proposal, self.view):
            raise LifecycleAuthorizationError("preparation B05 candidate was not verified")
        if (lifecycle._domain_mutation_verifiers.get(self.governor._authority_ref)
                is not self.governor._production_verifier
                or self.budget_scope.accepted_cursor is not self.cursor):
            raise LifecycleAuthorizationError("preparation budget authority changed")
        proposals = (proposal, self.budget_operation)
        self.verified_b05_verifier = verifier
        self.verified_publication = (lifecycle, proposals)
        self.publishing = True
        try:
            result = self.writer._commit_step_preparation_candidate(self, proposals=proposals)
        except Exception:
            command_id, operation, payload = preparation_command_binding(self, proposals)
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
        from .step_result_phase import _publish_accepted_budget_cursor

        _publish_accepted_budget_cursor(self.governor, self.view, self.initial_cursor, self.cursor)
        return result


@contextmanager
def step_preparation_candidate(controller, **kwargs):
    from .step_result_phase import active_result_candidate

    if _active_preparation.get() is not None or active_result_candidate(
        controller._budget, kwargs["intent"].execution_id
    ) is not None:
        raise LifecycleAuthorizationError("Step phases cannot nest")
    candidate = StepPreparationCandidate(controller, **kwargs)
    token = _active_preparation.set(candidate)
    candidate.active = True
    try:
        yield candidate
    finally:
        candidate.active = False
        _active_preparation.reset(token)
        candidate.cursor = candidate.initial_cursor = candidate.budget_scope = None
        candidate.b05_facts.clear()
        candidate.b05_items.clear()
        candidate.verified_publication = None


def prepare_step_phase(controller, *, execution_id, plan_item_ref, step_id,
                       semantic_digest, command_id, lease_owner_ref, occurred_at_unix_ms,
                       tool_disclosure_intent, child_allocation_guidance):
    from . import steps as s
    from .contracts import Step, StepState
    from .generated_digests import create_with_digests
    from .leases import _main_session_checkpoint

    context = controller._context
    if not context.production_composition_ready(reader=controller._reader):
        raise s.B05DormantError("production preparation requires the fixed B07 phase owner")
    state = controller._codec.read_fold(controller._reader, execution_id)
    view = controller._reader.read_lifecycle_view(execution_id)
    plan = s.latest_plan_revision(state)
    previous = s._projection_prepared_items(
        state, execution_id=execution_id, generation=view.generation,
        plan_revision_id=plan.plan_revision_id, active_plan_item_id=plan_item_ref,
    )
    if previous:
        if len(previous) == 1:
            grant = controller._budget.durable_step_grant(
                execution_id=execution_id, generation=view.generation,
                plan_revision_id=plan.plan_revision_id, active_plan_item_id=plan_item_ref,
                projection_prepared_ref=previous[0].body.prepared.projection_prepared_ref,
            )
            if grant is not None and not grant.allows_step_execution:
                raise s.B05StepBudgetRefused("the durable preparation decision refused execution")
        raise s.B05ConflictError("legacy partial preparation requires explicit closure, not a fresh grant")
    # Compaction may perform real model work. It completes before this candidate
    # obtains its source cut, creates artifacts, or enters a publication scope.
    intent = context.prepare_step_projection_intent(
        execution_id, active_plan_item_id=plan_item_ref, step_id=step_id,
        tool_disclosure_intent=tool_disclosure_intent,
        child_allocation_guidance=child_allocation_guidance,
    )
    if intent.step_id != step_id or intent.active_plan_item_id != plan_item_ref:
        raise s.B05ConflictError("preparation authority returned a foreign Step")
    projection = context.build_step_preparation_candidate(intent)
    _main_session_checkpoint(execution_id)
    with step_preparation_candidate(
        controller, intent=intent, projection=projection, command_id=command_id,
        semantic_digest=semantic_digest, lease_owner_ref=lease_owner_ref,
        occurred_at_unix_ms=occurred_at_unix_ms,
    ) as candidate:
        view = candidate.view
        request = s.step_budget_request_from_projection_prepared(
            projection, candidate.authority,
            b04_head_sequence=view.head_sequence,
            b04_head_transaction_sha256=view.head_transaction_sha256,
        )
        grant = controller._budget.grant_step(request)
        candidate.grant = grant
        if not grant.allows_step_execution:
            candidate.publish()
            raise s.B05StepBudgetRefused("the durable preparation decision refused execution")
        record, route = projection.prepared, projection.prepared.route
        activation = s.TaskActivationSnapshot(
            execution_id=execution_id, plan_revision_id=intent.plan_revision_id,
            plan_sha256=intent.plan_sha256, plan_revision=intent.plan_revision,
            active_plan_item_id=plan_item_ref,
            main_agent_owner_sha256=canonical_sha256(view.main_agent.identity.as_ref()),
            session_id=intent.session_id, lease_id=intent.lease_id,
            generation=view.generation, b04_head_sequence=view.head_sequence,
            b04_head_transaction_sha256=view.head_transaction_sha256,
            admission_request_sha256=intent.admission_request_sha256,
        )
        step = Step(
            schema_version="2.0", step_id=step_id, owner=s._owner(view.task_execution),
            session_id=intent.session_id, generation=view.generation,
            sequence=len(s._prepared_events(candidate.state)) + 1,
            state=StepState.PREPARED, phase=TaskPhase.EXECUTING,
            plan_revision_id=intent.plan_revision_id, model_option_ref=route.model_option_ref,
            settings_revision=route.settings_revision,
            private_route_fingerprint=route.private_route_fingerprint,
            reasoning_option_ref=route.reasoning_option_ref,
            context_revision=record.projection.context_revision,
            compaction_revision=record.projection.compaction_revision,
            tool_catalog_sha256=route.capability.tool_catalog_sha256,
            capability_envelope_sha256=route.capability.capability_envelope_sha256,
            budget_grant_id=grant.grant_id, unresolved_item_refs=(),
            created_at_unix_ms=occurred_at_unix_ms,
        )
        prepared = create_with_digests(
            s.PreparedStepSnapshot,
            digest_fields=("provider_request_sha256", "frozen_snapshot_sha256"),
            activation=activation, step=step, projection_prepared=projection,
            projection_prepared_authority=candidate.authority, route=route,
            projection_request=record.projection_request, projection=record.projection,
            effective_context=record.effective_context, budget_request=request, budget_grant=grant,
        )
        candidate.accept_prepared(prepared)
        candidate.publish()
        return prepared
