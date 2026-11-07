from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Barrier, Event, current_thread

import pytest

import core.yichen_llm_workbench.v2.lifecycle as lifecycle_module
import core.yichen_llm_workbench.v2.store.projections as projections_module

from core.yichen_llm_workbench.v2.contracts import (
    AgentExecutionOwner,
    ArtifactRef,
    ConsultationDeadlinePolicy,
    ConsultationReply,
    ConsultationRequest,
    InternalBeichenOriginEnvelope,
    OwnerRef,
    TaskLifecycleState,
    TaskPhase,
    TaskOriginEnvelope,
    TaskOriginKind,
    TerminalDisposition,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.leases import MainSessionLeaseManager
from core.yichen_llm_workbench.v2.lifecycle import (
    BarrierDomainEvidence,
    CHILD_CONTROLLER_AUTHORITY_REF,
    CANCEL_INTENT_EVENT,
    ConsultationDeliveryEffectStartRequest,
    ConsultationObligationEvidence,
    DomainMutationFact,
    EFFECT_START_RECEIPT_EVENT,
    EffectStartAuthorityRegistration,
    EffectStartReceipt,
    EffectStartSinkClaim,
    FinalizationBlockedError,
    LifecycleAuthorizationError,
    LifecycleCommandConflictError,
    LifecycleConflictError,
    LifecycleController,
    PerTaskMutationProposal,
)
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog
from core.yichen_llm_workbench.v2.store import TaskExecutionStore
from tests.yichen_llm_workbench.v2.test_admission import (
    _complete_store_startup_handoff,
    _controller,
    _origin,
    _request,
)


def _beichen_origin() -> TaskOriginEnvelope:
    owner = OwnerRef(owner_namespace="person/workbench", owner_id="owner-1")
    return TaskOriginEnvelope(
        envelope_kind="trusted_task_origin",
        origin_kind=TaskOriginKind.BEICHEN,
        owner=owner,
        caller_ref="beichen-caller",
        authenticated=True,
        authentication_context_ref="beichen-auth-1",
        beichen_consultation_allowed=True,
    )


def _active_task(root: Path, *, beichen: bool = False, key: str = "submit-1"):
    controller, task_store, _allocator, scheduler = _controller(
        root,
        catalog=NameCatalog.load_managed(),
    )
    origin = _beichen_origin() if beichen else _origin()
    response = controller.submit(_request(key=key), origin=origin)
    assert response.execution_id is not None
    leases = MainSessionLeaseManager(task_store, wall_clock=lambda: 1_777_000_000_000)
    _complete_store_startup_handoff(task_store)
    fence = scheduler.dispatch_next(
        leases,
        lease_owner_ref="worker-1",
        observed_wall_clock_unix_ms=1_777_000_000_000,
    )
    assert fence is not None
    return response.execution_id, task_store, scheduler, leases, fence


def _consultation(
    view,
    *,
    request_id: str = "consultation-1",
    on_timeout: str = "block_with_evidence",
) -> ConsultationRequest:
    answer_schema = {
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "required": ["decision"],
        "properties": {"decision": {"type": "string"}},
        "additionalProperties": False,
    }
    return ConsultationRequest(
        schema_version="2.0",
        envelope_visibility="internal",
        request_id=request_id,
        task_execution_id=view.execution_id,
        origin=InternalBeichenOriginEnvelope(
            envelope_kind="internal_beichen_origin",
            origin_kind=TaskOriginKind.BEICHEN,
            owner=view.task_execution.owner,
            caller_ref=view.task_execution.origin.caller_ref,
            authenticated=True,
            consultation_allowed=True,
            authentication_context_ref=(
                view.task_execution.origin.authentication_context_ref
            ),
        ),
        requested_by=AgentExecutionOwner(
            task_execution_id=view.execution_id,
            identity=view.main_agent.identity,
            parent_main_agent=None,
            assignment_id=None,
        ),
        generation_fence=view.generation,
        question="Which durable option should be selected?",
        blocking_reason="The task cannot proceed without this authority decision.",
        known_facts=(),
        attempted_evidence=(),
        requested_answer_schema=answer_schema,
        answer_schema_sha256=canonical_sha256(answer_schema),
        deadline_policy=ConsultationDeadlinePolicy(
            reply_deadline_unix_ms=1_777_000_010_000,
            on_timeout=on_timeout,
            default_resolution_summary="No answer was available before the deadline.",
        ),
        child_barrier_closed=True,
        in_flight_tool_attempts=0,
        created_at_unix_ms=1_777_000_000_100,
    )


def _obligation_verifier(request: ConsultationRequest, view):
    return ConsultationObligationEvidence.create(
        request_id=request.request_id,
        task_execution_id=request.task_execution_id,
        generation=view.generation,
        source_authority="b05.obligations",
        source_sequence=view.head_sequence,
        observed_at_unix_ms=request.created_at_unix_ms,
    )


class _ConsultationDeliverySink:
    def __init__(self) -> None:
        self.claims: dict[str, EffectStartSinkClaim] = {}
        self.claim_count = 0
        self.before_claim = None

    def ensure_started_once(self, claim_request):
        if self.before_claim is not None:
            self.before_claim()
        request = claim_request.request
        existing = self.claims.get(request.idempotency_key)
        if existing is not None:
            return existing
        receipt_payload = {
            "outbox_ref": request.outbox_ref,
            "request_sha256": claim_request.request_sha256,
            "trusted_now_unix_ms": claim_request.trusted_now_unix_ms,
            "authorization_deadline_unix_ms": (
                claim_request.authorization_deadline_unix_ms
            ),
        }
        claim = EffectStartSinkClaim(
            authority_ref=request.authority_ref,
            kind=request.kind,
            task_execution_id=request.task_execution_id,
            idempotency_key=request.idempotency_key,
            authorization_payload_sha256=(
                claim_request.authorization_payload_sha256
            ),
            authorized_head_transaction_sha256=(
                claim_request.authorized_head_transaction_sha256
            ),
            authorized_sequence=claim_request.authorized_sequence,
            authorized_generation=claim_request.authorized_generation,
            trusted_now_unix_ms=claim_request.trusted_now_unix_ms,
            authorization_deadline_unix_ms=(
                claim_request.authorization_deadline_unix_ms
            ),
            request_sha256=claim_request.request_sha256,
            sink_claim_ref=f"claim-{request.outbox_ref}",
            sink_claim_receipt=receipt_payload,
            sink_claim_sha256=canonical_sha256(receipt_payload),
            started_at_unix_ms=1_777_000_000_150,
        )
        self.claims[request.idempotency_key] = claim
        self.claim_count += 1
        return claim


def _consultation_lifecycle(
    task_store,
    scheduler=None,
    *,
    effect_sink: _ConsultationDeliverySink | None = None,
) -> LifecycleController:
    effect_authorities = {}
    if effect_sink is not None:
        effect_authorities["b05.consultation_delivery"] = (
            EffectStartAuthorityRegistration(
                authority_ref="b05.consultation_delivery",
                kind="consultation_delivery",
                intent_verifier=lambda delivery, context: (
                    context.lifecycle_view.open_consultation is not None
                    and delivery.request_id
                    == context.lifecycle_view.open_consultation.request_id
                    and delivery.outbox_ref == "consultation-outbox-1"
                ),
                sink=effect_sink,
            )
        )
    return LifecycleController(
        task_store,
        consultation_obligation_verifiers={
            "b05.obligations": _obligation_verifier,
        },
        consultation_reply_verifier=lambda reply, request, current: (
            reply.task_execution_id == current.execution_id
            and reply.request_id == request.request_id
            and reply.origin == request.origin
        ),
        effect_start_authorities=effect_authorities,
        queue_notifier=scheduler,
    )


def test_cancel_intent_is_first_durable_fact_and_blocks_dispatch(tmp_path: Path) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    lifecycle = LifecycleController(task_store, queue_notifier=scheduler)
    view = lifecycle.request_cancel(
        response.execution_id,
        command_id="cancel-1",
        reason="Caller requested cancellation.",
        requested_by="caller-1",
        occurred_at_unix_ms=1_777_000_000_100,
    )
    assert view.cancel_intent_recorded
    assert view.cancel_reason == "Caller requested cancellation."
    assert view.cancel_requested_by == "caller-1"
    assert view.generation == 1
    assert view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
    assert not view.occupies_slot
    transaction = task_store.read_transactions(response.execution_id)[-1]
    assert transaction.events[0].event_type == "lifecycle.cancel_intent"
    leases = MainSessionLeaseManager(task_store, wall_clock=lambda: 1_777_000_000_100)
    _complete_store_startup_handoff(task_store)
    snapshot = scheduler.snapshot()
    assert snapshot.queued_execution_ids == ()
    assert snapshot.closing_execution_ids == (response.execution_id,)
    assert scheduler.dispatch_next(leases, lease_owner_ref="worker-1") is None


def test_read_scope_reuses_exact_lifecycle_and_domain_lineage(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    execution_id, task_store, _scheduler, _leases, _fence = _active_task(tmp_path)
    lifecycle = LifecycleController(task_store)
    projection_folds = 0
    domain_conversions = 0
    original_full_build = projections_module._build_task_projection_fold_state
    original_domain_conversion = (
        LifecycleController._build_unfiltered_domain_event_view
    )

    def counted_full_build(*args, **kwargs):
        nonlocal projection_folds
        projection_folds += 1
        return original_full_build(*args, **kwargs)

    def counted_domain_conversion(controller, *args, **kwargs):
        nonlocal domain_conversions
        domain_conversions += 1
        return original_domain_conversion(controller, *args, **kwargs)

    monkeypatch.setattr(
        projections_module,
        "_build_task_projection_fold_state",
        counted_full_build,
    )
    monkeypatch.setattr(
        LifecycleController,
        "_build_unfiltered_domain_event_view",
        counted_domain_conversion,
    )

    # This fixture has no live epoch, so each cold scope builds once; reads
    # within a scope and its committed mutation still reuse the fold.
    with task_store.read_scope(execution_id):
        first = lifecycle.read_lifecycle_view(execution_id)
        assert lifecycle.read_lifecycle_view(execution_id) is first
        unfiltered = lifecycle.read_domain_events(execution_id)
        assert lifecycle.read_domain_events(execution_id) is unfiltered
        lifecycle.read_domain_events(execution_id, event_types=())
        assert projection_folds == 1
        assert domain_conversions == 1

        cancelling = lifecycle.request_cancel(
            execution_id,
            command_id="scope-lineage-cancel",
            reason="Verify mutation invalidation.",
            requested_by="test",
            occurred_at_unix_ms=1_777_000_000_100,
        )
        assert cancelling.head_sequence > first.head_sequence
        assert lifecycle.read_lifecycle_view(execution_id) is cancelling
        next_domain = lifecycle.read_domain_events(execution_id)
        assert next_domain.head_sequence == cancelling.head_sequence
        assert lifecycle.read_domain_events(execution_id) is next_domain
        # The fenced mutation advances the already verified projection fold
        # incrementally and republishes that exact successor into this scope;
        # reading lifecycle/domain views must not replay the whole ledger.
        assert projection_folds == 1
        assert domain_conversions == 2

    with task_store.read_scope(execution_id):
        lifecycle.read_lifecycle_view(execution_id)
        lifecycle.read_domain_events(execution_id)
    assert projection_folds == 2
    assert domain_conversions == 3

    fresh_store = TaskExecutionStore(tmp_path)
    fresh_lifecycle = LifecycleController(fresh_store)
    with fresh_store.read_scope(execution_id):
        fresh_lifecycle.read_lifecycle_view(execution_id)
        fresh_lifecycle.read_domain_events(execution_id)
    assert projection_folds == 3
    assert domain_conversions == 4


def test_observation_projection_and_lifecycle_share_verified_replay(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    execution_id, task_store, _scheduler, _leases, _fence = _active_task(tmp_path)
    lifecycle = LifecycleController(task_store)

    def unexpected_fold(*_args, **_kwargs):
        pytest.fail("lifecycle repeated an already verified projection fold")

    with task_store.read_scope(execution_id):
        projection, _inbox = task_store.read_projections(execution_id)
        monkeypatch.setattr(lifecycle_module, "fold_task_projections", unexpected_fold)
        view = lifecycle.read_lifecycle_view(execution_id)
        assert view.task_execution == projection.task_execution
        assert view.head_sequence == projection.last_sequence
        assert lifecycle.read_lifecycle_view(execution_id) is view


def test_cancelling_requires_typed_controller_closure_before_finalizing(
    tmp_path: Path,
) -> None:
    execution_id, task_store, _scheduler, _leases, _fence = _active_task(tmp_path)
    lifecycle = LifecycleController(
        task_store,
        barrier_evidence_verifiers={
            domain: (
                lambda supplied, current, expected=domain: (
                    supplied.domain == expected
                    and supplied.task_execution_id == current.execution_id
                    and supplied.generation == current.generation
                )
            )
            for domain in ("child", "tool")
        },
    )
    cancelled = lifecycle.request_cancel(
        execution_id,
        command_id="cancel-for-controller-closure",
        reason="Caller requested cancellation.",
        requested_by="caller-1",
        occurred_at_unix_ms=1_777_000_000_100,
    )
    for index, domain in enumerate(("child", "tool"), start=1):
        lifecycle.record_barrier_evidence(
            BarrierDomainEvidence(
                domain=domain,
                task_execution_id=execution_id,
                generation=cancelled.generation,
                source_authority=f"{domain}.owner",
                source_sequence=index,
                closed=True,
                open_obligation_refs=(),
                evidence_sha256=canonical_sha256(
                    {"domain": domain, "generation": cancelled.generation}
                ),
                observed_at_unix_ms=1_777_000_000_100 + index,
            ),
            command_id=f"cancel-barrier-{domain}",
        )

    with pytest.raises(FinalizationBlockedError, match="controller terminal closure"):
        lifecycle.enter_finalizing(
            execution_id,
            command_id="cancel-finalize-too-early",
            occurred_at_unix_ms=1_777_000_000_150,
        )

    closed = lifecycle.record_controller_terminal_closure(
        execution_id,
        disposition=TerminalDisposition.CANCELLED,
        reason_code="caller.cancelled",
        reason="Caller requested cancellation.",
        plan_revision_id=None,
        plan_sha256=None,
        command_id="controller-cancel-closure",
        occurred_at_unix_ms=1_777_000_000_160,
    )
    assert closed.controller_terminal_closure is not None
    assert closed.controller_terminal_closure.disposition is TerminalDisposition.CANCELLED
    finalizing = lifecycle.enter_finalizing(
        execution_id,
        command_id="cancel-finalize-after-closure",
        occurred_at_unix_ms=1_777_000_000_170,
    )
    assert finalizing.task_execution.lifecycle_state is TaskLifecycleState.FINALIZING


def test_waiting_releases_slot_reply_requeues_and_reacquire_advances_generation(
    tmp_path: Path,
) -> None:
    execution_id, task_store, scheduler, _leases, first = _active_task(
        tmp_path, beichen=True
    )
    lifecycle = _consultation_lifecycle(task_store, scheduler)
    active = lifecycle.read_lifecycle_view(execution_id)
    request = _consultation(active)
    clock = {"now": request.created_at_unix_ms}
    leases = MainSessionLeaseManager(
        task_store,
        wall_clock=lambda: clock["now"],
        lifecycle_controller=lifecycle,
    )
    waiting = leases.enter_waiting(
        request,
        command_id="wait-1",
        obligation_authority_ref="b05.obligations",
        expected_head_transaction_sha256=active.head_transaction_sha256,
        lease_fence=first,
        lease_owner_ref="worker-1",
    )
    assert waiting.task_execution.lifecycle_state is TaskLifecycleState.WAITING_FOR_BEICHEN
    assert not waiting.occupies_slot and waiting.current_session is None
    assert waiting.open_consultation == request
    assert waiting.open_consultation_obligation_evidence is not None
    assert any(session.state.value == "released" for session in waiting.agent_sessions)

    reply = ConsultationReply(
        schema_version="2.0",
        envelope_visibility="internal",
        request_id=request.request_id,
        task_execution_id=execution_id,
        origin=request.origin,
        generation_fence=request.generation_fence,
        answer_schema_sha256=request.answer_schema_sha256,
        answer={"decision": "continue"},
        resolution_summary="Continue with the durable option.",
        replied_at_unix_ms=1_777_000_000_200,
    )
    untrusted_lifecycle = LifecycleController(
        task_store,
        consultation_obligation_verifiers={
            "b05.obligations": _obligation_verifier,
        },
        queue_notifier=scheduler,
    )
    with pytest.raises(LifecycleAuthorizationError, match="no registered verifier"):
        MainSessionLeaseManager(
            task_store,
            lifecycle_controller=untrusted_lifecycle,
            wall_clock=lambda: reply.replied_at_unix_ms,
        ).requeue_from_reply(
            reply,
            command_id="reply-unverified",
        )
    clock["now"] = reply.replied_at_unix_ms
    queued = leases.requeue_from_reply(
        reply,
        command_id="reply-1",
    )
    assert queued.task_execution.lifecycle_state is TaskLifecycleState.QUEUED
    assert queued.open_consultation is None and not queued.occupies_slot
    assert scheduler.snapshot().queued_execution_ids == (execution_id,)
    second = scheduler.dispatch_next(
        leases,
        lease_owner_ref="worker-2",
        observed_wall_clock_unix_ms=1_777_000_000_300,
    )
    assert second is not None
    assert second.generation == first.generation + 1


def test_consultation_request_id_is_scoped_per_task_main_not_global(tmp_path: Path) -> None:
    first_id, first_store, _first_scheduler, _first_leases, first_fence = _active_task(
        tmp_path / "first", beichen=True
    )
    second_id, second_store, _second_scheduler, _second_leases, second_fence = _active_task(
        tmp_path / "second", beichen=True
    )
    first_lifecycle = _consultation_lifecycle(first_store)
    second_lifecycle = _consultation_lifecycle(second_store)
    first_view = first_lifecycle.read_lifecycle_view(first_id)
    second_view = second_lifecycle.read_lifecycle_view(second_id)
    first_request = _consultation(first_view, request_id="same-id")
    second_request = _consultation(second_view, request_id="same-id")
    first = MainSessionLeaseManager(
        first_store,
        lifecycle_controller=first_lifecycle,
        wall_clock=lambda: first_request.created_at_unix_ms,
    ).enter_waiting(
        first_request,
        command_id="wait-first",
        obligation_authority_ref="b05.obligations",
        expected_head_transaction_sha256=first_view.head_transaction_sha256,
        lease_fence=first_fence,
        lease_owner_ref="worker-1",
    )
    second = MainSessionLeaseManager(
        second_store,
        lifecycle_controller=second_lifecycle,
        wall_clock=lambda: second_request.created_at_unix_ms,
    ).enter_waiting(
        second_request,
        command_id="wait-second",
        obligation_authority_ref="b05.obligations",
        expected_head_transaction_sha256=second_view.head_transaction_sha256,
        lease_fence=second_fence,
        lease_owner_ref="worker-1",
    )
    assert first.open_consultation.request_id == second.open_consultation.request_id


def test_finalization_barrier_fails_closed_until_all_verified_domains(tmp_path: Path) -> None:
    execution_id, task_store, _scheduler, _leases, _fence = _active_task(tmp_path)
    unconfigured = LifecycleController(task_store)
    with pytest.raises(FinalizationBlockedError, match="child"):
        unconfigured.enter_finalizing(
            execution_id,
            command_id="finalize-too-early",
            occurred_at_unix_ms=1_777_000_000_100,
        )

    lifecycle = LifecycleController(
        task_store,
        barrier_evidence_verifiers={
            domain: (
                lambda supplied, current, expected=domain: (
                    supplied.domain == expected
                    and supplied.source_authority == f"{expected}.owner"
                    and supplied.task_execution_id == current.execution_id
                )
            )
            for domain in ("child", "tool")
        },
    )

    for index, domain in enumerate(("child", "tool"), start=1):
        view = lifecycle.read_lifecycle_view(execution_id)
        evidence = BarrierDomainEvidence(
            domain=domain,
            task_execution_id=execution_id,
            generation=view.generation,
            source_authority=f"{domain}.owner",
            source_sequence=index,
            closed=True,
            open_obligation_refs=(),
            evidence_sha256=canonical_sha256({"domain": domain, "closed": True}),
            observed_at_unix_ms=1_777_000_000_100 + index,
        )
        if domain == "child":
            with pytest.raises(LifecycleAuthorizationError):
                unconfigured.record_barrier_evidence(
                    evidence,
                    command_id="unverified-child",
                )
        lifecycle.record_barrier_evidence(
            evidence,
            command_id=f"barrier-{domain}",
        )
    finalizing = lifecycle.enter_finalizing(
        execution_id,
        command_id="finalize-1",
        occurred_at_unix_ms=1_777_000_000_200,
    )
    assert finalizing.task_execution.lifecycle_state is TaskLifecycleState.FINALIZING
    assert finalizing.occupies_slot


def test_domain_mutation_is_typed_lease_fenced_idempotent_and_queryable(
    tmp_path: Path,
) -> None:
    execution_id, task_store, _scheduler, _leases, fence = _active_task(tmp_path)
    lifecycle = LifecycleController(
        task_store,
        domain_mutation_verifiers={
            "b05.plan": lambda proposal, _view: all(
                fact.event_type.startswith("planning.") for fact in proposal.facts
            )
        },
    )
    assert not hasattr(lifecycle, "apply_per_task_mutation")
    with pytest.raises(ValueError, match="protected B04"):
        DomainMutationFact(event_type="lease.renew", payload={})
    with pytest.raises(ValueError, match="protected B04"):
        DomainMutationFact(event_type=EFFECT_START_RECEIPT_EVENT, payload={})

    manager = MainSessionLeaseManager(
        task_store,
        wall_clock=lambda: 1_777_000_000_001,
        lifecycle_controller=lifecycle,
    )
    original = lifecycle.read_lifecycle_view(execution_id)
    artifact = ArtifactRef(
        artifact_ref="artifact-plan-1",
        sha256="a" * 64,
        media_type="application/json",
        size_bytes=2,
    )
    proposal = PerTaskMutationProposal(
        authority_ref="b05.plan",
        operation="plan_commit",
        task_phase=TaskPhase.PLANNING,
        current_plan_revision_id="plan-1",
        facts=(
            DomainMutationFact(
                event_type="planning.revision_committed",
                payload={"revision": 1},
                artifact_refs=(artifact,),
            ),
        ),
        occurred_at_unix_ms=1_777_000_000_001,
    )
    first = manager.apply_fenced_domain_mutation(
        execution_id,
        expected_head_transaction_sha256=original.head_transaction_sha256,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="plan-command-1",
        proposal=proposal,
        observed_wall_clock_unix_ms=1_777_000_000_001,
    )
    assert first.task_execution.goal == original.task_execution.goal
    assert first.main_agent.identity == original.main_agent.identity
    assert first.current_session == original.current_session
    stream = lifecycle.read_domain_events(
        execution_id,
        event_types=("planning.revision_committed",),
    )
    assert stream.events[0].artifact_refs == (artifact,)

    next_fence = fence.model_copy(update={"ledger_sequence": first.head_sequence})
    second_proposal = proposal.model_copy(
        update={
            "operation": "progress_commit",
            "task_phase": TaskPhase.EXECUTING,
            "facts": (
                DomainMutationFact(
                    event_type="planning.progress_committed",
                    payload={"revision": 2},
                ),
            ),
            "occurred_at_unix_ms": 1_777_000_000_002,
        }
    )
    second = manager.apply_fenced_domain_mutation(
        execution_id,
        expected_head_transaction_sha256=first.head_transaction_sha256,
        lease_fence=next_fence,
        lease_owner_ref="worker-1",
        command_id="plan-command-2",
        proposal=second_proposal,
        observed_wall_clock_unix_ms=1_777_000_000_002,
    )
    replay = manager.apply_fenced_domain_mutation(
        execution_id,
        expected_head_transaction_sha256=original.head_transaction_sha256,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        command_id="plan-command-1",
        proposal=proposal,
        observed_wall_clock_unix_ms=1_777_000_000_003,
    )
    assert replay.head_sequence == first.head_sequence < second.head_sequence
    with pytest.raises(LifecycleCommandConflictError):
        manager.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=original.head_transaction_sha256,
            lease_fence=fence,
            lease_owner_ref="worker-other",
            command_id="plan-command-1",
            proposal=proposal,
            observed_wall_clock_unix_ms=1_777_000_000_003,
        )
    with pytest.raises(LifecycleConflictError, match="stale"):
        manager.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=original.head_transaction_sha256,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="stale-plan-command",
            proposal=proposal,
            observed_wall_clock_unix_ms=1_777_000_000_003,
        )

    folded = lifecycle.fold_domain_events(
        execution_id,
        event_types=(
            "planning.revision_committed",
            "planning.progress_committed",
        ),
        initial_value={"count": 0},
        reducer=lambda state, _event: {"count": state["count"] + 1},
    )
    assert folded.event_count == 2
    assert folded.folded_value == {"count": 2}


def test_raw_main_lease_proposal_cannot_forge_b08_child_fact(
    tmp_path: Path,
) -> None:
    execution_id, task_store, _scheduler, _leases, fence = _active_task(tmp_path)
    lifecycle = LifecycleController(
        task_store,
        domain_mutation_verifiers={
            CHILD_CONTROLLER_AUTHORITY_REF: lambda _proposal, _view: True
        },
    )
    manager = MainSessionLeaseManager(
        task_store,
        wall_clock=lambda: 1_777_000_000_001,
        lifecycle_controller=lifecycle,
    )
    view = lifecycle.read_lifecycle_view(execution_id)
    before = task_store.read_transactions(execution_id)
    proposal = PerTaskMutationProposal(
        authority_ref=CHILD_CONTROLLER_AUTHORITY_REF,
        operation="spawn_intent",
        facts=(
            DomainMutationFact(
                event_type="b08.spawn.intent",
                payload={"forged": True},
            ),
        ),
        occurred_at_unix_ms=1_777_000_000_001,
    )

    with pytest.raises(LifecycleAuthorizationError, match="private composition"):
        manager.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=view.head_transaction_sha256,
            lease_fence=fence,
            lease_owner_ref="worker-1",
            command_id="forged-b08-fact",
            proposal=proposal,
            observed_wall_clock_unix_ms=1_777_000_000_001,
        )
    assert task_store.read_transactions(execution_id) == before


