from __future__ import annotations

import hashlib
import json
import shutil
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from functools import partial
from pathlib import Path
from threading import Barrier

import pytest

import core.yichen_llm_workbench.v2.store.store as store_module
from core.yichen_llm_workbench.v2.admission import (
    AdmissionController,
    B04StartupRecoveryCoordinator,
)
from core.yichen_llm_workbench.v2.config import RoleModelDefaults, WorkbenchV2Settings
from core.yichen_llm_workbench.v2.leases import MainSessionLeaseManager
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog
from core.yichen_llm_workbench.v2.scheduler import DurableMainScheduler
from core.yichen_llm_workbench.v2.terminal_reports import (
    TerminalReportAckDisposition,
    derive_terminal_report,
    terminal_report_recipient_scope_sha256,
)
from core.yichen_llm_workbench.v2 import (
    AgentIdentity,
    AgentKind,
    AgentLogicalState,
    AgentNameCategory,
    AgentNameSnapshot,
    AcceptanceContract,
    BudgetSummary,
    BudgetVector,
    CleanupContinuationState,
    CleanupTarget,
    CleanupTargetKind,
    FinalLedgerRecord,
    FinalMainAgentSnapshot,
    MainAgent,
    NameLease,
    NameLeaseKind,
    NameLeaseReleaseReason,
    NameLeaseState,
    OwnerRef,
    TaskExecution,
    TaskLifecycleState,
    TaskOriginEnvelope,
    TaskOriginKind,
    TaskPhase,
    TerminalDisposition,
    TitleSourcePolicySnapshot,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.store import (
    FinalLedgerCorruptionError,
    FinalLedgerStore,
    FinalLedgerConflictError,
    IdentityAllocator,
    IdentityReservation,
    LedgerConflictError,
    LedgerCorruptionError,
    LedgerEvent,
    LedgerSealedError,
    MAIN_AGENT_SNAPSHOT_EVENT,
    NameLeaseReleaseBlockedError,
    StoreUnavailableError,
    TaskExecutionStore,
    TASK_SNAPSHOT_EVENT,
)
from core.yichen_llm_workbench.v2.store.auxiliary_cleanup import (
    AUXILIARY_ROOT_ORDER,
    AuxiliaryCleanupManifest,
    _AuxiliaryStoreCleanup,
)
from tests.yichen_llm_workbench.v2.phase_gate import PhaseGate


AUTHORITY = "person/workbench"
HLC = "20260824T071530123456Z-000000"


def _identity() -> AgentIdentity:
    return AgentIdentity(
        agent_authority_namespace=AUTHORITY,
        agent_id=f"orion@{HLC}",
        agent_kind=AgentKind.MAIN,
        english_name_key="orion",
        durable_hlc_time=HLC,
    )


def _name(english_name_key: str = "orion") -> AgentNameSnapshot:
    return AgentNameSnapshot(
        name_ref=f"constellation:{english_name_key}",
        english_name_key=english_name_key,
        zh_cn=f"{english_name_key.title()} CN",
        en=english_name_key.title(),
        category=AgentNameCategory.CONSTELLATION,
        source_authority="test-authority",
        source_version="1",
        catalog_revision="catalog-1",
    )


def _title() -> TitleSourcePolicySnapshot:
    return TitleSourcePolicySnapshot(
        task_port_ref="port:direct-user",
        title_source_policy_ref="title-policy:direct-user",
        title_policy_version="1",
        canonicalizer_version="1",
        title_source_sha256=canonical_sha256({"goal": "Complete task."}),
        title_excerpt="Complete task.",
        placeholder_used=False,
    )


def _final_record(
    execution_id: str = "task-1",
    *,
    finalized_at_unix_ms: int = 20,
    artifacts=(),
    identity: AgentIdentity | None = None,
    name_snapshot: AgentNameSnapshot | None = None,
    name_lease_id: str | None = None,
    caller_ref: str = "caller-1",
) -> FinalLedgerRecord:
    identity = identity or _identity()
    name_snapshot = name_snapshot or _name(identity.english_name_key)
    name_lease_id = name_lease_id or f"name-lease-{execution_id}"
    targets = (
        CleanupTarget(
            target_ref=execution_id,
            target_kind=CleanupTargetKind.TASK_EXECUTION,
            task_execution_id=execution_id,
            agent_owner=None,
        ),
        CleanupTarget(
            target_ref=identity.agent_id,
            target_kind=CleanupTargetKind.MAIN_AGENT,
            task_execution_id=execution_id,
            agent_owner=identity.as_ref(),
        ),
        CleanupTarget(
            target_ref=name_lease_id,
            target_kind=CleanupTargetKind.NAME_LEASE,
            task_execution_id=execution_id,
            agent_owner=identity.as_ref(),
        ),
    )
    return FinalLedgerRecord(
        schema_version="2.0",
        final_record_id=f"final-{execution_id}",
        task_execution_id=execution_id,
        owner=OwnerRef(owner_namespace=AUTHORITY, owner_id="owner-1"),
        origin_kind=TaskOriginKind.WORKBENCH_USER,
        caller_ref=caller_ref,
        task_port_ref="port:direct-user",
        main_agent=FinalMainAgentSnapshot(
            task_execution_id=execution_id,
            task_port_ref="port:direct-user",
            identity=identity,
            name_lease_id=name_lease_id,
            name_lease_state_at_finalization=NameLeaseState.RESERVED,
            name_snapshot=name_snapshot,
            title_snapshot=_title(),
        ),
        lifecycle_state=TaskLifecycleState.TERMINAL,
        terminal_disposition=TerminalDisposition.COMPLETED,
        terminal_reason="Acceptance closed.",
        goal_summary="Complete one bounded task.",
        final_plan_summary="The bounded plan completed.",
        budget_summary=BudgetSummary(
            hard_envelope_sha256="a" * 64,
            total_granted=BudgetVector(wall_time_ms=100),
            total_consumed=BudgetVector(wall_time_ms=75),
            total_refunded=BudgetVector(wall_time_ms=25),
            remaining_at_finalization=BudgetVector(),
            grant_count=1,
            settlement_count=1,
            emergency_fused=False,
        ),
        evidence=(),
        artifacts=artifacts,
        tool_effects=(),
        child_contributions=(),
        errors=(),
        cleanup_continuation_id=f"cleanup-{execution_id}",
        pending_cleanup_targets=targets,
        finalization_barrier_committed=True,
        acceptance_coverage_verified=True,
        required_evidence_committed=True,
        structured_self_review_committed=True,
        open_consultation_request_id=None,
        unclosed_child_assignment_ids=(),
        unclosed_tool_attempt_ids=(),
        continuation_allowed=False,
        committed_by_controller=True,
        finalization_barrier_sequence=1,
        finalization_barrier_at_unix_ms=finalized_at_unix_ms,
        last_ledger_sequence=1,
        created_at_unix_ms=1,
        finalized_at_unix_ms=finalized_at_unix_ms,
    )


def _create_live_task(
    store: TaskExecutionStore,
    record: FinalLedgerRecord,
    *,
    expected_sequence: int = 0,
    main_state: AgentLogicalState = AgentLogicalState.FINALIZING,
) -> None:
    identity = record.main_agent.identity
    owner = record.owner
    task = TaskExecution(
        schema_version="2.0",
        execution_id=record.task_execution_id,
        caller_idempotency_key=f"caller-{record.task_execution_id}",
        task_port_ref=record.task_port_ref,
        owner=owner,
        origin=TaskOriginEnvelope(
            envelope_kind="trusted_task_origin",
            origin_kind=record.origin_kind,
            owner=owner,
            caller_ref=record.caller_ref,
            authenticated=True,
            authentication_context_ref="auth-1",
            beichen_consultation_allowed=False,
        ),
        agent_authority_namespace=identity.agent_authority_namespace,
        main_agent_identity=identity,
        admission_task_settings_sha256=canonical_sha256({"settings": "test"}),
        goal="Complete one bounded task.",
        acceptance_contract=AcceptanceContract(
            summary="Complete the registered acceptance contract.",
            criteria=("Preserve durable evidence.",),
        ),
        lifecycle_state=TaskLifecycleState.TERMINAL,
        terminal_disposition=record.terminal_disposition,
        phase=TaskPhase.RECONCILING,
        generation=1,
        ledger_sequence=expected_sequence + 1,
        final_ledger_record_id=record.final_record_id,
        created_at_unix_ms=record.created_at_unix_ms,
        updated_at_unix_ms=record.finalized_at_unix_ms,
    )
    lease = NameLease(
        lease_id=record.main_agent.name_lease_id,
        lease_kind=NameLeaseKind.MAIN,
        agent=identity.as_ref(),
        name_snapshot=record.main_agent.name_snapshot,
        task_execution_id=record.task_execution_id,
        state=NameLeaseState.RESERVED,
        reserved_at_unix_ms=record.created_at_unix_ms,
        reserved_sequence=0,
    )
    main = MainAgent(
        schema_version="2.0",
        task_execution_id=record.task_execution_id,
        task_port_ref=record.task_port_ref,
        identity=identity,
        name_lease=lease,
        title_snapshot=record.main_agent.title_snapshot,
        state=main_state,
        current_generation=1,
        created_at_unix_ms=record.created_at_unix_ms,
        updated_at_unix_ms=record.finalized_at_unix_ms,
    )
    events = (
        LedgerEvent.create(
            event_id=f"terminal-task-{record.task_execution_id}",
            event_type=TASK_SNAPSHOT_EVENT,
            payload=task.model_dump(mode="json"),
            task_execution_id=record.task_execution_id,
            agent_owner=identity.as_ref(),
            occurred_at_unix_ms=record.finalized_at_unix_ms,
        ),
        LedgerEvent.create(
            event_id=f"terminal-main-{record.task_execution_id}",
            event_type=MAIN_AGENT_SNAPSHOT_EVENT,
            payload=main.model_dump(mode="json"),
            task_execution_id=record.task_execution_id,
            agent_owner=identity.as_ref(),
            occurred_at_unix_ms=record.finalized_at_unix_ms,
        ),
    )
    store.commit(
        record.task_execution_id,
        events,
        expected_sequence=expected_sequence,
        expected_generation=0,
        new_generation=1,
        idempotency_key=f"finalization-{record.task_execution_id}",
        committed_at_unix_ms=record.finalized_at_unix_ms,
    )


def _reserve_main(
    tmp_path: Path,
    execution_id: str,
    english_name_key: str = "orion",
) -> tuple[IdentityAllocator, IdentityReservation]:
    allocator = IdentityAllocator(
        tmp_path,
        name_selector=lambda entries: entries[0],
    )
    reservation = allocator.reserve_main(
        namespace=AUTHORITY,
        task_execution_id=execution_id,
        scoped_external_idempotency_key=(
            canonical_sha256(["test-final-record", execution_id])
        ),
        catalog=(_name(english_name_key),),
        wall_clock=HLC.rsplit("-", 1)[0],
        reserved_at_unix_ms=1,
    )
    return allocator, reservation


def _prepared_task(
    tmp_path: Path,
    execution_id: str = "task-1",
    *,
    english_name_key: str = "orion",
    finalized_at_unix_ms: int = 20,
    with_artifact: bool = False,
) -> tuple[
    IdentityAllocator,
    IdentityReservation,
    TaskExecutionStore,
    FinalLedgerRecord,
]:
    task_store = TaskExecutionStore(tmp_path)
    allocator, reservation = _reserve_main(
        tmp_path,
        execution_id,
        english_name_key,
    )
    base = _final_record(
        execution_id,
        finalized_at_unix_ms=finalized_at_unix_ms,
        identity=reservation.identity,
        name_snapshot=reservation.name_lease.name_snapshot,
        name_lease_id=reservation.name_lease.lease_id,
    )
    if not with_artifact:
        _create_live_task(task_store, base)
        return allocator, reservation, task_store, base
    task_store.commit(
        execution_id,
        (
            LedgerEvent.create(
                event_id=f"artifact-phase-{execution_id}",
                event_type="test.fact",
                payload={"phase": "artifact_capture"},
                task_execution_id=execution_id,
                occurred_at_unix_ms=base.created_at_unix_ms,
            ),
        ),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key=f"artifact-phase-{execution_id}",
        committed_at_unix_ms=base.created_at_unix_ms,
    )
    artifact = task_store.put_artifact(
        execution_id,
        b"selected final evidence",
        media_type="text/plain",
    )
    final_record = base.model_copy(
        update={
            "artifacts": (artifact,),
            "finalization_barrier_sequence": 2,
            "last_ledger_sequence": 2,
        }
    )
    _create_live_task(task_store, final_record, expected_sequence=1)
    return (
        allocator,
        reservation,
        task_store,
        final_record,
    )


def _complete_non_name_targets(
    store: FinalLedgerStore,
    record: FinalLedgerRecord,
    *,
    committed_at_unix_ms: int = 21,
) -> None:
    for index, target in enumerate(
        (
            item
            for item in record.pending_cleanup_targets
            if item.target_kind
            not in {CleanupTargetKind.TASK_EXECUTION, CleanupTargetKind.NAME_LEASE}
        ),
        start=1,
    ):
        store.complete_cleanup_target(
            final_record_id=record.final_record_id,
            target_ref=target.target_ref,
            committed_at_unix_ms=committed_at_unix_ms + index,
        )


def _ack_terminal_report(
    store: FinalLedgerStore,
    record: FinalLedgerRecord,
) -> None:
    report = derive_terminal_report(record)
    store.terminal_reports.acknowledge(
        record,
        report.report_sha256,
        terminal_report_recipient_scope_sha256(record),
        TerminalReportAckDisposition.ACCEPTED,
        None,
        "test-terminal-report-ack:"
        + canonical_sha256({"final_record_id": record.final_record_id}),
        record.finalized_at_unix_ms + 1,
    )


def _retire_task_history(
    root: Path,
    *,
    execution_id: str = "task-retained-history",
    finalized_at_unix_ms: int = 20,
) -> tuple[FinalLedgerStore, TaskExecutionStore, FinalLedgerRecord]:
    allocator, _reservation, task_store, record = _prepared_task(
        root,
        execution_id,
        finalized_at_unix_ms=finalized_at_unix_ms,
    )
    store = FinalLedgerStore(root)
    store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(
        store,
        record,
        committed_at_unix_ms=finalized_at_unix_ms,
    )
    assert store.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    store.complete_main_name_lease(
        final_record_id=record.final_record_id,
        identity_allocator=allocator,
    )
    _ack_terminal_report(store, record)
    return store, task_store, record


def _seed_auxiliary_roots(
    data_root: Path,
    execution_id: str,
) -> dict[str, tuple[Path, Path, tuple[Path, ...]]]:
    from core.yichen_llm_workbench.v2.effect_queue import (
        DurableEffectQueueItem,
        _claim_identity_sha256,
        _claim_receipt,
    )
    from core.yichen_llm_workbench.v2.lifecycle import EffectStartSinkClaim
    from tests.yichen_llm_workbench.v2.test_effect_queue import _claim_request

    seeded: dict[str, tuple[Path, Path, tuple[Path, ...]]] = {}

    identity_suffix = hashlib.sha256(execution_id.encode("utf-8")).hexdigest()[:16]
    base_claim = _claim_request()
    effect_request = base_claim.request.model_copy(
        update={
            "task_execution_id": execution_id,
            "command_id": f"provider-call-{identity_suffix}",
            "idempotency_key": f"provider-attempt-{identity_suffix}",
            "intent_ref": f"provider-attempt-{identity_suffix}",
            "lease_fence": base_claim.request.lease_fence.model_copy(
                update={"task_execution_id": execution_id}
            ),
        }
    )
    claim_request = base_claim.model_copy(
        update={
            "request": effect_request,
            "request_sha256": canonical_sha256(effect_request),
        }
    )
    effect_key = _claim_identity_sha256(claim_request)
    queue_item_ref = f"effect-claim-{effect_key[:48]}"
    claim_receipt = _claim_receipt(
        claim_request,
        queue_item_ref=queue_item_ref,
    )
    effect_claim = EffectStartSinkClaim(
        authority_ref=effect_request.authority_ref,
        kind=effect_request.kind,
        task_execution_id=execution_id,
        idempotency_key=effect_request.idempotency_key,
        authorization_payload_sha256=claim_request.authorization_payload_sha256,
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
        sink_claim_ref=queue_item_ref,
        sink_claim_receipt=claim_receipt,
        sink_claim_sha256=canonical_sha256(claim_receipt),
        started_at_unix_ms=claim_request.trusted_now_unix_ms,
        artifact_refs=effect_request.artifact_refs,
    )
    effect_item = DurableEffectQueueItem(
        queue_item_ref=queue_item_ref,
        claim_identity_sha256=effect_key,
        claim_request=claim_request,
        claim_request_sha256=canonical_sha256(claim_request),
        sink_claim=effect_claim,
        enqueued_at_unix_ms=effect_claim.started_at_unix_ms,
    )
    effect_root = data_root / "v2_effect_queue" / "claims"
    effect_lock = data_root / "v2_effect_queue" / ".locks" / f"{effect_key}.lock"
    effect_root.mkdir(parents=True, exist_ok=True)
    effect_lock.parent.mkdir(parents=True, exist_ok=True)
    effect_path = effect_root / f"{effect_key}.json"
    effect_path.write_text(
        json.dumps(effect_item.model_dump(mode="json"), sort_keys=True),
        encoding="utf-8",
    )
    effect_lock.touch()
    seeded["v2_effect_queue"] = (
        effect_path,
        effect_root / f".cleanup-{effect_key}.json",
        (effect_lock,),
    )

    ledger_layouts = (
        (
            "v2_provider_attempts",
            ("v2_provider_attempts", "attempts"),
            "provider-attempt:",
            "provider_attempt",
        ),
        (
            "v2_child_runtime",
            ("v2_child_runtime", "executions"),
            "b08-child-runtime:",
            "b08_child_runtime",
        ),
        (
            "v2_child_completion_delivery",
            ("v2_child_completion_delivery", "items"),
            "b08-completion-delivery:",
            "b08_completion_delivery",
        ),
        (
            "v2_child_consume_authorizations",
            ("v2_child_consume_authorizations", "items"),
            "b08-child-consume:",
            "b08_child_consume_authorization",
        ),
    )
    for (
        root_kind,
        item_root_parts,
        ledger_id_prefix,
        ledger_kind,
    ) in ledger_layouts:
        key = hashlib.sha256(f"{root_kind}:{execution_id}".encode("utf-8")).hexdigest()
        writer_lock = data_root / root_kind / ".locks" / f"{key}.lock"
        additional_locks: tuple[Path, ...] = ()
        if root_kind == "v2_child_runtime":
            additional_locks = (
                data_root / root_kind / ".locks" / f"{key}.dispatch.lock",
            )
        elif root_kind == "v2_provider_attempts":
            additional_locks = (
                data_root / root_kind / ".dispatch_locks" / f"{key}.lock",
            )
        item_root = data_root.joinpath(*item_root_parts)
        item_path = item_root / key
        writer_lock.parent.mkdir(parents=True, exist_ok=True)
        ledger = store_module.ImmutableJsonLedger(
            item_path,
            ledger_id=f"{ledger_id_prefix}{key}",
            ledger_kind=ledger_kind,
            writer_lock_path=writer_lock,
        )
        ledger.commit(
            (
                LedgerEvent.create(
                    event_id=f"aux-{root_kind}-{key[:16]}",
                    event_type="test.fact",
                    payload={"root_kind": root_kind},
                    task_execution_id=execution_id,
                    occurred_at_unix_ms=2,
                ),
            ),
            expected_sequence=0,
            expected_generation=0,
            new_generation=1,
            idempotency_key=f"aux-{root_kind}-{key[:16]}",
            committed_at_unix_ms=2,
        )
        for lock_path in additional_locks:
            lock_path.parent.mkdir(parents=True, exist_ok=True)
            lock_path.touch()
        seeded[root_kind] = (
            item_path,
            item_root / f".cleanup-{key}",
            (*additional_locks, writer_lock),
        )
    return seeded


@pytest.mark.parametrize(
    "target_kind",
    ("task_seal", "final_record", "cleanup_receipt"),
)
def test_final_ledger_decision_reads_pin_exact_file_identity(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    target_kind: str,
) -> None:
    _allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    final_store = FinalLedgerStore(tmp_path)
    final_store.commit_final_record(record, task_store=task_store)

    if target_kind == "task_seal":
        target = task_store._seal_path(record.task_execution_id)
        read = partial(task_store._validate_finalization_seal, record)
    elif target_kind == "final_record":
        target = final_store.record_path(record.task_execution_id)
        read = partial(final_store.load_record, record.task_execution_id)
    elif target_kind == "cleanup_receipt":
        cleanup_target = next(
            item
            for item in record.pending_cleanup_targets
            if item.target_kind is CleanupTargetKind.MAIN_AGENT
        )
        final_store.complete_cleanup_target(
            final_record_id=record.final_record_id,
            target_ref=cleanup_target.target_ref,
            committed_at_unix_ms=21,
        )
        target = next(
            final_store._receipt_dir(record.task_execution_id).glob("*.json")
        )
        read = partial(final_store.load_cleanup_continuation, record)
    replacement = tmp_path / f"replacement-{target_kind}.json"
    replacement.write_bytes(target.read_bytes())
    original = store_module._PinnedRegularFileAuthority.read_bytes
    attempted = False
    replacement_blocked = False

    def replace_while_pinned(authority):
        nonlocal attempted, replacement_blocked
        payload = original(authority)
        if authority.path == target and not attempted:
            attempted = True
            try:
                replacement.replace(target)
            except OSError:
                replacement_blocked = True
        return payload

    monkeypatch.setattr(
        store_module._PinnedRegularFileAuthority,
        "read_bytes",
        replace_while_pinned,
    )
    failed_closed = False
    try:
        read()
    except (
        FinalLedgerCorruptionError,
        LedgerConflictError,
        LedgerCorruptionError,
        StoreUnavailableError,
    ):
        failed_closed = True

    assert attempted
    assert replacement_blocked or failed_closed


def test_final_record_commits_before_independent_cleanup_and_preserves_artifact(
    tmp_path: Path,
) -> None:
    allocator, _reservation, task_store, record = _prepared_task(
        tmp_path,
        with_artifact=True,
    )
    final_store = FinalLedgerStore(tmp_path)
    assert final_store.commit_final_record(record, task_store=task_store) == record
    assert final_store.record_path("task-1").exists()
    assert task_store.has_live_task("task-1")
    artifact = record.artifacts[0]
    assert (
        final_store.read_final_artifact("task-1", artifact)
        == b"selected final evidence"
    )
    with pytest.raises(LedgerSealedError):
        task_store.commit(
            "task-1",
            (
                LedgerEvent.create(
                    event_id="post-final-append",
                    event_type="test.fact",
                    payload={"forbidden": True},
                    task_execution_id="task-1",
                    occurred_at_unix_ms=100,
                ),
            ),
            expected_sequence=1,
            expected_generation=1,
            idempotency_key="post-final-append",
            committed_at_unix_ms=100,
        )
    with pytest.raises(LedgerSealedError):
        task_store.put_artifact(
            record.task_execution_id,
            b"post-terminal-artifact",
            media_type="text/plain",
        )
    with pytest.raises(LedgerSealedError):
        task_store.save_checkpoint(
            record.task_execution_id,
            expected_sequence=record.last_ledger_sequence,
            expected_generation=1,
            expected_checkpoint_payload_sha256=None,
            checkpoint_kind="post_terminal",
            payload={"forbidden": True},
            created_at_unix_ms=101,
        )

    continuation = final_store.load_cleanup_continuation(record)
    assert continuation.state is CleanupContinuationState.PENDING
    assert continuation.last_committed_sequence == record.last_ledger_sequence + 1
    _complete_non_name_targets(final_store, record)
    continuation = final_store.load_cleanup_continuation(record)
    assert continuation.state is CleanupContinuationState.RUNNING
    assert task_store.has_live_task("task-1")
    assert final_store.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    assert not task_store.has_live_task("task-1")
    final_store.complete_main_name_lease(
        final_record_id=record.final_record_id,
        identity_allocator=allocator,
    )
    assert (
        final_store.load_cleanup_continuation(record).state
        is CleanupContinuationState.COMPLETED
    )
    assert final_store.load_record("task-1") == record


def test_live_inventory_keeps_terminal_and_finalized_live_until_cleanup(
    tmp_path: Path,
) -> None:
    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    final_store = FinalLedgerStore(tmp_path)

    assert task_store.list_live_execution_ids() == (record.task_execution_id,)
    final_store.commit_final_record(record, task_store=task_store)
    assert task_store.list_live_execution_ids() == (record.task_execution_id,)

    _complete_non_name_targets(final_store, record)
    assert final_store.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    final_store.complete_main_name_lease(
        final_record_id=record.final_record_id,
        identity_allocator=allocator,
    )
    assert final_store.load_record(record.task_execution_id) == record
    assert task_store.list_live_execution_ids() == ()


def test_live_cleanup_waits_for_inventory_and_artifact_pins(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    for reader_kind in ("inventory", "artifact"):
        root = tmp_path / reader_kind
        _allocator, _reservation, task_store, record = _prepared_task(
            root,
            with_artifact=True,
        )
        final_store = FinalLedgerStore(root)
        final_store.commit_final_record(record, task_store=task_store)
        _complete_non_name_targets(final_store, record)
        reader = TaskExecutionStore(root)
        task_path = reader.task_path(record.task_execution_id)
        task_lock_path = reader._task_lock_path(record.task_execution_id)
        artifact = record.artifacts[0]
        gate = PhaseGate(f"live cleanup after {reader_kind} pins release")
        rename_calls: list[tuple[Path, Path]] = []

        def pause_reader() -> None:
            gate.enter(
                store_module._writer_file_lock_key(task_lock_path)
                in store_module._active_writer_file_locks()
            )
            gate.wait_for_release(timeout=5)

        with monkeypatch.context() as patch:
            if reader_kind == "inventory":
                original_inventory = reader._inventory_execution_id_authority_held

                def paused_inventory(path: Path):
                    pause_reader()
                    return original_inventory(path)

                patch.setattr(
                    reader,
                    "_inventory_execution_id_authority_held",
                    paused_inventory,
                )
                read = reader.list_live_execution_ids
                expected_read = (record.task_execution_id,)
            else:
                blob_path = task_path / "artifacts" / f"{artifact.sha256}.blob"
                original_read = store_module._PinnedRegularFileAuthority.read_bytes

                def paused_artifact(authority):
                    if authority.path == blob_path:
                        pause_reader()
                    return original_read(authority)

                patch.setattr(
                    store_module._PinnedRegularFileAuthority,
                    "read_bytes",
                    paused_artifact,
                )
                read = partial(reader.read_artifact, record.task_execution_id, artifact)
                expected_read = b"selected final evidence"

            original_replace = store_module.os.replace

            def observed_replace(source, destination, *args, **kwargs):
                if Path(source) == task_path:
                    rename_calls.append((Path(source), Path(destination)))
                return original_replace(source, destination, *args, **kwargs)

            patch.setattr(store_module.os, "replace", observed_replace)
            gate.install_contender_context_type_observer(
                patch,
                store_module._WriterFileLock,
                matches=lambda lock: lock._path == task_lock_path,
            )
            with ThreadPoolExecutor(max_workers=2) as pool:
                reading = pool.submit(gate.run_worker, "holder", read)
                try:
                    assert gate.wait_until_entered(timeout=5) is True
                    cleanup = pool.submit(
                        gate.run_worker,
                        "contender",
                        final_store.continue_live_cleanup,
                        final_record_id=record.final_record_id,
                        task_store=task_store,
                    )
                    gate.assert_contender_waiting(cleanup, timeout=5)
                    assert rename_calls == []
                finally:
                    gate.release()
                assert gate.join(reading, timeout=5) == expected_read
                assert gate.join(cleanup, timeout=5) is True

        assert rename_calls == [
            (task_path, task_store._deleting_path(record.task_execution_id))
        ]
        assert not task_path.exists()
        assert not task_store._deleting_path(record.task_execution_id).exists()
        assert final_store.load_record(record.task_execution_id) == record
        assert (
            final_store.read_final_artifact(record.task_execution_id, artifact)
            == b"selected final evidence"
        )


def test_auxiliary_cleanup_follows_final_record_and_closes_all_five_roots(
    tmp_path: Path,
) -> None:
    observed_stages: list[str] = []

    def observe_final_record_order(stage: str, _path: Path) -> None:
        if not (
            stage.startswith("auxiliary_cleanup.v2_")
            and stage.endswith(".after_tombstone_move")
        ):
            return
        assert final_store.record_path(record.task_execution_id).is_file()
        observed_stages.append(stage)

    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    target_items = _seed_auxiliary_roots(tmp_path, record.task_execution_id)
    unrelated_items = _seed_auxiliary_roots(tmp_path, "task-unrelated")
    final_store = FinalLedgerStore(
        tmp_path,
        fault_injector=observe_final_record_order,
    )
    final_store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(final_store, record)
    assert (
        allocator.load_projection(AUTHORITY)
        .lease_by_id(record.main_agent.name_lease_id)
        .state
        is NameLeaseState.RESERVED
    )

    assert final_store.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    root_order = (
        "v2_effect_queue",
        "v2_provider_attempts",
        "v2_child_runtime",
        "v2_child_completion_delivery",
        "v2_child_consume_authorizations",
    )
    assert observed_stages == [
        f"auxiliary_cleanup.{root_kind}.after_tombstone_move"
        for root_kind in root_order
    ]
    assert final_store.load_record(record.task_execution_id) == record
    assert not task_store.has_live_task(record.task_execution_id)
    assert final_store.load_cleanup_continuation(record).pending_target_refs == (
        record.main_agent.name_lease_id,
    )
    assert (
        allocator.load_projection(AUTHORITY)
        .lease_by_id(record.main_agent.name_lease_id)
        .state
        is NameLeaseState.RESERVED
    )
    for source, tombstone, lock_paths in target_items.values():
        assert not source.exists()
        assert not tombstone.exists()
        assert all(not path.exists() for path in lock_paths)
    assert all(source.exists() for source, _tombstone, _locks in unrelated_items.values())

    manifest, receipts = final_store.load_auxiliary_cleanup(
        final_record_id=record.final_record_id
    )
    assert manifest is not None
    assert manifest.post_final_record_commit is True
    assert manifest.retained_history_required is True
    assert tuple(target.root_kind.value for target in manifest.targets) == root_order
    assert all(len(target.item_keys) == 1 for target in manifest.targets)
    assert tuple(receipt.root_kind.value for receipt in receipts) == root_order
    assert all(receipt.item_count == 1 for receipt in receipts)
    assert all(receipt.verified_absent is True for receipt in receipts)
    history_root = task_store.retained_history_data_root(record.task_execution_id)
    assert task_store.open_retained_history_store(record) is not None
    restarted_store = TaskExecutionStore(tmp_path)
    retained_store = restarted_store.open_retained_history_store(record)
    assert retained_store is not None
    assert retained_store.read_transactions(record.task_execution_id)[-1].sequence == (
        record.last_ledger_sequence
    )
    for root_kind, (source, _tombstone, _lock_paths) in target_items.items():
        retained = history_root / source.relative_to(tmp_path)
        assert retained.exists() is (root_kind != "v2_effect_queue")
    task_receipt = next(
        receipt
        for receipt in final_store._read_receipts(record)
        if receipt.target.target_kind is CleanupTargetKind.TASK_EXECUTION
    )
    assert task_receipt.committed_at_unix_ms >= max(
        receipt.committed_at_unix_ms for receipt in receipts
    )
    assert all(
        receipt.target.target_kind is not CleanupTargetKind.NAME_LEASE
        for receipt in final_store._read_receipts(record)
    )

    final_store.complete_main_name_lease(
        final_record_id=record.final_record_id,
        identity_allocator=allocator,
    )
    assert (
        allocator.load_projection(AUTHORITY)
        .lease_by_id(record.main_agent.name_lease_id)
        .state
        is NameLeaseState.RELEASED
    )
    assert (
        final_store.load_cleanup_continuation(record).state
        is CleanupContinuationState.COMPLETED
    )

    assert final_store.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    assert final_store.load_auxiliary_cleanup(
        final_record_id=record.final_record_id
    ) == (manifest, receipts)


def test_auxiliary_cleanup_failure_keeps_live_task_and_recovers_without_receipt(
    tmp_path: Path,
) -> None:
    class Fault:
        triggered = False

        def __call__(self, stage: str, _path: Path) -> None:
            if (
                stage
                == "auxiliary_cleanup.v2_provider_attempts.after_tombstone_move"
                and not self.triggered
            ):
                self.triggered = True
                raise OSError("injected provider-attempt cleanup crash")

    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    target_items = _seed_auxiliary_roots(tmp_path, record.task_execution_id)
    crashing = FinalLedgerStore(tmp_path, fault_injector=Fault())
    crashing.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(crashing, record)

    with pytest.raises(StoreUnavailableError):
        crashing.continue_live_cleanup(
            final_record_id=record.final_record_id,
            task_store=task_store,
        )
    assert task_store.has_live_task(record.task_execution_id)
    assert (
        allocator.load_projection(AUTHORITY)
        .lease_by_id(record.main_agent.name_lease_id)
        .state
        is NameLeaseState.RESERVED
    )
    manifest, receipts = crashing.load_auxiliary_cleanup(
        final_record_id=record.final_record_id
    )
    assert manifest is not None
    assert tuple(receipt.root_kind.value for receipt in receipts) == (
        "v2_effect_queue",
    )
    provider_source, provider_tombstone, _provider_locks = target_items[
        "v2_provider_attempts"
    ]
    assert not provider_source.exists()
    assert provider_tombstone.exists()

    recovered = FinalLedgerStore(tmp_path)
    [recovery] = recovered.recover_finalizations(task_store=task_store)
    assert recovery.live_state_present is False
    assert not task_store.has_live_task(record.task_execution_id)
    assert recovered.load_cleanup_continuation(record).pending_target_refs == (
        record.main_agent.name_lease_id,
    )
    assert (
        allocator.load_projection(AUTHORITY)
        .lease_by_id(record.main_agent.name_lease_id)
        .state
        is NameLeaseState.RESERVED
    )
    recovered_manifest, recovered_receipts = recovered.load_auxiliary_cleanup(
        final_record_id=record.final_record_id
    )
    assert recovered_manifest == manifest
    assert tuple(receipt.root_kind.value for receipt in recovered_receipts) == (
        "v2_effect_queue",
        "v2_provider_attempts",
        "v2_child_runtime",
        "v2_child_completion_delivery",
        "v2_child_consume_authorizations",
    )
    for source, tombstone, lock_paths in target_items.values():
        assert not source.exists()
        assert not tombstone.exists()
        assert all(not path.exists() for path in lock_paths)
    recovered.complete_main_name_lease(
        final_record_id=record.final_record_id,
        identity_allocator=allocator,
    )
    assert (
        recovered.load_cleanup_continuation(record).state
        is CleanupContinuationState.COMPLETED
    )


def test_auxiliary_cleanup_scans_each_live_root_only_once(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    _seed_auxiliary_roots(tmp_path, record.task_execution_id)
    _seed_auxiliary_roots(tmp_path, "task-unrelated")
    store = FinalLedgerStore(tmp_path)
    store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(store, record)
    scans: list[str] = []
    original = _AuxiliaryStoreCleanup._execution_keys

    def counted(cleanup, layout, execution_id):
        scans.append(layout.kind.value)
        return original(cleanup, layout, execution_id)

    monkeypatch.setattr(_AuxiliaryStoreCleanup, "_execution_keys", counted)
    assert store.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    assert scans == [item.value for item in AUXILIARY_ROOT_ORDER]
    store.complete_main_name_lease(
        final_record_id=record.final_record_id,
        identity_allocator=allocator,
    )


def test_auxiliary_cleanup_rejects_invalid_formal_effect_binding(
    tmp_path: Path,
) -> None:
    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    items = _seed_auxiliary_roots(tmp_path, record.task_execution_id)
    effect_path, _tombstone, _locks = items["v2_effect_queue"]
    payload = json.loads(effect_path.read_text(encoding="utf-8"))
    payload["sink_claim"]["request_sha256"] = "0" * 64
    effect_path.write_text(json.dumps(payload), encoding="utf-8")

    store = FinalLedgerStore(tmp_path)
    store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(store, record)
    with pytest.raises(FinalLedgerCorruptionError):
        store.continue_live_cleanup(
            final_record_id=record.final_record_id,
            task_store=task_store,
        )
    assert task_store.has_live_task(record.task_execution_id)
    assert store.load_auxiliary_cleanup(final_record_id=record.final_record_id) == (
        None,
        (),
    )
    assert all(source.exists() for source, _tombstone, _locks in items.values())
    assert (
        allocator.load_projection(AUTHORITY)
        .lease_by_id(record.main_agent.name_lease_id)
        .state
        is NameLeaseState.RESERVED
    )


def test_auxiliary_cleanup_task_receipt_failure_recovers_after_live_delete(
    tmp_path: Path,
) -> None:
    class Fault:
        enabled = False
        triggered = False

        def __call__(self, stage: str, _path: Path) -> None:
            if (
                self.enabled
                and stage == "cleanup_receipt.before_replace"
                and not self.triggered
            ):
                self.triggered = True
                raise OSError("injected TaskExecution receipt crash")

    fault = Fault()
    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    items = _seed_auxiliary_roots(tmp_path, record.task_execution_id)
    crashing = FinalLedgerStore(tmp_path, fault_injector=fault)
    crashing.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(crashing, record)
    fault.enabled = True

    with pytest.raises(StoreUnavailableError):
        crashing.continue_live_cleanup(
            final_record_id=record.final_record_id,
            task_store=task_store,
        )
    assert not task_store.has_live_task(record.task_execution_id)
    continuation = crashing.load_cleanup_continuation(record)
    assert continuation.pending_target_refs == (
        record.task_execution_id,
        record.main_agent.name_lease_id,
    )
    manifest, receipts = crashing.load_auxiliary_cleanup(
        final_record_id=record.final_record_id
    )
    assert manifest is not None
    assert len(receipts) == 5
    assert all(not source.exists() for source, _tombstone, _locks in items.values())
    assert (
        allocator.load_projection(AUTHORITY)
        .lease_by_id(record.main_agent.name_lease_id)
        .state
        is NameLeaseState.RESERVED
    )

    recovered = FinalLedgerStore(tmp_path)
    [recovery] = recovered.recover_finalizations(task_store=task_store)
    assert recovery.live_state_present is False
    assert recovered.load_cleanup_continuation(record).pending_target_refs == (
        record.main_agent.name_lease_id,
    )
    assert (
        allocator.load_projection(AUTHORITY)
        .lease_by_id(record.main_agent.name_lease_id)
        .state
        is NameLeaseState.RESERVED
    )
    recovered.complete_main_name_lease(
        final_record_id=record.final_record_id,
        identity_allocator=allocator,
    )
    assert (
        recovered.load_cleanup_continuation(record).state
        is CleanupContinuationState.COMPLETED
    )


def test_auxiliary_cleanup_finishes_legacy_completed_continuation(
    tmp_path: Path,
) -> None:
    _allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    store = FinalLedgerStore(tmp_path)
    store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(store, record)
    task_target = next(
        target
        for target in record.pending_cleanup_targets
        if target.target_kind is CleanupTargetKind.TASK_EXECUTION
    )
    with store_module._WriterFileLock(
        store._execution_lock_path(record.task_execution_id)
    ):
        store._complete_cleanup_target_locked(
            record=record,
            target_ref=task_target.target_ref,
            allow_name_lease=False,
            allow_task_execution=True,
        )
        store._complete_cleanup_target_locked(
            record=record,
            target_ref=record.main_agent.name_lease_id,
            allow_name_lease=True,
            allow_task_execution=False,
        )
    assert (
        store.load_cleanup_continuation(record).state
        is CleanupContinuationState.COMPLETED
    )
    assert task_store.has_live_task(record.task_execution_id)

    assert store.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    assert not task_store.has_live_task(record.task_execution_id)
    assert (
        store.load_cleanup_continuation(record).state
        is CleanupContinuationState.COMPLETED
    )
    manifest, receipts = store.load_auxiliary_cleanup(
        final_record_id=record.final_record_id
    )
    assert manifest is not None
    assert len(receipts) == 5


def test_auxiliary_cleanup_recovers_a_legacy_four_root_manifest(
    tmp_path: Path,
) -> None:
    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    store = FinalLedgerStore(tmp_path)
    store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(store, record)
    legacy_targets = _AuxiliaryStoreCleanup(tmp_path).inventory(
        record.task_execution_id
    )[:-1]
    manifest = AuxiliaryCleanupManifest(
        manifest_id="aux-cleanup-legacy-four-roots",
        final_record_id=record.final_record_id,
        final_record_sha256=canonical_sha256(record),
        task_execution_id=record.task_execution_id,
        post_final_record_commit=True,
        targets=legacy_targets,
        created_at_unix_ms=record.finalized_at_unix_ms,
    )
    manifest_path = store._auxiliary_cleanup_manifest_path(
        record.task_execution_id
    )
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    store._auxiliary_cleanup_receipt_dir(record.task_execution_id).mkdir(
        parents=True,
        exist_ok=True,
    )
    manifest_path.write_text(manifest.model_dump_json(), encoding="utf-8")

    assert store.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    recovered_manifest, receipts = store.load_auxiliary_cleanup(
        final_record_id=record.final_record_id
    )
    assert recovered_manifest == manifest
    assert tuple(receipt.root_kind for receipt in receipts) == tuple(
        target.root_kind for target in legacy_targets
    )
    store.complete_main_name_lease(
        final_record_id=record.final_record_id,
        identity_allocator=allocator,
    )


def test_live_inventory_rejects_final_record_and_seal_digest_conflict(
    tmp_path: Path,
) -> None:
    _allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    final_store = FinalLedgerStore(tmp_path)
    final_store.commit_final_record(record, task_store=task_store)
    payload = json.loads(
        final_store.record_path(record.task_execution_id).read_text(encoding="utf-8")
    )
    payload["terminal_reason"] = "Conflicting terminal reason."
    final_store.record_path(record.task_execution_id).write_text(
        json.dumps(payload),
        encoding="utf-8",
    )

    with pytest.raises(LedgerCorruptionError, match="conflicts with its canonical"):
        task_store.list_live_execution_ids()


def test_startup_blocks_finalized_live_cleanup_before_scheduler_recovery(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    final_store = FinalLedgerStore(tmp_path)
    final_store.commit_final_record(record, task_store=task_store)

    class NeverCalledInputs:
        def authenticate(self, *_args, **_kwargs):
            raise AssertionError("origin authentication must remain blocked")

        def resolve_title(self, *_args, **_kwargs):
            raise AssertionError("title resolution must remain blocked")

    def must_not_resume(*_args, **_kwargs):
        raise AssertionError("mutable startup recovery must remain blocked")

    scheduler = DurableMainScheduler(task_store)
    inputs = NeverCalledInputs()
    admission = AdmissionController(
        task_store=task_store,
        identity_allocator=allocator,
        name_catalog=NameCatalog.load_managed(),
        title_resolver=inputs,
        origin_authenticator=inputs,
        scheduler=scheduler,
        task_settings_provider=lambda: WorkbenchV2Settings(
            default_main_model_ref="model:test-chat",
            role_default_model_refs=RoleModelDefaults(chat="model:test-chat"),
            allowed_child_model_refs=("model:test-chat",),
        ),
        wall_clock=lambda: datetime(2026, 8, 24, tzinfo=timezone.utc),
        now_ms=lambda: 1_777_000_000_000,
    )
    leases = MainSessionLeaseManager(task_store)
    coordinator = B04StartupRecoveryCoordinator(
        final_store=final_store,
        task_store=task_store,
        admission=admission,
        scheduler=scheduler,
        lease_manager=leases,
    )
    monkeypatch.setattr(admission, "_recover_pending_with_publications", must_not_resume)
    monkeypatch.setattr(scheduler, "_recover_for_startup", must_not_resume)
    monkeypatch.setattr(leases, "recover", must_not_resume)

    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(startup_authority=startup_authority)
    assert result.startup_state == "blocked"
    assert result.scheduler is None
    assert result.startup_blockers[0].blocker_kind == (
        "finalized_live_cleanup_pending"
    )
    assert result.startup_blockers[0].final_record_id == record.final_record_id


def test_final_written_live_not_deleted_recovers_idempotently(tmp_path: Path) -> None:
    class Fault:
        triggered = False

        def __call__(self, stage: str, _path: Path) -> None:
            if stage == "final_record.after_replace" and not self.triggered:
                self.triggered = True
                raise OSError("injected post-commit crash")

    _allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    crashing = FinalLedgerStore(tmp_path, fault_injector=Fault())
    with pytest.raises(StoreUnavailableError):
        crashing.commit_final_record(record, task_store=task_store)
    assert crashing.record_path("task-1").exists()
    assert task_store.has_live_task("task-1")

    recovered_store = FinalLedgerStore(tmp_path)
    recovered = recovered_store.recover_finalizations(task_store=task_store)
    assert len(recovered) == 1
    assert recovered[0].live_state_present is True
    assert recovered[0].cleanup_continuation.state is CleanupContinuationState.PENDING
    assert recovered_store.commit_final_record(record, task_store=task_store) == record


def test_durable_task_seal_recovers_before_final_record_publication(
    tmp_path: Path,
) -> None:
    class Fault:
        triggered = False

        def __call__(self, stage: str, _path: Path) -> None:
            if stage == "task_seal.after_replace" and not self.triggered:
                self.triggered = True
                raise OSError("injected post-seal crash")

    _allocator, _reservation, _task_store, record = _prepared_task(tmp_path)
    crashing_task_store = TaskExecutionStore(tmp_path, fault_injector=Fault())
    final_store = FinalLedgerStore(tmp_path)
    with pytest.raises(StoreUnavailableError):
        final_store.commit_final_record(record, task_store=crashing_task_store)
    assert not final_store.record_path(record.task_execution_id).exists()

    with pytest.raises(LedgerSealedError):
        TaskExecutionStore(tmp_path).commit(
            record.task_execution_id,
            (
                LedgerEvent.create(
                    event_id="post-seal-append",
                    event_type="test.fact",
                    payload={"forbidden": True},
                    task_execution_id=record.task_execution_id,
                    occurred_at_unix_ms=100,
                ),
            ),
            expected_sequence=record.last_ledger_sequence,
            expected_generation=1,
            idempotency_key="post-seal-append",
            committed_at_unix_ms=100,
        )
    assert (
        final_store.commit_final_record(
            record,
            task_store=TaskExecutionStore(tmp_path),
        )
        == record
    )


def test_final_commit_holds_the_canonical_task_writer_fence(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    gate = PhaseGate("final publication canonical writer fence")

    class PauseFinalPublication:
        def __call__(self, stage: str, _path: Path) -> None:
            if stage == "final_record.before_replace":
                gate.enter((stage, _path))
                gate.wait_for_release(timeout=5)

    _allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    pause = PauseFinalPublication()
    final_store = FinalLedgerStore(tmp_path, fault_injector=pause)
    competing_task_store = TaskExecutionStore(tmp_path)
    gate.install_contender_lock_factory_observer(
        monkeypatch,
        store_module,
        "_startup_gate_thread_lock",
        matches=lambda data_root: Path(data_root).absolute() == task_store.data_root,
    )
    terminal_head = task_store.load_head(record.task_execution_id)
    append_event = LedgerEvent.create(
        event_id="concurrent-post-terminal-append",
        event_type="test.fact",
        payload={"forbidden": True},
        task_execution_id=record.task_execution_id,
        occurred_at_unix_ms=100,
    )
    with ThreadPoolExecutor(max_workers=2) as executor:
        final_future = executor.submit(
            gate.run_worker,
            "holder",
            final_store.commit_final_record,
            record,
            task_store=task_store,
        )
        gate.wait_until_entered(timeout=5)
        append_future = executor.submit(
            gate.run_worker,
            "contender",
            competing_task_store.commit,
            record.task_execution_id,
            (append_event,),
            expected_sequence=record.last_ledger_sequence,
            expected_generation=terminal_head.generation,
            idempotency_key="concurrent-post-terminal-append",
            committed_at_unix_ms=100,
        )
        try:
            gate.assert_contender_waiting(append_future, timeout=5)
        finally:
            gate.release()
        assert gate.join(final_future, timeout=5) == record
        with pytest.raises(LedgerSealedError):
            gate.join(append_future, timeout=5)
    assert task_store.load_head(record.task_execution_id).sequence == (
        record.last_ledger_sequence
    )


def test_cleanup_receipt_written_projection_not_advanced_rebuilds(
    tmp_path: Path,
) -> None:
    class Fault:
        enabled = False
        receipt_written = False

        def __call__(self, stage: str, _path: Path) -> None:
            if self.enabled and stage == "cleanup_receipt.after_replace":
                self.receipt_written = True
            if (
                self.enabled
                and self.receipt_written
                and stage == "cleanup_continuation.before_replace"
            ):
                self.enabled = False
                raise OSError("injected projection crash")

    fault = Fault()
    _allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    store = FinalLedgerStore(tmp_path, fault_injector=fault)
    store.commit_final_record(record, task_store=task_store)
    fault.enabled = True
    target = next(
        item
        for item in record.pending_cleanup_targets
        if item.target_kind is CleanupTargetKind.MAIN_AGENT
    )
    with pytest.raises(StoreUnavailableError):
        store.complete_cleanup_target(
            final_record_id=record.final_record_id,
            target_ref=target.target_ref,
            committed_at_unix_ms=21,
        )
    rebuilt = FinalLedgerStore(tmp_path).load_cleanup_continuation(record)
    assert target.target_ref not in rebuilt.pending_target_refs
    receipt = FinalLedgerStore(tmp_path).complete_cleanup_target(
        final_record_id=record.final_record_id,
        target_ref=target.target_ref,
        committed_at_unix_ms=99,
    )
    assert receipt.target == target


def test_unchanged_cleanup_observation_skips_projection_publication(tmp_path: Path) -> None:
    publications = []

    def observe(stage: str, _path: Path) -> None:
        if stage == "cleanup_continuation.before_replace":
            publications.append(stage)

    _allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    store = FinalLedgerStore(tmp_path, fault_injector=observe)
    store.commit_final_record(record, task_store=task_store)
    expected = store.load_cleanup_continuation(record)
    publications.clear()
    assert store.load_cleanup_continuation(record) == expected
    assert publications == []
    store.continuation_path(record.task_execution_id).write_text("{", encoding="utf-8")
    assert store.load_cleanup_continuation(record) == expected
    assert len(publications) == 1


def test_name_lease_cleanup_requires_allocator_release_path(tmp_path: Path) -> None:
    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    store = FinalLedgerStore(tmp_path)
    store.commit_final_record(record, task_store=task_store)
    name_target = next(
        target
        for target in record.pending_cleanup_targets
        if target.target_kind is CleanupTargetKind.NAME_LEASE
    )
    task_target = next(
        target
        for target in record.pending_cleanup_targets
        if target.target_kind is CleanupTargetKind.TASK_EXECUTION
    )
    with pytest.raises(FinalLedgerConflictError):
        store.complete_cleanup_target(
            final_record_id=record.final_record_id,
            target_ref=name_target.target_ref,
            committed_at_unix_ms=21,
        )
    with pytest.raises(FinalLedgerConflictError):
        store.complete_cleanup_target(
            final_record_id=record.final_record_id,
            target_ref=task_target.target_ref,
            committed_at_unix_ms=21,
        )
    with pytest.raises(NameLeaseReleaseBlockedError):
        allocator.release_name(
            namespace=AUTHORITY,
            lease_id=name_target.target_ref,
            reason=NameLeaseReleaseReason.FINAL_LEDGER_CLEANUP_COMPLETE,
            final_store=store,
            final_record_id=record.final_record_id,
        )
    _complete_non_name_targets(store, record)
    with pytest.raises(FinalLedgerConflictError):
        store.complete_main_name_lease(
            final_record_id=record.final_record_id,
            identity_allocator=allocator,
        )
    assert store.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    receipt = store.complete_main_name_lease(
        final_record_id=record.final_record_id,
        identity_allocator=allocator,
    )
    assert receipt.target == name_target


def test_final_commit_requires_canonical_task_and_main_snapshots(
    tmp_path: Path,
) -> None:
    with pytest.raises(TypeError):
        FinalLedgerStore(tmp_path).commit_final_record(_final_record())
    with pytest.raises(FinalLedgerConflictError):
        FinalLedgerStore(tmp_path).commit_final_record(
            _final_record(),
            task_store=TaskExecutionStore(tmp_path),
        )


def test_cross_instance_final_and_cleanup_writes_are_serialized(
    tmp_path: Path,
) -> None:
    _allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    alternate = record.model_copy(update={"goal_summary": "another immutable result"})
    barrier = Barrier(2)

    def commit(candidate: FinalLedgerRecord):
        barrier.wait()
        try:
            return FinalLedgerStore(tmp_path).commit_final_record(
                candidate,
                task_store=TaskExecutionStore(tmp_path),
            )
        except FinalLedgerConflictError as exc:
            return exc

    with ThreadPoolExecutor(max_workers=2) as executor:
        results = tuple(executor.map(commit, (record, alternate)))
    assert sum(isinstance(item, FinalLedgerRecord) for item in results) == 1
    assert sum(isinstance(item, FinalLedgerConflictError) for item in results) == 1

    committed = FinalLedgerStore(tmp_path).list_records()[0]
    target = next(
        target
        for target in committed.pending_cleanup_targets
        if target.target_kind is CleanupTargetKind.MAIN_AGENT
    )
    barrier = Barrier(2)

    def complete(target):
        barrier.wait()
        return FinalLedgerStore(tmp_path).complete_cleanup_target(
            final_record_id=committed.final_record_id,
            target_ref=target.target_ref,
            committed_at_unix_ms=21,
        )

    with ThreadPoolExecutor(max_workers=2) as executor:
        receipts = tuple(executor.map(complete, (target, target)))
    assert receipts[0] == receipts[1]


def test_sunday_cleanup_removes_only_final_records_before_current_week(
    tmp_path: Path,
) -> None:
    old_ms = int(datetime(2026, 8, 23, 12, tzinfo=timezone.utc).timestamp() * 1_000)
    current_ms = int(datetime(2026, 8, 25, 12, tzinfo=timezone.utc).timestamp() * 1_000)
    old_allocator, _old_reservation, task_store, old = _prepared_task(
        tmp_path,
        "task-old",
        english_name_key="orion",
        finalized_at_unix_ms=old_ms,
    )
    current_allocator, _current_reservation, _same_task_store, current = _prepared_task(
        tmp_path,
        "task-current",
        english_name_key="lyra",
        finalized_at_unix_ms=current_ms,
    )
    old_auxiliary = _seed_auxiliary_roots(tmp_path, old.task_execution_id)
    store = FinalLedgerStore(tmp_path)
    store.commit_final_record(old, task_store=task_store)
    store.commit_final_record(current, task_store=task_store)
    _complete_non_name_targets(store, old, committed_at_unix_ms=old_ms)
    assert store.continue_live_cleanup(
        final_record_id=old.final_record_id,
        task_store=task_store,
    )
    store.complete_main_name_lease(
        final_record_id=old.final_record_id,
        identity_allocator=old_allocator,
    )
    _complete_non_name_targets(store, current, committed_at_unix_ms=current_ms)
    assert store.continue_live_cleanup(
        final_record_id=current.final_record_id,
        task_store=task_store,
    )
    store.complete_main_name_lease(
        final_record_id=current.final_record_id,
        identity_allocator=current_allocator,
    )
    _ack_terminal_report(store, old)
    old_history = task_store.retained_history_data_root(old.task_execution_id)
    current_history = task_store.retained_history_data_root(
        current.task_execution_id
    )
    assert old_history.is_dir()
    assert current_history.is_dir()
    old_retained_auxiliary = tuple(
        old_history / source.relative_to(tmp_path)
        for root_kind, (source, _tombstone, _locks) in old_auxiliary.items()
        if root_kind != "v2_effect_queue"
    )
    assert all(path.exists() for path in old_retained_auxiliary)
    assert all(
        not source.exists()
        for source, _tombstone, _locks in old_auxiliary.values()
    )

    saturday = datetime(2026, 8, 29, 12, tzinfo=timezone.utc)
    assert (
        store.prune_previous_weeks(
            now_local=saturday,
            task_store=task_store,
        )
        == ()
    )
    sunday = datetime(2026, 8, 30, 12, tzinfo=timezone.utc)
    assert store.prune_previous_weeks(
        now_local=sunday,
        task_store=task_store,
    ) == ()
    after_boundary = datetime(2026, 8, 30, 12, 0, 0, 1000, tzinfo=timezone.utc)

    class MetadataProbe:
        data_root = task_store.data_root
        calls: list[str] = []

        def compact_retired_execution(self, candidate, *, retired_at_unix_ms):
            assert candidate == old
            assert retired_at_unix_ms == int(after_boundary.timestamp() * 1_000)
            self.calls.append("admission")

        def prune_retired_execution(self, execution_id):
            assert execution_id == old.task_execution_id
            self.calls.append("scheduler")

        def prune_retired_execution_high_water(self, candidate):
            assert candidate == old
            self.calls.append("lease")

    metadata = MetadataProbe()
    assert store.prune_previous_weeks(
        now_local=after_boundary,
        task_store=task_store,
        admission_controller=metadata,
        scheduler=metadata,
        lease_manager=metadata,
    ) == (old.final_record_id,)
    assert metadata.calls == ["admission", "scheduler", "lease"]
    assert store.load_record("task-old") is None
    assert store.load_record("task-current") == current
    assert not old_history.exists()
    assert all(not path.exists() for path in old_retained_auxiliary)
    assert all(
        not source.exists()
        for source, _tombstone, _locks in old_auxiliary.values()
    )
    assert current_history.is_dir()
    with pytest.raises(LedgerSealedError):
        task_store.commit(
            "task-old",
            (
                LedgerEvent.create(
                    event_id="retained-task-reuse",
                    event_type="test.fact",
                    payload={"forbidden": True},
                    task_execution_id="task-old",
                    occurred_at_unix_ms=old_ms + 10,
                ),
            ),
            expected_sequence=0,
            expected_generation=0,
            idempotency_key="retained-task-reuse",
            committed_at_unix_ms=old_ms + 10,
        )


def test_retained_history_open_rejects_manifest_that_disagrees_with_seal(
    tmp_path: Path,
) -> None:
    store, task_store, record = _retire_task_history(tmp_path)
    manifest_path = task_store.retained_history_manifest_path(
        record.task_execution_id
    )
    payload = json.loads(manifest_path.read_text(encoding="utf-8"))
    payload["task_generation"] += 1
    manifest_path.write_text(
        json.dumps(payload, sort_keys=True),
        encoding="utf-8",
    )

    with pytest.raises(LedgerCorruptionError, match="finalization seal"):
        task_store.open_retained_history_store(record)
    assert store.load_record(record.task_execution_id) == record
    assert task_store.retained_history_data_root(record.task_execution_id).is_dir()


def test_retention_rejects_redirected_history_before_withdrawing_final_record(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    old_ms = int(
        datetime(2026, 8, 23, 12, tzinfo=timezone.utc).timestamp() * 1_000
    )
    store, task_store, record = _retire_task_history(
        tmp_path,
        finalized_at_unix_ms=old_ms,
    )
    history = task_store.retained_history_data_root(record.task_execution_id)
    original_redirect_check = task_store._is_redirected_path

    def mark_history_redirected(path: Path) -> bool:
        return path == history or original_redirect_check(path)

    monkeypatch.setattr(task_store, "_is_redirected_path", mark_history_redirected)
    after_boundary = datetime(2026, 8, 30, 12, 0, 0, 1000, tzinfo=timezone.utc)
    with pytest.raises(LedgerCorruptionError, match="redirected"):
        store.prune_previous_weeks(
            now_local=after_boundary,
            task_store=task_store,
        )
    assert store.load_record(record.task_execution_id) == record
    assert history.is_dir()


def test_retention_waits_for_an_active_retained_history_reader(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    old_ms = int(
        datetime(2026, 8, 23, 12, tzinfo=timezone.utc).timestamp() * 1_000
    )
    store, task_store, record = _retire_task_history(
        tmp_path,
        finalized_at_unix_ms=old_ms,
    )
    retained = task_store.open_retained_history_store(record)
    assert retained is not None
    gate = PhaseGate("retained-history-reader")
    gate.install_contender_context_observer(
        monkeypatch,
        store._startup_gate,
        "runtime_fence",
    )

    def hold_reader() -> None:
        with retained.read_scope(record.task_execution_id):
            gate.enter()
            gate.wait_for_release(timeout=5)

    after_boundary = datetime(2026, 8, 30, 12, 0, 0, 1000, tzinfo=timezone.utc)
    with ThreadPoolExecutor(max_workers=2) as executor:
        reader = executor.submit(hold_reader)
        gate.wait_until_entered(timeout=5)
        cleanup = executor.submit(
            gate.run_worker,
            "contender",
            store.prune_previous_weeks,
            now_local=after_boundary,
            task_store=task_store,
        )
        gate.assert_contender_waiting(cleanup, timeout=5)
        gate.release()
        gate.join(reader, timeout=5)
        assert gate.join(cleanup, timeout=5) == (record.final_record_id,)

    assert store.load_record(record.task_execution_id) is None
    assert not task_store.retained_history_data_root(
        record.task_execution_id
    ).exists()


def test_sunday_cleanup_never_deletes_live_task_or_its_final_record(
    tmp_path: Path,
) -> None:
    old_ms = int(datetime(2026, 8, 23, 12, tzinfo=timezone.utc).timestamp() * 1_000)
    _allocator, _reservation, task_store, old = _prepared_task(
        tmp_path,
        "task-old",
        finalized_at_unix_ms=old_ms,
    )
    final_store = FinalLedgerStore(tmp_path)
    final_store.commit_final_record(old, task_store=task_store)
    sunday = datetime(2026, 8, 30, 12, tzinfo=timezone.utc)
    assert (
        final_store.prune_previous_weeks(
            now_local=sunday,
            task_store=task_store,
        )
        == ()
    )
    assert task_store.has_live_task("task-old")
    assert final_store.load_record("task-old") == old


def test_sunday_cleanup_keeps_pending_post_final_continuation(
    tmp_path: Path,
) -> None:
    old_ms = int(datetime(2026, 8, 23, 12, tzinfo=timezone.utc).timestamp() * 1_000)
    _allocator, _reservation, task_store, record = _prepared_task(
        tmp_path,
        "task-pending",
        finalized_at_unix_ms=old_ms,
    )
    auxiliary_items = _seed_auxiliary_roots(tmp_path, record.task_execution_id)
    store = FinalLedgerStore(tmp_path)
    store.commit_final_record(record, task_store=task_store)

    sunday = datetime(2026, 8, 30, 12, tzinfo=timezone.utc)
    assert (
        store.prune_previous_weeks(
            now_local=sunday,
            task_store=task_store,
        )
        == ()
    )
    assert store.load_record(record.task_execution_id) == record
    assert all(source.exists() for source, _tombstone, _locks in auxiliary_items.values())
    assert store.load_auxiliary_cleanup(final_record_id=record.final_record_id) == (
        None,
        (),
    )


def test_cleanup_tombstone_is_visible_and_idempotently_finished(
    tmp_path: Path,
) -> None:
    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    final_store = FinalLedgerStore(tmp_path)
    final_store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(final_store, record)
    final_store._continue_auxiliary_cleanup_locked(record)

    task_store.task_path(record.task_execution_id).replace(
        task_store._deleting_path(record.task_execution_id)
    )
    assert task_store.has_live_task(record.task_execution_id)
    recovered = final_store.recover_finalizations(task_store=task_store)
    assert recovered[0].live_state_present is False
    assert not task_store.has_live_task(record.task_execution_id)
    assert final_store.load_cleanup_continuation(record).pending_target_refs == (
        record.main_agent.name_lease_id,
    )
    assert (
        allocator.load_projection(AUTHORITY)
        .lease_by_id(record.main_agent.name_lease_id)
        .state
        is NameLeaseState.RESERVED
    )


def test_single_execution_cleanup_does_not_admit_unrelated_final_records(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    final_store = FinalLedgerStore(tmp_path)
    final_store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(final_store, record)

    def reject_global_inventory():
        pytest.fail("targeted cleanup must not scan every final record")

    monkeypatch.setattr(final_store, "list_records", reject_global_inventory)
    result = final_store.recover_execution(
        record.task_execution_id, task_store=task_store, identity_allocator=allocator,
    )
    assert result is not None
    assert result.cleanup_continuation.state is CleanupContinuationState.COMPLETED
    assert allocator.load_projection(AUTHORITY).lease_by_id(
        record.main_agent.name_lease_id,
    ).state is NameLeaseState.RELEASED


def test_auxiliary_publication_reads_each_retained_transaction_once(tmp_path, monkeypatch):
    _allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    _seed_auxiliary_roots(tmp_path, record.task_execution_id)
    final_store = FinalLedgerStore(tmp_path)
    final_store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(final_store, record)
    observed = []
    read = store_module.ImmutableJsonLedger.read_transactions

    def read_transactions(ledger, *args, **kwargs):
        transactions = read(ledger, *args, **kwargs)
        if ("retained_task_history_v2" in ledger.root.parts
                and ledger.ledger_kind in {
                    "provider_attempt", "b08_child_runtime", "b08_completion_delivery",
                    "b08_child_consume_authorization",
                }):
            observed.extend((str(ledger.root), item.sequence) for item in transactions)
        return transactions

    monkeypatch.setattr(store_module.ImmutableJsonLedger, "read_transactions", read_transactions)
    assert final_store.continue_live_cleanup(final_record_id=record.final_record_id,
                                            task_store=task_store)
    assert len(observed) == len(set(observed)) == 4
    assert task_store.retained_history_manifest_path(record.task_execution_id).is_file()


def test_auxiliary_delete_disposition_rejects_preexisting_retained_copy(tmp_path):
    from core.yichen_llm_workbench.v2.store.auxiliary_cleanup import AuxiliaryCleanupConflictError
    execution_id = "task-disposition"
    _seed_auxiliary_roots(tmp_path, execution_id)
    cleanup = _AuxiliaryStoreCleanup(tmp_path)
    target = next(item for item in cleanup.inventory(execution_id)
                  if item.root_kind.value == "v2_provider_attempts")
    cleanup.cleanup_target(execution_id=execution_id, target=target, retain_history=True)
    with pytest.raises(AuxiliaryCleanupConflictError, match="unexpectedly retained"):
        cleanup.cleanup_target(execution_id=execution_id, target=target, retain_history=False)


def test_auxiliary_disposition_detects_source_reappearing_after_item_cleanup(tmp_path, monkeypatch):
    from core.yichen_llm_workbench.v2.store.auxiliary_cleanup import AuxiliaryCleanupConflictError
    execution_id = "task-reappearance"
    items = _seed_auxiliary_roots(tmp_path, execution_id)
    cleanup = _AuxiliaryStoreCleanup(tmp_path)
    target = next(item for item in cleanup.inventory(execution_id)
                  if item.root_kind.value == "v2_provider_attempts")
    source = items["v2_provider_attempts"][0]
    dispose = cleanup._cleanup_item

    def dispose_then_reappear(*args, **kwargs):
        dispose(*args, **kwargs)
        source.mkdir()

    monkeypatch.setattr(cleanup, "_cleanup_item", dispose_then_reappear)
    with pytest.raises(AuxiliaryCleanupConflictError, match="absence"):
        cleanup.cleanup_target(execution_id=execution_id, target=target, retain_history=True)


def test_auxiliary_corruption_before_publication_blocks_completion_and_name_release(tmp_path, monkeypatch):
    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    items = _seed_auxiliary_roots(tmp_path, record.task_execution_id)
    final_store = FinalLedgerStore(tmp_path)
    final_store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(final_store, record)
    continue_cleanup = final_store._continue_auxiliary_cleanup_locked

    def corrupt_after_disposition(*args, **kwargs):
        receipts = continue_cleanup(*args, **kwargs)
        source = items["v2_provider_attempts"][0]
        retained = task_store.retained_history_data_root(record.task_execution_id) / source.relative_to(tmp_path)
        transaction = next((retained / "ledger").glob("*.json"))
        transaction.write_text("{}", encoding="utf-8")
        return receipts

    monkeypatch.setattr(final_store, "_continue_auxiliary_cleanup_locked", corrupt_after_disposition)
    with pytest.raises(FinalLedgerCorruptionError):
        final_store.continue_live_cleanup(final_record_id=record.final_record_id,
                                         task_store=task_store)
    assert not task_store.retained_history_manifest_path(record.task_execution_id).exists()
    assert record.task_execution_id in final_store.load_cleanup_continuation(record).pending_target_refs
    with pytest.raises(FinalLedgerConflictError,
                       match="MainAgent name remains reserved until all other live cleanup closes"):
        final_store.complete_main_name_lease(final_record_id=record.final_record_id,
                                            identity_allocator=allocator)
    assert allocator.load_projection(AUTHORITY).lease_by_id(
        record.main_agent.name_lease_id).state is NameLeaseState.RESERVED


def test_unknown_retained_move_reenters_cold_admission_before_name_release(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    final_store = FinalLedgerStore(tmp_path)
    final_store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(final_store, record)
    retained_task = (
        task_store.retained_history_data_root(record.task_execution_id)
        / "task_state_v2" / task_store.execution_hash(record.task_execution_id)
    )
    replace = store_module.os.replace

    def replace_then_fail(source, destination):
        replace(source, destination)
        if Path(destination) == retained_task:
            raise OSError("move completed but acknowledgement is unknown")

    with monkeypatch.context() as interrupted:
        interrupted.setattr(store_module.os, "replace", replace_then_fail)
        with pytest.raises(StoreUnavailableError):
            with final_store._startup_gate.runtime_fence(), final_store._storage_authority():
                final_store._continue_live_cleanup_startup_gate_held(
                    final_record_id=record.final_record_id,
                    task_store=task_store,
                    record=record,
                    admit_live_handoff=True,
                )
    assert retained_task.is_dir()
    assert not task_store.retained_history_manifest_path(record.task_execution_id).exists()
    assert final_store.load_cleanup_continuation(record).pending_target_refs == (
        record.task_execution_id, record.main_agent.name_lease_id,
    )
    cold_inputs = []
    open_retained = task_store._open_retained_history_readonly_store

    def admit_retained(manifest):
        cold_inputs.append(manifest.task_execution_id)
        return open_retained(manifest)

    monkeypatch.setattr(task_store, "_open_retained_history_readonly_store", admit_retained)
    final_store.recover_execution(record.task_execution_id, task_store=task_store)
    assert cold_inputs == [record.task_execution_id]
    assert allocator.load_projection(AUTHORITY).lease_by_id(
        record.main_agent.name_lease_id,
    ).state is NameLeaseState.RESERVED


def test_existing_retained_history_rejects_corruption_on_targeted_recovery(
    tmp_path: Path,
) -> None:
    final_store, task_store, record = _retire_task_history(tmp_path)
    history_root = task_store.retained_history_data_root(record.task_execution_id)
    retained = task_store.open_retained_history_store(record)
    assert retained is not None
    transaction = retained.read_transactions(record.task_execution_id)[0]
    ledger = retained._ledger_for(record.task_execution_id)
    transaction_path = next(
        path for path in ledger.ledger_root.glob("*.json")
        if path.name.startswith(f"{transaction.sequence:020d}-")
    )
    transaction_path.write_text("{}", encoding="utf-8")
    with pytest.raises(LedgerCorruptionError):
        final_store.recover_execution(record.task_execution_id, task_store=task_store)
    assert final_store.load_record(record.task_execution_id) == record
    assert history_root.is_dir()


def test_auxiliary_cleanup_live_delete_crash_recovers_from_tombstone(
    tmp_path: Path,
) -> None:
    class Fault:
        triggered = False

        def __call__(self, stage: str, _path: Path) -> None:
            if stage == "live_cleanup.after_tombstone_move" and not self.triggered:
                self.triggered = True
                raise OSError("injected live deletion crash")

    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    final_store = FinalLedgerStore(tmp_path)
    final_store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(final_store, record)
    crashing_task_store = TaskExecutionStore(tmp_path, fault_injector=Fault())
    assert not hasattr(crashing_task_store, "delete_live_task")
    with pytest.raises(StoreUnavailableError):
        final_store.continue_live_cleanup(
            final_record_id=record.final_record_id,
            task_store=crashing_task_store,
        )
    assert crashing_task_store.has_live_task(record.task_execution_id)
    manifest, auxiliary_receipts = final_store.load_auxiliary_cleanup(
        final_record_id=record.final_record_id
    )
    assert manifest is not None
    assert len(auxiliary_receipts) == 5
    assert final_store.load_cleanup_continuation(record).pending_target_refs == (
        record.task_execution_id,
        record.main_agent.name_lease_id,
    )

    recovered_task_store = TaskExecutionStore(tmp_path)
    recovered = FinalLedgerStore(tmp_path).recover_finalizations(
        task_store=recovered_task_store
    )
    assert recovered[0].live_state_present is False
    assert not recovered_task_store.has_live_task(record.task_execution_id)
    assert FinalLedgerStore(tmp_path).load_cleanup_continuation(
        record
    ).pending_target_refs == (record.main_agent.name_lease_id,)
    assert (
        allocator.load_projection(AUTHORITY)
        .lease_by_id(record.main_agent.name_lease_id)
        .state
        is NameLeaseState.RESERVED
    )


def test_cleanup_and_retention_never_allow_task_auxiliary_writes_to_resurrect_live(
    tmp_path: Path,
) -> None:
    allocator, _reservation, task_store, record = _prepared_task(tmp_path)
    final_store = FinalLedgerStore(tmp_path)
    final_store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(final_store, record)

    start = Barrier(3)

    def projection_during_cleanup():
        start.wait(timeout=5)
        try:
            return task_store.rebuild_projections(record.task_execution_id)
        except (LedgerConflictError, LedgerSealedError) as exc:
            return exc

    def checkpoint_during_cleanup():
        start.wait(timeout=5)
        try:
            return task_store.save_checkpoint(
                record.task_execution_id,
                expected_sequence=record.last_ledger_sequence,
                expected_generation=1,
                expected_checkpoint_payload_sha256=None,
                checkpoint_kind="cleanup_race",
                payload={"forbidden": True},
                created_at_unix_ms=25,
            )
        except (LedgerConflictError, LedgerSealedError) as exc:
            return exc

    def cleanup():
        start.wait(timeout=5)
        return final_store.continue_live_cleanup(
            final_record_id=record.final_record_id,
            task_store=task_store,
        )

    with ThreadPoolExecutor(max_workers=3) as executor:
        projection_future = executor.submit(projection_during_cleanup)
        checkpoint_future = executor.submit(checkpoint_during_cleanup)
        cleanup_future = executor.submit(cleanup)
        assert cleanup_future.result(timeout=5) is True
        assert isinstance(
            projection_future.result(timeout=5),
            (LedgerConflictError, LedgerSealedError),
        )
        assert isinstance(
            checkpoint_future.result(timeout=5),
            (LedgerConflictError, LedgerSealedError),
        )
    assert not task_store.has_live_task(record.task_execution_id)
    final_store.complete_main_name_lease(
        final_record_id=record.final_record_id,
        identity_allocator=allocator,
    )
    _ack_terminal_report(final_store, record)

    def rejected_operations() -> tuple[object, ...]:
        operations = (
            lambda: task_store.put_artifact(
                record.task_execution_id,
                b"must-not-resurrect",
                media_type="text/plain",
            ),
            lambda: task_store.save_checkpoint(
                record.task_execution_id,
                expected_sequence=record.last_ledger_sequence,
                expected_generation=1,
                expected_checkpoint_payload_sha256=None,
                checkpoint_kind="post_cleanup",
                payload={"forbidden": True},
                created_at_unix_ms=26,
            ),
            lambda: task_store.rebuild_projections(record.task_execution_id),
            lambda: task_store.load_projections(record.task_execution_id),
            lambda: task_store.recover_task(record.task_execution_id),
        )
        failures: list[object] = []
        for operation in operations:
            try:
                operation()
            except (LedgerConflictError, LedgerSealedError) as exc:
                failures.append(exc)
            assert not task_store.has_live_task(record.task_execution_id)
        return tuple(failures)

    assert len(rejected_operations()) == 5
    sunday = datetime(2026, 8, 30, 12, tzinfo=timezone.utc)
    assert final_store.prune_previous_weeks(
        now_local=sunday,
        task_store=task_store,
    ) == (record.final_record_id,)
    assert len(rejected_operations()) == 5


def test_allocator_release_then_receipt_crash_is_retryable(tmp_path: Path) -> None:
    class Fault:
        triggered = False

        def __call__(self, stage: str, _path: Path) -> None:
            if (
                stage == "main_name_release.after_allocator_commit"
                and not self.triggered
            ):
                self.triggered = True
                raise OSError("injected receipt crash")

    allocator, reservation, task_store, record = _prepared_task(tmp_path)
    crashing = FinalLedgerStore(tmp_path, fault_injector=Fault())
    crashing.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(
        crashing, record, committed_at_unix_ms=record.finalized_at_unix_ms
    )
    assert crashing.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    with pytest.raises(StoreUnavailableError):
        crashing.complete_main_name_lease(
            final_record_id=record.final_record_id,
            identity_allocator=allocator,
        )
    assert (
        allocator.load_projection(AUTHORITY)
        .lease_by_id(reservation.name_lease.lease_id)
        .state
        is NameLeaseState.RELEASED
    )
    recovered = FinalLedgerStore(tmp_path)
    receipt = recovered.complete_main_name_lease(
        final_record_id=record.final_record_id,
        identity_allocator=allocator,
    )
    assert receipt.target.target_ref == reservation.name_lease.lease_id
    assert (
        recovered.load_cleanup_continuation(record).state
        is CleanupContinuationState.COMPLETED
    )


def test_final_artifact_descriptor_is_an_immutable_full_binding(tmp_path: Path) -> None:
    _allocator, _reservation, task_store, record = _prepared_task(
        tmp_path,
        with_artifact=True,
    )
    store = FinalLedgerStore(tmp_path)
    store.commit_final_record(record, task_store=task_store)
    artifact = record.artifacts[0]
    descriptor_path = (
        store._artifact_dir(record.task_execution_id) / f"{artifact.sha256}.json"
    )
    descriptor = json.loads(descriptor_path.read_text(encoding="utf-8"))
    descriptor["media_type"] = "application/json"
    descriptor_path.write_text(json.dumps(descriptor), encoding="utf-8")
    with pytest.raises(FinalLedgerCorruptionError):
        store.read_final_artifact(record.task_execution_id, artifact)


def test_weekly_cleanup_retries_after_auxiliary_delete_failure(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    finalized_at = int(
        datetime(2026, 8, 23, 12, tzinfo=timezone.utc).timestamp() * 1_000
    )
    allocator, _reservation, task_store, record = _prepared_task(
        tmp_path,
        finalized_at_unix_ms=finalized_at,
    )
    store = FinalLedgerStore(tmp_path)
    store.commit_final_record(record, task_store=task_store)
    _complete_non_name_targets(store, record, committed_at_unix_ms=finalized_at)
    assert store.continue_live_cleanup(
        final_record_id=record.final_record_id,
        task_store=task_store,
    )
    store.complete_main_name_lease(
        final_record_id=record.final_record_id,
        identity_allocator=allocator,
    )
    _ack_terminal_report(store, record)
    original_rmtree = shutil.rmtree
    failed = False

    def fail_once(path: Path) -> None:
        nonlocal failed
        if not failed:
            failed = True
            raise OSError("injected auxiliary delete failure")
        original_rmtree(path)

    monkeypatch.setattr(shutil, "rmtree", fail_once)
    sunday = datetime(2026, 8, 30, 12, 0, 0, 1000, tzinfo=timezone.utc)
    with pytest.raises(StoreUnavailableError):
        store.prune_previous_weeks(now_local=sunday, task_store=task_store)
    assert store.load_record(record.task_execution_id) is None
    restarted = FinalLedgerStore(tmp_path)
    assert restarted.recover_finalizations(task_store=task_store) == ()
    assert restarted.prune_previous_weeks(
        now_local=sunday,
        task_store=task_store,
    ) == ()
    assert not restarted._artifact_dir(record.task_execution_id).exists()
    assert not restarted._auxiliary_cleanup_dir(record.task_execution_id).exists()
    assert not restarted._receipt_dir(record.task_execution_id).exists()


def test_startup_finalization_source_head_covers_durable_candidate(
    tmp_path: Path,
) -> None:
    from tests.yichen_llm_workbench.v2.test_finalization import (
        _candidate,
        _finalizing_stack,
    )

    (
        _execution_id,
        task_store,
        _allocator,
        lifecycle,
        final_store,
        view,
    ) = _finalizing_stack(tmp_path)
    before = final_store._startup_finalization_source_head_sha256(
        task_store=task_store
    )
    candidate = _candidate(final_store, view)
    final_store.prepare_final_candidate(
        candidate,
        task_store=task_store,
        lifecycle_controller=lifecycle,
    )
    after = final_store._startup_finalization_source_head_sha256(
        task_store=task_store
    )

    assert after != before
    assert final_store.list_final_candidates() == (candidate,)
