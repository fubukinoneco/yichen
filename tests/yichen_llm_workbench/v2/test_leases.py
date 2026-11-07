from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Lock

import pytest

import core.yichen_llm_workbench.v2.leases as leases_module
from core.yichen_llm_workbench.v2.leases import (
    LeaseConflictError,
    LeaseFence,
    LeaseNotExpiredError,
    MAIN_SESSION_HEARTBEAT_CADENCE_MS,
    MAIN_SESSION_LEASE_TTL_MS,
    MainSessionLeaseManager,
)
from core.yichen_llm_workbench.v2.contracts import (
    AgentSessionState,
    ArtifactRef,
    TaskLifecycleState,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog
from core.yichen_llm_workbench.v2.lifecycle import (
    EFFECT_START_AUTHORIZED_EVENT,
    EFFECT_START_RECEIPT_EVENT,
    DomainMutationFact,
    EffectStartAuthorityRegistration,
    EffectStartConflictError,
    EffectStartSinkClaim,
    EffectStartVerificationContext,
    FinalizationBlockedError,
    LifecycleAuthorizationError,
    LifecycleCommandConflictError,
    LifecycleConflictError,
    LifecycleController,
    PerTaskMutationProposal,
    ProviderEffectStartRequest,
    ToolEffectStartRequest,
)
from core.yichen_llm_workbench.v2.scheduler import DurableMainScheduler
from core.yichen_llm_workbench.v2.store import StartupAuthorityError
from tests.yichen_llm_workbench.v2.test_admission import (
    _complete_store_startup_handoff,
    _controller,
    _origin,
    _request,
    _startup_coordinator_for_store,
)


BASE_TIME = 1_777_000_000_000


def _leased(root: Path, *, start: int = BASE_TIME):
    controller, task_store, _allocator, _scheduler = _controller(
        root, catalog=NameCatalog.load_managed()
    )
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    scheduler = DurableMainScheduler(task_store)
    manager = MainSessionLeaseManager(task_store, wall_clock=lambda: start)
    _complete_store_startup_handoff(task_store)
    fence = scheduler.dispatch_next(
        manager,
        lease_owner_ref="worker-1",
        observed_wall_clock_unix_ms=start,
    )
    assert fence is not None
    return response.execution_id, task_store, scheduler, manager, fence


def test_retired_lease_high_water_requires_final_record_and_no_live_task(
    tmp_path: Path,
) -> None:
    from core.yichen_llm_workbench.v2.store import FinalLedgerStore
    from tests.yichen_llm_workbench.v2.test_final_records import (
        _complete_non_name_targets,
        _prepared_task,
    )

    _allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    manager = MainSessionLeaseManager(task_store, wall_clock=lambda: BASE_TIME)
    state_path = manager._state_path(record.task_execution_id)
    leases_module._atomic_write_json(
        state_path,
        leases_module.ObservedWallClockHighWater(
            task_execution_id=record.task_execution_id,
            observed_wall_clock_high_water_unix_ms=BASE_TIME,
        ),
    )
    assert state_path.is_file()
    final_store = FinalLedgerStore(tmp_path)
    final_store.commit_final_record(record, task_store=task_store)
    with pytest.raises(LeaseConflictError, match="live Task"):
        manager.prune_retired_execution_high_water(record)

    _complete_non_name_targets(final_store, record)
    assert final_store.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    assert manager.prune_retired_execution_high_water(record)
    assert not state_path.exists()
    assert not manager._lock_path(record.task_execution_id).exists()
    assert not manager.prune_retired_execution_high_water(record)


class _DurableEffectSink:
    def __init__(
        self,
        *,
        fail_before_first_claim: bool = False,
        fail_after_first_claim: bool = False,
        reenter=None,
    ) -> None:
        self._lock = Lock()
        self._claims: dict[str, EffectStartSinkClaim] = {}
        self._fail_before_first_claim = fail_before_first_claim
        self._fail_after_first_claim = fail_after_first_claim
        self._reenter = reenter
        self.ensure_calls = 0
        self.claim_count = 0

    def ensure_started_once(self, claim_request):
        request = claim_request.request
        if self._reenter is not None:
            self._reenter()
        with self._lock:
            self.ensure_calls += 1
            existing = self._claims.get(request.idempotency_key)
            if existing is not None:
                return existing
            if self._fail_before_first_claim:
                self._fail_before_first_claim = False
                raise RuntimeError("injected crash after authorization before sink claim")
            claim_ref = f"sink-{request.idempotency_key}"
            claim_payload = {
                "claim_ref": claim_ref,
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
                sink_claim_ref=claim_ref,
                sink_claim_receipt=claim_payload,
                sink_claim_sha256=canonical_sha256(claim_payload),
                started_at_unix_ms=BASE_TIME + 1,
                artifact_refs=(
                    ArtifactRef(
                        artifact_ref=f"artifact-{request.idempotency_key}",
                        sha256="b" * 64,
                        media_type="application/json",
                        size_bytes=2,
                    ),
                ),
            )
            self._claims[request.idempotency_key] = claim
            self.claim_count += 1
            if self._fail_after_first_claim:
                self._fail_after_first_claim = False
                raise RuntimeError("injected response loss after durable sink claim")
            return claim


def _effect_manager(task_store, clock, sink, *, kind: str = "provider"):
    authority_ref = f"b05.{kind}"
    lifecycle = LifecycleController(
        task_store,
        domain_mutation_verifiers={
            "test.advance": lambda proposal, _view: all(
                fact.event_type == "test.head_advance"
                for fact in proposal.facts
            ),
        },
        effect_start_authorities={
            authority_ref: EffectStartAuthorityRegistration(
                authority_ref=authority_ref,
                kind=kind,
                intent_verifier=lambda request, view: (
                    request.task_execution_id == view.lifecycle_view.execution_id
                    and request.expected_generation == view.generation
                ),
                sink=sink,
            )
        },
    )
    return lifecycle, MainSessionLeaseManager(
        task_store,
        wall_clock=lambda: clock["now"],
        lifecycle_controller=lifecycle,
    )


def _live_fence(view) -> LeaseFence:
    session = view.current_session
    assert session is not None
    assert session.lease_id is not None
    assert session.lease_owner_ref is not None
    assert session.lease_deadline_unix_ms is not None
    return LeaseFence(
        task_execution_id=view.execution_id,
        session_id=session.session_id,
        lease_id=session.lease_id,
        lease_owner_ref=session.lease_owner_ref,
        generation=view.generation,
        ledger_sequence=view.head_sequence,
        lease_deadline_unix_ms=session.lease_deadline_unix_ms,
    )


def _provider_start_request(
    view,
    fence: LeaseFence,
    *,
    command_id: str = "effect-start-1",
    idempotency_key: str = "provider-attempt-1",
    authority_ref: str = "b05.provider",
) -> ProviderEffectStartRequest:
    intent_payload = {"attempt_ref": "attempt-1", "route": "provider-a"}
    return ProviderEffectStartRequest(
        authority_ref=authority_ref,
        task_execution_id=view.execution_id,
        command_id=command_id,
        idempotency_key=idempotency_key,
        expected_head_sequence=view.head_sequence,
        expected_head_transaction_sha256=view.head_transaction_sha256,
        expected_generation=view.generation,
        subject_ref="attempt-1",
        intent_ref="provider-intent-1",
        intent_sha256=canonical_sha256(intent_payload),
        start_deadline_unix_ms=fence.lease_deadline_unix_ms,
        lease_fence=fence,
        lease_owner_ref=fence.lease_owner_ref,
        artifact_refs=(
            ArtifactRef(
                artifact_ref="artifact-provider-intent-1",
                sha256="a" * 64,
                media_type="application/json",
                size_bytes=2,
            ),
        ),
    )


def test_first_acquisition_is_scheduler_only_and_advances_generation_zero_to_one(
    tmp_path: Path,
) -> None:
    execution_id, _task_store, scheduler, manager, fence = _leased(tmp_path)
    assert fence.task_execution_id == execution_id
    assert fence.generation == 1
    assert fence.lease_deadline_unix_ms == BASE_TIME + MAIN_SESSION_LEASE_TTL_MS
    assert not hasattr(manager, "acquire")
    assert scheduler.snapshot().active_execution_ids == (execution_id,)


def test_provider_effect_start_is_fresh_work_blocked_during_startup(
    tmp_path: Path,
) -> None:
    execution_id, task_store, _scheduler, manager, fence = _leased(tmp_path)
    view = manager.lifecycle.read_lifecycle_view(execution_id)
    request = _provider_start_request(view, fence)
    startup = _startup_coordinator_for_store(task_store)
    with startup.startup_authority():
        with pytest.raises(
            StartupAuthorityError,
            match="blocked until startup authority is released",
        ):
            manager.start_if_current(request)


def test_heartbeat_cadence_and_high_water_survive_clock_rollback(tmp_path: Path) -> None:
    execution_id, task_store, _scheduler, manager, first = _leased(tmp_path)
    early = manager.renew(
        execution_id,
        expected_ledger_sequence=first.ledger_sequence,
        generation=first.generation,
        lease_id=first.lease_id,
        lease_owner_ref=first.lease_owner_ref,
        command_id="renew-early",
        observed_wall_clock_unix_ms=(
            BASE_TIME + MAIN_SESSION_HEARTBEAT_CADENCE_MS - 1
        ),
    )
    assert early.ledger_sequence == first.ledger_sequence + 1
    assert early.lease_deadline_unix_ms == first.lease_deadline_unix_ms
    due = manager.renew(
        execution_id,
        expected_ledger_sequence=early.ledger_sequence,
        generation=first.generation,
        lease_id=first.lease_id,
        lease_owner_ref=first.lease_owner_ref,
        command_id="renew-due",
        observed_wall_clock_unix_ms=(
            BASE_TIME + MAIN_SESSION_HEARTBEAT_CADENCE_MS
        ),
    )
    assert due.ledger_sequence == early.ledger_sequence + 1
    assert due.lease_deadline_unix_ms == (
        BASE_TIME + MAIN_SESSION_HEARTBEAT_CADENCE_MS + MAIN_SESSION_LEASE_TTL_MS
    )
    manager.validate_write_fence(
        execution_id,
        expected_ledger_sequence=due.ledger_sequence,
        generation=due.generation,
        lease_id=due.lease_id,
        lease_owner_ref=due.lease_owner_ref,
        observed_wall_clock_unix_ms=(
            BASE_TIME + MAIN_SESSION_HEARTBEAT_CADENCE_MS + 1
        ),
    )
    replay = manager.renew(
        execution_id,
        expected_ledger_sequence=early.ledger_sequence,
        generation=first.generation,
        lease_id=first.lease_id,
        lease_owner_ref=first.lease_owner_ref,
        command_id="renew-due",
        observed_wall_clock_unix_ms=(
            BASE_TIME + MAIN_SESSION_HEARTBEAT_CADENCE_MS
        ),
    )
    assert replay == due

    rolled_back = MainSessionLeaseManager(task_store, wall_clock=lambda: 10)
    assert rolled_back.observed_wall_clock_high_water(execution_id) == (
        BASE_TIME + MAIN_SESSION_HEARTBEAT_CADENCE_MS + 1
    )
    with pytest.raises(LeaseNotExpiredError):
        rolled_back.takeover_expired(
            execution_id,
            lease_owner_ref="worker-2",
            observed_wall_clock_unix_ms=10,
        )


def test_wall_clock_high_water_deduplicates_elapsed_checkpoints(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    execution_id, _store, _scheduler, manager, _fence = _leased(tmp_path)
    writes: list[Path] = []
    original_write = leases_module._atomic_write_json

    def recording_write(path: Path, payload: object) -> None:
        writes.append(path)
        original_write(path, payload)

    monkeypatch.setattr(leases_module, "_atomic_write_json", recording_write)
    observed = manager.observed_wall_clock_high_water(execution_id)
    assert writes == []
    assert (
        manager.advance_observed_wall_clock_high_water(
            execution_id,
            observed,
        )
        == observed
    )
    assert writes == []

    assert (
        manager.advance_observed_wall_clock_high_water(
            execution_id,
            observed + 400,
        )
        == observed + 400
    )
    assert len(writes) == 1
    assert (
        manager.advance_observed_wall_clock_high_water(
            execution_id,
            observed + 400,
        )
        == observed + 400
    )
    assert len(writes) == 1


def test_takeover_command_binds_owner_and_replays_original_fence(tmp_path: Path) -> None:
    execution_id, _task_store, _scheduler, manager, first = _leased(tmp_path)
    winner = manager.takeover_expired(
        execution_id,
        lease_owner_ref="worker-2",
        command_id="takeover-stable",
        observed_wall_clock_unix_ms=first.lease_deadline_unix_ms,
    )
    manager.validate_write_fence(
        execution_id,
        expected_ledger_sequence=winner.ledger_sequence,
        generation=winner.generation,
        lease_id=winner.lease_id,
        lease_owner_ref=winner.lease_owner_ref,
        observed_wall_clock_unix_ms=winner.lease_deadline_unix_ms - 1,
    )
    replay = manager.takeover_expired(
        execution_id,
        lease_owner_ref="worker-2",
        command_id="takeover-stable",
        observed_wall_clock_unix_ms=first.lease_deadline_unix_ms,
    )
    assert replay == winner
    with pytest.raises(LifecycleCommandConflictError):
        manager.takeover_expired(
            execution_id,
            lease_owner_ref="worker-3",
            command_id="takeover-stable",
            observed_wall_clock_unix_ms=first.lease_deadline_unix_ms,
        )


def test_finalizing_takeover_preserves_generation_and_allows_terminal_commit(
    tmp_path: Path,
) -> None:
    from core.yichen_llm_workbench.v2.store.final_records import FinalLedgerCandidate
    from tests.yichen_llm_workbench.v2.test_finalization import (
        _candidate,
        _finalizing_stack,
    )

    (
        execution_id,
        task_store,
        _allocator,
        lifecycle,
        final_store,
        finalizing,
    ) = _finalizing_stack(tmp_path)
    old = finalizing.current_session
    guard = finalizing.finalization_guard
    assert old is not None and old.lease_deadline_unix_ms is not None
    assert guard is not None

    manager = MainSessionLeaseManager(
        task_store,
        lifecycle_controller=lifecycle,
        wall_clock=lambda: old.lease_deadline_unix_ms,
    )
    replacement = manager.takeover_expired(
        execution_id,
        lease_owner_ref="worker-finalizer-2",
        command_id="takeover-finalizing",
        observed_wall_clock_unix_ms=old.lease_deadline_unix_ms,
    )
    current = lifecycle.read_lifecycle_view(execution_id)

    assert current.task_execution.lifecycle_state is TaskLifecycleState.FINALIZING
    assert current.generation == finalizing.generation == replacement.generation
    assert current.finalization_guard == guard
    assert current.barrier_evidence == finalizing.barrier_evidence
    assert replacement.session_id != old.session_id
    assert replacement.lease_id != old.lease_id
    assert current.current_session is not None
    assert current.current_session.session_id == replacement.session_id
    assert any(
        session.session_id == old.session_id
        and session.state is AgentSessionState.LOST
        for session in current.agent_sessions
    )

    with pytest.raises(LeaseConflictError):
        manager.validate_write_fence(
            execution_id,
            expected_ledger_sequence=old.last_committed_sequence,
            generation=old.generation,
            lease_id=old.lease_id,
            lease_owner_ref=old.lease_owner_ref,
            observed_wall_clock_unix_ms=old.lease_deadline_unix_ms,
        )

    second = manager.takeover_expired(
        execution_id,
        lease_owner_ref="worker-finalizer-3",
        observed_wall_clock_unix_ms=replacement.lease_deadline_unix_ms,
    )
    current = lifecycle.read_lifecycle_view(execution_id)
    assert current.generation == finalizing.generation == second.generation
    assert second.session_id not in {old.session_id, replacement.session_id}
    assert second.lease_id not in {old.lease_id, replacement.lease_id}
    assert current.finalization_guard == guard
    assert current.barrier_evidence == finalizing.barrier_evidence
    with pytest.raises(LeaseConflictError):
        manager.validate_write_fence(
            execution_id,
            expected_ledger_sequence=replacement.ledger_sequence,
            generation=replacement.generation,
            lease_id=replacement.lease_id,
            lease_owner_ref=replacement.lease_owner_ref,
            observed_wall_clock_unix_ms=replacement.lease_deadline_unix_ms,
        )
    assert lifecycle.assert_finalization_allowed(execution_id) == current

    base_candidate = _candidate(final_store, current)
    finalized_at = current.task_execution.updated_at_unix_ms + 1
    assert finalized_at < second.lease_deadline_unix_ms
    record = base_candidate.record.model_copy(
        update={"finalized_at_unix_ms": finalized_at}
    )
    unsigned = base_candidate.model_dump(mode="python", exclude={"candidate_sha256"})
    unsigned.update(
        {
            "record": record,
            "record_sha256": canonical_sha256(record),
            "prepared_at_unix_ms": finalized_at,
        }
    )
    candidate = FinalLedgerCandidate(
        **unsigned,
        candidate_sha256=canonical_sha256(
            {**unsigned, "record": record.model_dump(mode="json")}
        ),
    )
    final_store.prepare_final_candidate(
        candidate,
        task_store=task_store,
        lifecycle_controller=lifecycle,
    )
    terminal = lifecycle.commit_terminal_from_final_candidate(
        execution_id,
        final_store=final_store,
        candidate_id=candidate.candidate_id,
        command_id=candidate.terminal_command_id,
    )
    assert terminal.task_execution.lifecycle_state is TaskLifecycleState.TERMINAL
    assert terminal.generation == guard.generation


def test_expired_owner_cannot_write_before_takeover(tmp_path: Path) -> None:
    execution_id, _task_store, _scheduler, manager, fence = _leased(tmp_path)
    with pytest.raises(LeaseConflictError, match="stale"):
        manager.validate_write_fence(
            execution_id,
            expected_ledger_sequence=fence.ledger_sequence,
            generation=fence.generation,
            lease_id=fence.lease_id,
            lease_owner_ref=fence.lease_owner_ref,
            observed_wall_clock_unix_ms=fence.lease_deadline_unix_ms,
        )


@pytest.mark.parametrize("cross_deadline", [False, True])
def test_domain_commit_checks_fresh_clock_after_verifier(
    tmp_path: Path, cross_deadline: bool, caplog: pytest.LogCaptureFixture
) -> None:
    execution_id, store, _scheduler, _manager, fence = _leased(tmp_path)
    clock = [BASE_TIME + 1]

    def verify(_proposal, _view):
        clock[0] = (
            fence.lease_deadline_unix_ms if cross_deadline else BASE_TIME + 2_000
        )
        return True

    lifecycle = LifecycleController(
        store, domain_mutation_verifiers={"test.commit-clock": verify}
    )
    manager = MainSessionLeaseManager(
        store, wall_clock=lambda: clock[0], lifecycle_controller=lifecycle
    )
    before = lifecycle.read_lifecycle_view(execution_id)
    proposal = PerTaskMutationProposal(
        authority_ref="test.commit-clock",
        operation="test.commit-clock",
        facts=(DomainMutationFact(event_type="test.commit-clock", payload={}),),
        occurred_at_unix_ms=BASE_TIME + 1,
    )

    def commit():
        return manager.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=before.head_transaction_sha256,
            lease_fence=fence,
            lease_owner_ref=fence.lease_owner_ref,
            command_id="commit-clock",
            proposal=proposal,
            observed_wall_clock_unix_ms=BASE_TIME + 1,
        )

    if cross_deadline:
        with pytest.raises(LifecycleConflictError, match="writer fence is stale") as caught:
            commit()
        assert caught.value._fence_rejection["deadline_expired"] is True
        assert caught.value._fence_rejection["head_mismatch"] is False
        assert caught.value._fence_rejection["generation_mismatch"] is False
        assert caught.value._fence_rejection["identity_mismatch"] is False
        assert caught.value._fence_rejection["observed_at_unix_ms"] == clock[0]
        from core.yichen_llm_workbench.v2.task_driver import _log_worker_failure

        caught.value._fence_rejection["private_id"] = "private-marker"
        _log_worker_failure(execution_id, caught.value)
        logged = caplog.records[-1].args[1][0]["fence_rejection"]
        assert "private_id" not in logged
        assert logged["deadline_expired"] is True
        assert "private-marker" not in caplog.text
        assert execution_id not in caplog.text
        assert lifecycle.read_lifecycle_view(execution_id).head_sequence == before.head_sequence
    else:
        assert commit().head_sequence == before.head_sequence + 1
        event = lifecycle.read_domain_events(execution_id).events[-1]
        assert event.occurred_at_unix_ms == BASE_TIME + 1
    assert manager.observed_wall_clock_high_water(execution_id) == clock[0]


def test_expiry_takeover_has_one_winner_and_old_generation_stays_fenced(
    tmp_path: Path,
) -> None:
    execution_id, task_store, _scheduler, _manager, first = _leased(tmp_path)

    def takeover(owner: str):
        manager = MainSessionLeaseManager(
            task_store,
            wall_clock=lambda: first.lease_deadline_unix_ms,
        )
        try:
            return manager.takeover_expired(
                execution_id,
                lease_owner_ref=owner,
                observed_wall_clock_unix_ms=first.lease_deadline_unix_ms,
            )
        except LeaseNotExpiredError:
            return None

    with ThreadPoolExecutor(max_workers=2) as pool:
        results = tuple(pool.map(takeover, ("worker-2", "worker-3")))
    winners = tuple(item for item in results if item is not None)
    assert len(winners) == 1
    winner = winners[0]
    assert winner.generation == first.generation + 1
    assert winner.lease_owner_ref in {"worker-2", "worker-3"}

    verifier = MainSessionLeaseManager(
        task_store, wall_clock=lambda: first.lease_deadline_unix_ms
    )
    with pytest.raises(LeaseConflictError):
        verifier.validate_write_fence(
            execution_id,
            expected_ledger_sequence=first.ledger_sequence,
            generation=first.generation,
            lease_id=first.lease_id,
            lease_owner_ref=first.lease_owner_ref,
            observed_wall_clock_unix_ms=first.lease_deadline_unix_ms,
        )
    current = verifier.validate_write_fence(
        execution_id,
        expected_ledger_sequence=winner.ledger_sequence,
        generation=winner.generation,
        lease_id=winner.lease_id,
        lease_owner_ref=winner.lease_owner_ref,
        observed_wall_clock_unix_ms=first.lease_deadline_unix_ms,
    )
    assert current.generation == winner.generation


def test_sequence_owner_and_lease_id_are_all_cas_fences(tmp_path: Path) -> None:
    execution_id, _task_store, _scheduler, manager, fence = _leased(tmp_path)
    common = {
        "execution_id": execution_id,
        "expected_ledger_sequence": fence.ledger_sequence,
        "generation": fence.generation,
        "lease_id": fence.lease_id,
        "lease_owner_ref": fence.lease_owner_ref,
        "observed_wall_clock_unix_ms": BASE_TIME + 1,
    }
    for changed in (
        {"expected_ledger_sequence": fence.ledger_sequence + 1},
        {"generation": fence.generation + 1},
        {"lease_id": "lease-other"},
        {"lease_owner_ref": "worker-other"},
    ):
        with pytest.raises(LeaseConflictError):
            manager.validate_write_fence(**(common | changed))


def test_effect_start_rejects_stale_expired_and_old_owner_before_sink(
    tmp_path: Path,
) -> None:
    execution_id, task_store, _scheduler, _old_manager, first = _leased(
        tmp_path / "stale"
    )
    clock = {"now": BASE_TIME + 1}
    stale_sink = _DurableEffectSink()
    lifecycle, manager = _effect_manager(task_store, clock, stale_sink)
    stale_view = lifecycle.read_lifecycle_view(execution_id)
    stale_request = _provider_start_request(stale_view, first)
    manager.renew(
        execution_id,
        expected_ledger_sequence=first.ledger_sequence,
        generation=first.generation,
        lease_id=first.lease_id,
        lease_owner_ref=first.lease_owner_ref,
        command_id="advance-before-start",
        observed_wall_clock_unix_ms=clock["now"],
    )
    with pytest.raises(LifecycleConflictError, match="stale"):
        manager.start_if_current(stale_request)
    assert stale_sink.claim_count == 0

    expired_id, expired_store, _scheduler, _manager, expired_fence = _leased(
        tmp_path / "expired"
    )
    expired_clock = {"now": expired_fence.lease_deadline_unix_ms}
    expired_sink = _DurableEffectSink()
    expired_lifecycle, expired_manager = _effect_manager(
        expired_store, expired_clock, expired_sink
    )
    expired_request = _provider_start_request(
        expired_lifecycle.read_lifecycle_view(expired_id), expired_fence
    )
    with pytest.raises(LifecycleConflictError, match="stale"):
        expired_manager.start_if_current(expired_request)
    assert expired_sink.claim_count == 0

    owner_id, owner_store, _scheduler, _manager, owner_fence = _leased(
        tmp_path / "owner"
    )
    owner_clock = {"now": BASE_TIME + 1}
    owner_sink = _DurableEffectSink()
    owner_lifecycle, owner_manager = _effect_manager(
        owner_store, owner_clock, owner_sink
    )
    wrong_fence = LeaseFence(
        **(
            owner_fence.model_dump(mode="python")
            | {"lease_owner_ref": "worker-old"}
        )
    )
    owner_request = _provider_start_request(
        owner_lifecycle.read_lifecycle_view(owner_id), wrong_fence
    )
    with pytest.raises(LifecycleConflictError, match="stale"):
        owner_manager.start_if_current(owner_request)
    assert owner_sink.claim_count == 0


def test_effect_start_is_single_winner_and_response_loss_repairs_receipt(
    tmp_path: Path,
) -> None:
    execution_id, task_store, _scheduler, _manager, fence = _leased(
        tmp_path / "concurrent"
    )
    clock = {"now": BASE_TIME + 1}
    sink = _DurableEffectSink()
    first_lifecycle, first_manager = _effect_manager(task_store, clock, sink)
    _second_lifecycle, second_manager = _effect_manager(task_store, clock, sink)
    request = _provider_start_request(
        first_lifecycle.read_lifecycle_view(execution_id), fence
    )
    with ThreadPoolExecutor(max_workers=2) as pool:
        receipts = tuple(
            pool.map(lambda manager: manager.start_if_current(request), (
                first_manager,
                second_manager,
            ))
        )
    assert receipts[0] == receipts[1]
    assert sink.ensure_calls == 1 and sink.claim_count == 1
    assert receipts[0].status == "started"
    assert receipts[0].request_sha256 == canonical_sha256(request)
    assert len(receipts[0].artifact_refs) == 2

    lost_id, lost_store, _scheduler, _manager, lost_fence = _leased(
        tmp_path / "response-loss"
    )
    lost_clock = {"now": BASE_TIME + 1}
    lost_sink = _DurableEffectSink(fail_after_first_claim=True)
    lost_lifecycle, lost_manager = _effect_manager(
        lost_store, lost_clock, lost_sink
    )
    lost_request = _provider_start_request(
        lost_lifecycle.read_lifecycle_view(lost_id), lost_fence
    )
    with pytest.raises(RuntimeError, match="response loss"):
        lost_manager.start_if_current(lost_request)
    assert lost_lifecycle.read_lifecycle_view(lost_id).effect_start_receipts == ()
    repaired = lost_manager.start_if_current(lost_request)
    replay = lost_manager.start_if_current(lost_request)
    assert replay == repaired
    assert lost_sink.ensure_calls == 2 and lost_sink.claim_count == 1
    transaction = lost_store.read_transactions(lost_id)[-1]
    effect_event = next(
        event
        for event in transaction.events
        if event.event_type == EFFECT_START_RECEIPT_EVENT
    )
    assert effect_event.artifact_refs == repaired.artifact_refs


def test_effect_start_binds_command_kind_authority_payload_and_idempotency(
    tmp_path: Path,
) -> None:
    execution_id, task_store, _scheduler, _manager, fence = _leased(tmp_path)
    clock = {"now": BASE_TIME + 1}
    sink = _DurableEffectSink()
    lifecycle, manager = _effect_manager(task_store, clock, sink)
    request = _provider_start_request(
        lifecycle.read_lifecycle_view(execution_id), fence
    )
    first = manager.start_if_current(request)

    with pytest.raises(LifecycleCommandConflictError):
        manager.start_if_current(
            request.model_copy(update={"authority_ref": "b05.other"})
        )
    with pytest.raises(LifecycleCommandConflictError):
        manager.start_if_current(
            request.model_copy(update={"intent_ref": "provider-intent-other"})
        )
    tool_request = ToolEffectStartRequest(
        **(request.model_dump(mode="python", exclude={"kind"}))
    )
    with pytest.raises(LifecycleCommandConflictError):
        manager.start_if_current(tool_request)

    current = lifecycle.read_lifecycle_view(execution_id)
    current_request = _provider_start_request(
        current,
        _live_fence(current),
        command_id="effect-start-other-command",
        idempotency_key=request.idempotency_key,
    )
    with pytest.raises(EffectStartConflictError, match="idempotency"):
        manager.start_if_current(current_request)
    assert sink.ensure_calls == 1
    assert first.committed_sequence == current.head_sequence
    lifecycle.request_cancel(
        execution_id,
        command_id="cancel-after-effect-start",
        reason="effect must now be reconciled",
        requested_by="caller-1",
        occurred_at_unix_ms=clock["now"],
    )
    assert manager.start_if_current(request) == first
    assert sink.ensure_calls == 1


def test_tool_effect_start_uses_the_same_atomic_fence_port(tmp_path: Path) -> None:
    execution_id, task_store, _scheduler, _manager, fence = _leased(tmp_path)
    clock = {"now": BASE_TIME + 1}
    sink = _DurableEffectSink()
    lifecycle, manager = _effect_manager(
        task_store,
        clock,
        sink,
        kind="tool",
    )
    provider_shape = _provider_start_request(
        lifecycle.read_lifecycle_view(execution_id),
        fence,
        command_id="tool-start-1",
        idempotency_key="tool-attempt-1",
        authority_ref="b05.tool",
    )
    request = ToolEffectStartRequest(
        **provider_shape.model_dump(mode="python", exclude={"kind"})
    )
    receipt = manager.start_if_current(request)
    assert receipt.kind == "tool"
    assert receipt.committed_lifecycle_state is TaskLifecycleState.ACTIVE
    assert sink.claim_count == 1


def test_effect_start_cancel_winner_missing_registration_and_reentry_call_sink_zero(
    tmp_path: Path,
) -> None:
    execution_id, task_store, _scheduler, _manager, fence = _leased(
        tmp_path / "cancel"
    )
    clock = {"now": BASE_TIME + 1}
    sink = _DurableEffectSink()
    lifecycle, manager = _effect_manager(task_store, clock, sink)
    request = _provider_start_request(
        lifecycle.read_lifecycle_view(execution_id), fence
    )
    lifecycle.request_cancel(
        execution_id,
        command_id="cancel-before-effect",
        reason="stop",
        requested_by="caller-1",
        occurred_at_unix_ms=clock["now"],
    )
    with pytest.raises(LifecycleConflictError):
        manager.start_if_current(request)
    assert sink.claim_count == 0

    missing_id, missing_store, _scheduler, _manager, missing_fence = _leased(
        tmp_path / "missing"
    )
    missing_lifecycle = LifecycleController(missing_store)
    missing_manager = MainSessionLeaseManager(
        missing_store,
        wall_clock=lambda: BASE_TIME + 1,
        lifecycle_controller=missing_lifecycle,
    )
    missing_request = _provider_start_request(
        missing_lifecycle.read_lifecycle_view(missing_id), missing_fence
    )
    with pytest.raises(LifecycleAuthorizationError, match="no registered"):
        missing_manager.start_if_current(missing_request)

    reentry_id, reentry_store, _scheduler, _manager, reentry_fence = _leased(
        tmp_path / "reentry"
    )
    reentry_clock = {"now": BASE_TIME + 1}
    reentry_sink = _DurableEffectSink()
    reentry_lifecycle, reentry_manager = _effect_manager(
        reentry_store, reentry_clock, reentry_sink
    )
    reentry_sink._reenter = lambda: reentry_lifecycle.read_lifecycle_view(
        reentry_id
    )
    reentry_request = _provider_start_request(
        reentry_lifecycle.read_lifecycle_view(reentry_id), reentry_fence
    )
    with pytest.raises(LifecycleAuthorizationError, match="cannot re-enter"):
        reentry_manager.start_if_current(reentry_request)
    assert reentry_sink.claim_count == 0
    reentry_view = reentry_lifecycle.read_lifecycle_view(reentry_id)
    assert reentry_view.effect_start_receipts == ()
    assert len(reentry_view.open_effect_start_authorizations) == 1


@pytest.mark.parametrize("failure_point", ("before_claim", "after_claim"))
@pytest.mark.parametrize("advance", ("cancel", "renew", "domain", "expiry"))
def test_authorized_effect_repairs_after_crash_and_later_authority_change(
    tmp_path: Path,
    failure_point: str,
    advance: str,
) -> None:
    execution_id, task_store, _scheduler, _manager, fence = _leased(tmp_path)
    clock = {"now": BASE_TIME + 1}
    sink = _DurableEffectSink(
        fail_before_first_claim=failure_point == "before_claim",
        fail_after_first_claim=failure_point == "after_claim",
    )
    lifecycle, manager = _effect_manager(task_store, clock, sink)
    request = _provider_start_request(
        lifecycle.read_lifecycle_view(execution_id),
        fence,
        command_id=f"authorized-{failure_point}-{advance}",
        idempotency_key=f"attempt-{failure_point}-{advance}",
    )
    with pytest.raises(RuntimeError, match="injected"):
        manager.start_if_current(request)

    authorized_view = lifecycle.read_lifecycle_view(execution_id)
    assert authorized_view.effect_start_receipts == ()
    assert len(authorized_view.open_effect_start_authorizations) == 1
    authorization = authorized_view.open_effect_start_authorizations[0]
    assert canonical_sha256(authorization.request) == canonical_sha256(request)
    assert authorization.trusted_now_unix_ms == BASE_TIME + 1
    assert (
        authorization.authorization_deadline_unix_ms
        == request.start_deadline_unix_ms
    )
    with pytest.raises(FinalizationBlockedError, match="effect-start authorization"):
        lifecycle.assert_finalization_allowed(execution_id)
    authorization_transaction = task_store.read_transactions(execution_id)[-1]
    authorization_event = next(
        event
        for event in authorization_transaction.events
        if event.event_type == EFFECT_START_AUTHORIZED_EVENT
    )
    assert authorization_event.artifact_refs == request.artifact_refs

    if advance == "expiry":
        clock["now"] = fence.lease_deadline_unix_ms
    else:
        clock["now"] = BASE_TIME + 2
        current = lifecycle.read_lifecycle_view(execution_id)
        if advance == "cancel":
            lifecycle.request_cancel(
                execution_id,
                command_id=f"cancel-{failure_point}",
                reason="cancel after effect authorization",
                requested_by="caller-1",
                occurred_at_unix_ms=clock["now"],
            )
        elif advance == "renew":
            current_fence = _live_fence(current)
            manager.renew(
                execution_id,
                expected_ledger_sequence=current_fence.ledger_sequence,
                generation=current_fence.generation,
                lease_id=current_fence.lease_id,
                lease_owner_ref=current_fence.lease_owner_ref,
                command_id=f"renew-{failure_point}",
                observed_wall_clock_unix_ms=clock["now"],
            )
        else:
            current_fence = _live_fence(current)
            manager.apply_fenced_domain_mutation(
                execution_id,
                expected_head_transaction_sha256=(
                    current.head_transaction_sha256
                ),
                lease_fence=current_fence,
                lease_owner_ref=current_fence.lease_owner_ref,
                command_id=f"domain-advance-{failure_point}",
                proposal=PerTaskMutationProposal(
                    authority_ref="test.advance",
                    operation="head_advance",
                    facts=(
                        DomainMutationFact(
                            event_type="test.head_advance",
                            payload={"failure_point": failure_point},
                        ),
                    ),
                    occurred_at_unix_ms=clock["now"],
                ),
                observed_wall_clock_unix_ms=clock["now"],
            )

    repaired = manager.start_if_current(request)
    replay = manager.start_if_current(request)
    assert replay == repaired
    assert sink.ensure_calls == 2 and sink.claim_count == 1
    assert repaired.authorization_payload_sha256 == (
        authorization.authorization_payload_sha256
    )
    assert repaired.trusted_now_unix_ms == authorization.trusted_now_unix_ms
    assert repaired.authorization_deadline_unix_ms == (
        authorization.authorization_deadline_unix_ms
    )
    assert repaired.sink_claim.started_at_unix_ms == BASE_TIME + 1
    completed = lifecycle.read_lifecycle_view(execution_id)
    assert completed.open_effect_start_authorizations == ()
    assert len(completed.effect_start_receipts) == 1


@pytest.mark.parametrize("intent_state", ("missing", "wrong"))
def test_effect_verifier_gets_same_head_domain_context_and_rejects_bad_intent(
    tmp_path: Path,
    intent_state: str,
) -> None:
    execution_id, task_store, _scheduler, _manager, fence = _leased(tmp_path)
    clock = {"now": BASE_TIME + 1}
    sink = _DurableEffectSink()
    captured: list[EffectStartVerificationContext] = []

    def verify(request, context: EffectStartVerificationContext) -> bool:
        captured.append(context)
        return any(
            event.payload.get("subject_ref") == request.subject_ref
            and event.payload.get("intent_sha256") == request.intent_sha256
            for event in context.domain_events.events
        )

    lifecycle = LifecycleController(
        task_store,
        domain_mutation_verifiers={"test.intent": lambda _proposal, _view: True},
        effect_start_authorities={
            "b05.provider": EffectStartAuthorityRegistration(
                authority_ref="b05.provider",
                kind="provider",
                intent_verifier=verify,
                sink=sink,
                domain_event_types=("effect.intent",),
            )
        },
    )
    manager = MainSessionLeaseManager(
        task_store,
        wall_clock=lambda: clock["now"],
        lifecycle_controller=lifecycle,
    )
    current = lifecycle.read_lifecycle_view(execution_id)
    if intent_state == "wrong":
        current = manager.apply_fenced_domain_mutation(
            execution_id,
            expected_head_transaction_sha256=current.head_transaction_sha256,
            lease_fence=fence,
            lease_owner_ref=fence.lease_owner_ref,
            command_id="write-wrong-effect-intent",
            proposal=PerTaskMutationProposal(
                authority_ref="test.intent",
                operation="intent",
                facts=(
                    DomainMutationFact(
                        event_type="effect.intent",
                        payload={
                            "subject_ref": "attempt-other",
                            "intent_sha256": "c" * 64,
                        },
                    ),
                ),
                occurred_at_unix_ms=clock["now"],
            ),
            observed_wall_clock_unix_ms=clock["now"],
        )
        fence = _live_fence(current)
    public_events = lifecycle.read_domain_events(
        execution_id,
        event_types=("effect.intent",),
    )
    assert public_events.head_sequence == current.head_sequence
    assert len(public_events.events) == int(intent_state == "wrong")
    request = _provider_start_request(current, fence)
    with pytest.raises(LifecycleAuthorizationError, match="verifier rejected"):
        manager.start_if_current(request)
    assert sink.claim_count == 0
    assert lifecycle.read_lifecycle_view(execution_id).effect_start_authorizations == ()
    assert len(captured) == 1
    context = captured[0]
    assert context.head_sequence == context.lifecycle_view.head_sequence
    assert context.head_sequence == context.domain_events.head_sequence
    assert context.head_transaction_sha256 == current.head_transaction_sha256
    assert context.generation == current.generation


def test_effect_verifier_can_authorize_from_same_head_domain_intent_and_not_reenter(
    tmp_path: Path,
) -> None:
    execution_id, task_store, _scheduler, _manager, first_fence = _leased(
        tmp_path / "valid"
    )
    clock = {"now": BASE_TIME + 1}
    sink = _DurableEffectSink()
    captured: list[EffectStartVerificationContext] = []

    def verify(request, context: EffectStartVerificationContext) -> bool:
        captured.append(context)
        return len(context.domain_events.events) == 1 and (
            context.domain_events.events[0].payload.get("subject_ref")
            == request.subject_ref
        )

    lifecycle = LifecycleController(
        task_store,
        domain_mutation_verifiers={"test.intent": lambda _proposal, _view: True},
        effect_start_authorities={
            "b05.provider": EffectStartAuthorityRegistration(
                authority_ref="b05.provider",
                kind="provider",
                intent_verifier=verify,
                sink=sink,
                domain_event_types=("effect.intent",),
            )
        },
    )
    manager = MainSessionLeaseManager(
        task_store,
        wall_clock=lambda: clock["now"],
        lifecycle_controller=lifecycle,
    )
    initial = lifecycle.read_lifecycle_view(execution_id)
    with_intent = manager.apply_fenced_domain_mutation(
        execution_id,
        expected_head_transaction_sha256=initial.head_transaction_sha256,
        lease_fence=first_fence,
        lease_owner_ref=first_fence.lease_owner_ref,
        command_id="write-valid-effect-intent",
        proposal=PerTaskMutationProposal(
            authority_ref="test.intent",
            operation="intent",
            facts=(
                DomainMutationFact(
                    event_type="effect.intent",
                    payload={"subject_ref": "attempt-1"},
                ),
            ),
            occurred_at_unix_ms=clock["now"],
        ),
        observed_wall_clock_unix_ms=clock["now"],
    )
    request = _provider_start_request(with_intent, _live_fence(with_intent))
    receipt = manager.start_if_current(request)
    assert receipt.status == "started" and sink.claim_count == 1
    context = captured[0]
    assert context.head_sequence == request.expected_head_sequence
    assert context.head_transaction_sha256 == (
        request.expected_head_transaction_sha256
    )
    with pytest.raises(TypeError):
        context.domain_events.events[0].payload["subject_ref"] = "changed"

    reentry_id, reentry_store, _scheduler, _manager, reentry_fence = _leased(
        tmp_path / "reentry"
    )
    holder = {}
    reentry_sink = _DurableEffectSink()

    def reenter(_request, _context):
        holder["lifecycle"].read_domain_events(reentry_id)
        return True

    reentry_lifecycle = LifecycleController(
        reentry_store,
        effect_start_authorities={
            "b05.provider": EffectStartAuthorityRegistration(
                authority_ref="b05.provider",
                kind="provider",
                intent_verifier=reenter,
                sink=reentry_sink,
            )
        },
    )
    holder["lifecycle"] = reentry_lifecycle
    reentry_manager = MainSessionLeaseManager(
        reentry_store,
        wall_clock=lambda: BASE_TIME + 1,
        lifecycle_controller=reentry_lifecycle,
    )
    reentry_request = _provider_start_request(
        reentry_lifecycle.read_lifecycle_view(reentry_id),
        reentry_fence,
    )
    with pytest.raises(LifecycleAuthorizationError, match="cannot re-enter"):
        reentry_manager.start_if_current(reentry_request)
    assert reentry_sink.claim_count == 0
    assert reentry_lifecycle.read_lifecycle_view(
        reentry_id
    ).effect_start_authorizations == ()