def test_typed_command_id_binds_payload_and_replays_original_head(tmp_path: Path) -> None:
    execution_id, task_store, _scheduler, _leases, _fence = _active_task(tmp_path)
    lifecycle = LifecycleController(
        task_store,
        barrier_evidence_verifiers={
            "child": lambda supplied, current: (
                supplied.task_execution_id == current.execution_id
            )
        },
    )
    first = lifecycle.request_cancel(
        execution_id,
        command_id="cancel-stable",
        reason="Stop this task.",
        requested_by="caller-1",
        occurred_at_unix_ms=1_777_000_000_100,
    )
    restarted = LifecycleController(task_store)
    replay = restarted.request_cancel(
        execution_id,
        command_id="cancel-stable",
        reason="Stop this task.",
        requested_by="caller-1",
        occurred_at_unix_ms=1_777_000_000_199,
    )
    assert replay.head_sequence == first.head_sequence
    cancel_events = tuple(
        event
        for transaction in task_store.read_transactions(execution_id)
        for event in transaction.events
        if event.event_type == CANCEL_INTENT_EVENT
    )
    assert len(cancel_events) == 1
    assert cancel_events[0].occurred_at_unix_ms == 1_777_000_000_100
    lifecycle.record_barrier_evidence(
        BarrierDomainEvidence(
            domain="child",
            task_execution_id=execution_id,
            generation=first.generation,
            source_authority="child.owner",
            source_sequence=1,
            closed=True,
            open_obligation_refs=(),
            evidence_sha256="b" * 64,
            observed_at_unix_ms=1_777_000_000_101,
        ),
        command_id="later-command",
    )
    assert lifecycle.read_lifecycle_view(execution_id).head_sequence > replay.head_sequence
    with pytest.raises(LifecycleCommandConflictError):
        lifecycle.request_cancel(
            execution_id,
            command_id="cancel-stable",
            reason="A different reason.",
            requested_by="caller-1",
            occurred_at_unix_ms=1_777_000_000_100,
        )
    with pytest.raises(LifecycleCommandConflictError):
        lifecycle.request_cancel(
            execution_id,
            command_id="cancel-stable",
            reason="Stop this task.",
            requested_by="caller-2",
            occurred_at_unix_ms=1_777_000_000_100,
        )


def test_cancel_command_outcome_is_single_writer_truth_under_concurrent_replay(
    tmp_path: Path,
) -> None:
    execution_id, task_store, _scheduler, _leases, _fence = _active_task(tmp_path)
    lifecycle = LifecycleController(task_store)
    barrier = Barrier(2)

    def cancel():
        barrier.wait()
        return lifecycle.request_cancel_outcome(
            execution_id,
            command_id="cancel-concurrent-replay",
            reason="Stop this task concurrently.",
            requested_by="caller-1",
            occurred_at_unix_ms=1_777_000_000_100,
        )

    with ThreadPoolExecutor(max_workers=2) as pool:
        outcomes = tuple(pool.submit(cancel) for _ in range(2))
        first, second = (item.result() for item in outcomes)

    assert sorted((first.replayed, second.replayed)) == [False, True]
    assert first.receipt == second.receipt
    assert first.view == second.view
    assert first.committed_event_types == second.committed_event_types
    transactions = task_store.read_transactions(execution_id)
    command_transactions = tuple(
        transaction
        for transaction in transactions
        if any(
            event.event_type == "lifecycle.command_committed"
            and event.payload.get("command_id") == "cancel-concurrent-replay"
            for event in transaction.events
        )
    )
    assert len(command_transactions) == 1
    assert sum(
        event.event_type == CANCEL_INTENT_EVENT
        for event in command_transactions[0].events
    ) == 1


def test_cancel_reads_current_head_under_the_lifecycle_writer_lock(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    execution_id, task_store, _scheduler, _leases, _fence = _active_task(tmp_path)
    lifecycle = LifecycleController(
        task_store,
        barrier_evidence_verifiers={
            "child": lambda supplied, current: (
                supplied.task_execution_id == current.execution_id
                and supplied.generation == current.generation
            ),
        },
    )
    worker_started = Event()
    cancel_read_started = Event()
    original_read = lifecycle.read_lifecycle_view

    def observed_read(execution_id: str):
        if current_thread().name.startswith("cancel-writer-lock"):
            cancel_read_started.set()
        return original_read(execution_id)

    monkeypatch.setattr(lifecycle, "read_lifecycle_view", observed_read)

    def cancel():
        worker_started.set()
        return lifecycle.request_cancel_outcome(
            execution_id,
            command_id="cancel-after-concurrent-head-write",
            reason="Stop after the current writer commits.",
            requested_by="caller-1",
            occurred_at_unix_ms=1_777_000_000_200,
        )

    with ThreadPoolExecutor(
        max_workers=1,
        thread_name_prefix="cancel-writer-lock",
    ) as pool:
        with (
            task_store._startup_runtime_fence(),
            lifecycle_module._CrossProcessFileLock(
                lifecycle._lock_path(execution_id)
            ),
        ):
            future = pool.submit(cancel)
            assert worker_started.wait(timeout=1.0)
            assert not cancel_read_started.wait(timeout=0.2)
            before = original_read(execution_id)
            lifecycle.record_barrier_evidence(
                BarrierDomainEvidence(
                    domain="child",
                    task_execution_id=execution_id,
                    generation=before.generation,
                    source_authority="child.owner",
                    source_sequence=1,
                    closed=True,
                    open_obligation_refs=(),
                    evidence_sha256=canonical_sha256(
                        {"domain": "child", "head": before.head_sequence}
                    ),
                    observed_at_unix_ms=1_777_000_000_150,
                ),
                command_id="concurrent-head-before-cancel",
            )
        outcome = future.result(timeout=2.0)

    assert cancel_read_started.is_set()
    assert outcome.view.cancel_intent_recorded
    assert outcome.view.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
    assert sum(
        event.event_type == CANCEL_INTENT_EVENT
        for transaction in task_store.read_transactions(execution_id)
        for event in transaction.events
    ) == 1


def test_cancel_command_outcome_conflicts_concurrent_key_reuse(
    tmp_path: Path,
) -> None:
    execution_id, task_store, _scheduler, _leases, _fence = _active_task(tmp_path)
    lifecycle = LifecycleController(task_store)
    barrier = Barrier(2)

    def cancel(reason: str):
        barrier.wait()
        try:
            return lifecycle.request_cancel_outcome(
                execution_id,
                command_id="cancel-concurrent-conflict",
                reason=reason,
                requested_by="caller-1",
                occurred_at_unix_ms=1_777_000_000_100,
            )
        except LifecycleCommandConflictError:
            return "conflict"

    with ThreadPoolExecutor(max_workers=2) as pool:
        futures = (
            pool.submit(cancel, "Stop for reason one."),
            pool.submit(cancel, "Stop for reason two."),
        )
        results = tuple(item.result() for item in futures)

    assert sum(item == "conflict" for item in results) == 1
    committed = tuple(item for item in results if item != "conflict")
    assert len(committed) == 1
    assert committed[0].replayed is False


def test_waiting_requires_injected_durable_obligation_evidence(tmp_path: Path) -> None:
    execution_id, task_store, _scheduler, _leases, fence = _active_task(
        tmp_path, beichen=True
    )
    lifecycle = LifecycleController(task_store)
    active = lifecycle.read_lifecycle_view(execution_id)
    request = _consultation(active)
    with pytest.raises(LifecycleAuthorizationError, match="no registered verifier"):
        MainSessionLeaseManager(
            task_store,
            lifecycle_controller=lifecycle,
            wall_clock=lambda: request.created_at_unix_ms,
        ).enter_waiting(
            request,
            command_id="wait-with-flags-only",
            obligation_authority_ref="b05.obligations",
            expected_head_transaction_sha256=active.head_transaction_sha256,
            lease_fence=fence,
            lease_owner_ref="worker-1",
        )
    assert (
        LifecycleController(task_store)
        .read_lifecycle_view(execution_id)
        .task_execution.lifecycle_state
        is TaskLifecycleState.ACTIVE
    )
    trusted = _consultation_lifecycle(task_store)
    with pytest.raises(LifecycleConflictError, match="writer fence is stale"):
        MainSessionLeaseManager(
            task_store,
            lifecycle_controller=trusted,
            wall_clock=lambda: fence.lease_deadline_unix_ms,
        ).enter_waiting(
            request,
            command_id="wait-expired-owner",
            obligation_authority_ref="b05.obligations",
            expected_head_transaction_sha256=active.head_transaction_sha256,
            lease_fence=fence,
            lease_owner_ref="worker-1",
        )


def test_consultation_deadline_resolves_by_policy_and_notifies_scheduler(
    tmp_path: Path,
) -> None:
    execution_id, task_store, scheduler, _leases, fence = _active_task(
        tmp_path / "block", beichen=True
    )
    lifecycle = _consultation_lifecycle(task_store, scheduler)
    active = lifecycle.read_lifecycle_view(execution_id)
    request = _consultation(active)
    clock = {"now": request.created_at_unix_ms}
    manager = MainSessionLeaseManager(
        task_store,
        lifecycle_controller=lifecycle,
        wall_clock=lambda: clock["now"],
    )
    waiting = manager.enter_waiting(
        request,
        command_id="wait-timeout",
        obligation_authority_ref="b05.obligations",
        expected_head_transaction_sha256=active.head_transaction_sha256,
        lease_fence=fence,
        lease_owner_ref="worker-1",
    )
    clock["now"] = request.deadline_policy.reply_deadline_unix_ms - 1
    with pytest.raises(LifecycleConflictError, match="has not elapsed"):
        manager.expire_consultation(
            execution_id,
            request_id=request.request_id,
            generation=waiting.generation,
            command_id="expire-too-early",
        )
    backfilled_reply = ConsultationReply(
        schema_version="2.0",
        envelope_visibility="internal",
        request_id=request.request_id,
        task_execution_id=execution_id,
        origin=request.origin,
        generation_fence=request.generation_fence,
        answer_schema_sha256=request.answer_schema_sha256,
        answer={"decision": "continue"},
        resolution_summary="This timestamp predates durable receipt.",
        replied_at_unix_ms=request.created_at_unix_ms + 1,
    )
    clock["now"] = request.deadline_policy.reply_deadline_unix_ms + 1
    with pytest.raises(LifecycleConflictError, match="receipt time"):
        manager.requeue_from_reply(
            backfilled_reply,
            command_id="late-backfilled-reply",
        )
    expired = manager.expire_consultation(
        execution_id,
        request_id=request.request_id,
        generation=waiting.generation,
        command_id="expire-block",
    )
    assert expired.task_execution.lifecycle_state is TaskLifecycleState.QUEUED
    assert expired.latest_consultation_timeout is not None
    assert scheduler.snapshot().queued_execution_ids == (execution_id,)
    clock["now"] = 10
    replay = manager.expire_consultation(
        execution_id,
        request_id=request.request_id,
        generation=waiting.generation,
        command_id="expire-block",
    )
    assert replay.head_sequence == expired.head_sequence

    fail_id, fail_store, fail_scheduler, _leases, fail_fence = _active_task(
        tmp_path / "fail", beichen=True, key="submit-fail"
    )
    fail_lifecycle = _consultation_lifecycle(fail_store, fail_scheduler)
    fail_active = fail_lifecycle.read_lifecycle_view(fail_id)
    fail_request = _consultation(
        fail_active,
        request_id="consultation-fail",
        on_timeout="fail_with_evidence",
    )
    fail_clock = {"now": fail_request.created_at_unix_ms}
    fail_manager = MainSessionLeaseManager(
        fail_store,
        lifecycle_controller=fail_lifecycle,
        wall_clock=lambda: fail_clock["now"],
    )
    fail_waiting = fail_manager.enter_waiting(
        fail_request,
        command_id="wait-fail",
        obligation_authority_ref="b05.obligations",
        expected_head_transaction_sha256=fail_active.head_transaction_sha256,
        lease_fence=fail_fence,
        lease_owner_ref="worker-1",
    )
    fail_clock["now"] = fail_request.deadline_policy.reply_deadline_unix_ms
    failed = fail_manager.expire_consultation(
        fail_id,
        request_id=fail_request.request_id,
        generation=fail_waiting.generation,
        command_id="expire-fail",
    )
    assert failed.task_execution.lifecycle_state is TaskLifecycleState.CANCELLING
    assert failed.cancel_intent_recorded and not failed.occupies_slot
    assert fail_scheduler.snapshot().queued_execution_ids == ()
    events = fail_store.read_transactions(fail_id)[-1].events
    assert events[0].event_type == "lifecycle.cancel_intent"
    assert events[1].event_type == "lifecycle.consultation_expired"


def test_verified_reply_and_timeout_have_one_durable_winner(tmp_path: Path) -> None:
    execution_id, task_store, scheduler, _leases, fence = _active_task(
        tmp_path, beichen=True
    )
    lifecycle = _consultation_lifecycle(task_store, scheduler)
    active = lifecycle.read_lifecycle_view(execution_id)
    request = _consultation(active, request_id="consultation-race")
    clock = {"now": request.created_at_unix_ms}
    manager = MainSessionLeaseManager(
        task_store,
        lifecycle_controller=lifecycle,
        wall_clock=lambda: clock["now"],
    )
    waiting = manager.enter_waiting(
        request,
        expected_head_transaction_sha256=active.head_transaction_sha256,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        obligation_authority_ref="b05.obligations",
        command_id="wait-race",
    )
    deadline = request.deadline_policy.reply_deadline_unix_ms
    clock["now"] = deadline
    reply = ConsultationReply(
        schema_version="2.0",
        envelope_visibility="internal",
        request_id=request.request_id,
        task_execution_id=execution_id,
        origin=request.origin,
        generation_fence=request.generation_fence,
        answer_schema_sha256=request.answer_schema_sha256,
        answer={"decision": "continue"},
        resolution_summary="Continue at the deadline.",
        replied_at_unix_ms=deadline,
    )

    def accept_reply():
        try:
            return manager.requeue_from_reply(
                reply,
                command_id="reply-race",
            )
        except LifecycleConflictError:
            return None

    def expire():
        try:
            return manager.expire_consultation(
                execution_id,
                request_id=request.request_id,
                generation=waiting.generation,
                command_id="expire-race",
            )
        except LifecycleConflictError:
            return None

    with ThreadPoolExecutor(max_workers=2) as pool:
        results = tuple(
            future.result()
            for future in (pool.submit(accept_reply), pool.submit(expire))
        )
    assert sum(result is not None for result in results) == 1
    current = lifecycle.read_lifecycle_view(execution_id)
    assert current.open_consultation is None
    assert (current.latest_consultation_reply is None) != (
        current.latest_consultation_timeout is None
    )


@pytest.mark.parametrize("closer", ("reply", "timeout", "cancel"))
def test_consultation_delivery_start_is_linearized_against_resolution(
    tmp_path: Path,
    closer: str,
) -> None:
    execution_id, task_store, scheduler, _leases, fence = _active_task(
        tmp_path,
        beichen=True,
    )
    sink = _ConsultationDeliverySink()
    mutation_session_states: list[bool] = []
    sink.before_claim = lambda: mutation_session_states.append(
        task_store._mutation_session_is_active(execution_id)
    )
    lifecycle = _consultation_lifecycle(
        task_store,
        scheduler,
        effect_sink=sink,
    )
    active = lifecycle.read_lifecycle_view(execution_id)
    request = _consultation(active, request_id=f"consultation-delivery-{closer}")
    clock = {"now": request.created_at_unix_ms}
    manager = MainSessionLeaseManager(
        task_store,
        lifecycle_controller=lifecycle,
        wall_clock=lambda: clock["now"],
    )
    waiting = manager.enter_waiting(
        request,
        expected_head_transaction_sha256=active.head_transaction_sha256,
        lease_fence=fence,
        lease_owner_ref="worker-1",
        obligation_authority_ref="b05.obligations",
        command_id=f"wait-delivery-{closer}",
    )
    assert waiting.current_session is None
    outbox_payload = {
        "request_id": request.request_id,
        "delivery": "beichen",
    }
    delivery = ConsultationDeliveryEffectStartRequest(
        authority_ref="b05.consultation_delivery",
        task_execution_id=execution_id,
        command_id=f"delivery-start-{closer}",
        idempotency_key=f"consultation-outbox-{closer}",
        expected_head_sequence=waiting.head_sequence,
        expected_head_transaction_sha256=waiting.head_transaction_sha256,
        expected_generation=waiting.generation,
        request_id=request.request_id,
        outbox_ref="consultation-outbox-1",
        outbox_sha256=canonical_sha256(outbox_payload),
        reply_deadline_unix_ms=(
            request.deadline_policy.reply_deadline_unix_ms
        ),
    )
    reply = ConsultationReply(
        schema_version="2.0",
        envelope_visibility="internal",
        request_id=request.request_id,
        task_execution_id=execution_id,
        origin=request.origin,
        generation_fence=request.generation_fence,
        answer_schema_sha256=request.answer_schema_sha256,
        answer={"decision": "continue"},
        resolution_summary="A trusted reply closed the delivery window.",
        replied_at_unix_ms=request.created_at_unix_ms + 1,
    )
    clock["now"] = (
        request.deadline_policy.reply_deadline_unix_ms
        if closer == "timeout"
        else request.created_at_unix_ms + 2
    )

    def start_delivery():
        try:
            return manager.start_if_current(delivery)
        except LifecycleConflictError:
            return None

    def close_consultation():
        for _attempt in range(2):
            try:
                if closer == "reply":
                    return manager.requeue_from_reply(
                        reply,
                        command_id="delivery-race-reply",
                    )
                if closer == "timeout":
                    return manager.expire_consultation(
                        execution_id,
                        request_id=request.request_id,
                        generation=waiting.generation,
                        command_id="delivery-race-timeout",
                    )
                return lifecycle.request_cancel(
                    execution_id,
                    command_id="delivery-race-cancel",
                    reason="cancel delivery race",
                    requested_by="caller-1",
                    occurred_at_unix_ms=clock["now"],
                )
            except LifecycleConflictError:
                continue
        raise AssertionError("consultation closer did not converge")

    with ThreadPoolExecutor(max_workers=2) as pool:
        start_future = pool.submit(start_delivery)
        close_future = pool.submit(close_consultation)
        start_result = start_future.result()
        close_result = close_future.result()
    assert close_result.open_consultation is None
    assert sink.claim_count == int(isinstance(start_result, EffectStartReceipt))
    assert mutation_session_states == ([False] if sink.claim_count else [])
    current = lifecycle.read_lifecycle_view(execution_id)
    if sink.claim_count:
        assert len(current.effect_start_receipts) == 1
        assert current.effect_start_receipts[0].committed_sequence < current.head_sequence
    else:
        assert current.effect_start_receipts == ()
    if closer == "timeout":
        assert sink.claim_count == 0
