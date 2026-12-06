from __future__ import annotations

import json
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

from core.yichen_llm_workbench.v2 import (
    AgentLogicalState,
    AgentNameCategory,
    AgentNameSnapshot,
    AcceptanceContract,
    BudgetVector,
    ChildResourceState,
    ChildResultRecord,
    ChildWorkDisposition,
    MainAgent,
    NameLeaseReleaseReason,
    NameLeaseState,
    OwnerRef,
    TaskExecution,
    TaskLifecycleState,
    TaskOriginEnvelope,
    TaskOriginKind,
    TaskPhase,
    TitleSourcePolicySnapshot,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.store import (
    CHILD_RESULT_SNAPSHOT_EVENT,
    IDENTITY_PUBLISHED_EVENT,
    HlcStateCorruptError,
    FinalLedgerStore,
    IdentityAllocator,
    IdentityReservation,
    LedgerEvent,
    LedgerCorruptionError,
    NameLeaseConflictError,
    NameLeaseReleaseBlockedError,
    NamePoolExhaustedError,
    ProjectionError,
    StoreUnavailableError,
    TaskExecutionStore,
    MAIN_AGENT_SNAPSHOT_EVENT,
    TASK_SNAPSHOT_EVENT,
    next_hlc,
)


FIXTURE_ROOT = (
    Path(__file__).parents[3]
    / "artifacts"
    / "reports"
    / "fixtures"
    / "llm_workbench_redesign_b00"
)


def _name(
    key: str,
    *,
    category: AgentNameCategory = AgentNameCategory.CONSTELLATION,
) -> AgentNameSnapshot:
    return AgentNameSnapshot(
        name_ref=f"{category.value}:{key}",
        english_name_key=key,
        zh_cn=f"{key} CN",
        en=key.title(),
        category=category,
        source_authority="test-authority",
        source_version="1",
        catalog_revision="catalog-1",
    )


def _scope(label: str) -> str:
    return canonical_sha256({"authenticated_admission_scope": label})


def _publish_main_aggregate(
    task_store: TaskExecutionStore,
    reservation: IdentityReservation,
) -> None:
    owner = OwnerRef(owner_namespace="person/workbench", owner_id="owner-1")
    task = TaskExecution(
        schema_version="2.0",
        execution_id=reservation.task_execution_id,
        caller_idempotency_key="caller-1",
        task_port_ref="port:direct-user",
        owner=owner,
        origin=TaskOriginEnvelope(
            envelope_kind="trusted_task_origin",
            origin_kind=TaskOriginKind.WORKBENCH_USER,
            owner=owner,
            caller_ref="caller-1",
            authenticated=True,
            authentication_context_ref="auth-1",
            beichen_consultation_allowed=False,
        ),
        agent_authority_namespace="person/workbench",
        main_agent_identity=reservation.identity,
        admission_task_settings_sha256=canonical_sha256({"settings": "test"}),
        goal="Exercise durable allocator evidence.",
        acceptance_contract=AcceptanceContract(
            summary="Preserve durable evidence.",
            criteria=("Commit the identity aggregate.",),
        ),
        lifecycle_state=TaskLifecycleState.ACTIVE,
        phase=TaskPhase.INITIALIZING,
        generation=1,
        ledger_sequence=1,
        created_at_unix_ms=1,
        updated_at_unix_ms=2,
    )
    title = TitleSourcePolicySnapshot(
        task_port_ref="port:direct-user",
        title_source_policy_ref="title-policy:direct-user",
        title_policy_version="1",
        canonicalizer_version="1",
        title_source_sha256=canonical_sha256({"goal": task.goal}),
        title_excerpt="Exercise durable allocator evidence.",
        placeholder_used=False,
    )
    main = MainAgent(
        schema_version="2.0",
        task_execution_id=reservation.task_execution_id,
        task_port_ref=task.task_port_ref,
        identity=reservation.identity,
        name_lease=reservation.name_lease,
        title_snapshot=title,
        state=AgentLogicalState.READY,
        current_generation=1,
        created_at_unix_ms=1,
        updated_at_unix_ms=2,
    )
    task_store.commit(
        reservation.task_execution_id,
        (
            LedgerEvent.create(
                event_id=f"task-{reservation.task_execution_id}",
                event_type=TASK_SNAPSHOT_EVENT,
                payload=task.model_dump(mode="json"),
                task_execution_id=reservation.task_execution_id,
                agent_owner=reservation.identity.as_ref(),
                occurred_at_unix_ms=2,
            ),
            LedgerEvent.create(
                event_id=f"main-{reservation.task_execution_id}",
                event_type=MAIN_AGENT_SNAPSHOT_EVENT,
                payload=main.model_dump(mode="json"),
                task_execution_id=reservation.task_execution_id,
                agent_owner=reservation.identity.as_ref(),
                occurred_at_unix_ms=2,
            ),
        ),
        expected_sequence=0,
        expected_generation=0,
        new_generation=1,
        idempotency_key=f"admit-{reservation.task_execution_id}",
        committed_at_unix_ms=2,
    )


def _commit_released_child_result(
    task_store: TaskExecutionStore,
    main: IdentityReservation,
    child: IdentityReservation,
) -> ChildResultRecord:
    _publish_main_aggregate(task_store, main)
    result = ChildResultRecord(
        schema_version="2.0",
        child_result_record_id="child-result-1",
        assignment_id=child.assignment_id,
        task_execution_id=child.task_execution_id,
        parent_main_agent=main.identity.as_ref(),
        child_identity=child.identity,
        child_name_snapshot=child.name_lease.name_snapshot,
        terminal_disposition=ChildWorkDisposition.COMPLETED,
        report_missing=False,
        conclusion_summary="The delegated work completed.",
        budget_consumed=BudgetVector(),
        budget_refunded=BudgetVector(),
        resource_state=ChildResourceState.RELEASED,
        committed_sequence=2,
        committed_at_unix_ms=3,
        committed_by_controller=True,
    )
    task_store.commit(
        child.task_execution_id,
        (
            LedgerEvent.create(
                event_id="child-result-1",
                event_type=CHILD_RESULT_SNAPSHOT_EVENT,
                payload=result.model_dump(mode="json"),
                task_execution_id=child.task_execution_id,
                agent_owner=main.identity.as_ref(),
                occurred_at_unix_ms=3,
            ),
        ),
        expected_sequence=1,
        expected_generation=1,
        idempotency_key="child-result-1",
        committed_at_unix_ms=3,
    )
    return result


def test_b00_hlc_rollback_restart_rollover_and_corruption_cases() -> None:
    fixture = json.loads(
        (FIXTURE_ROOT / "v2_identity_and_name_cases.json").read_text(encoding="utf-8")
    )
    cases = {item["case_id"]: item for item in fixture["cases"]}
    for case_id in (
        "wall_clock_rollback",
        "restart_same_tick",
        "logical_counter_rollover",
    ):
        case = cases[case_id]
        assert (
            next_hlc(
                case["input"]["durable_high_water"],
                case["input"]["wall_clock"],
            )
            == case["expected"]["next_hlc"]
        )
    with pytest.raises(HlcStateCorruptError):
        next_hlc(
            cases["corrupt_high_water"]["input"]["durable_high_water"],
            "20260824T071530123456Z",
        )


def test_hlc_persists_before_publish_and_survives_restart(tmp_path: Path) -> None:
    allocator = IdentityAllocator(tmp_path)
    first = allocator.allocate_hlc(
        "person/workbench",
        wall_clock="20260824T071530123456Z",
        idempotency_key="hlc-operation-1",
        committed_at_unix_ms=1,
    )
    assert first == "20260824T071530123456Z-000000"
    assert (
        allocator.allocate_hlc(
            "person/workbench",
            wall_clock="20260824T071530123456Z",
            idempotency_key="hlc-operation-1",
            committed_at_unix_ms=99,
        )
        == first
    )

    restarted = IdentityAllocator(tmp_path)
    second = restarted.allocate_hlc(
        "person/workbench",
        wall_clock="20260824T071530123456Z",
        idempotency_key="hlc-operation-2",
        committed_at_unix_ms=2,
    )
    assert second == "20260824T071530123456Z-000001"
    assert (
        restarted.load_projection("person/workbench").durable_hlc_high_water == second
    )


def test_numbered_main_reservation_survives_reopen_without_rewriting_ids(
    tmp_path: Path,
) -> None:
    allocator = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    catalog = (_name("orion"),)
    first = allocator.reserve_main(
        namespace="person/workbench",
        task_execution_id="task-1",
        scoped_external_idempotency_key=_scope("caller-1"),
        catalog=catalog,
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=1,
    )
    replay = allocator.reserve_main(
        namespace="person/workbench",
        task_execution_id="task-1",
        scoped_external_idempotency_key=_scope("caller-1"),
        catalog=catalog,
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=2,
    )
    assert replay == first

    before_empty_catalog = allocator.load_projection("person/workbench")
    with pytest.raises(NamePoolExhaustedError):
        allocator.reserve_main(
            namespace="person/workbench",
            task_execution_id="task-2",
            scoped_external_idempotency_key=_scope("caller-2"),
            catalog=(),
            wall_clock="20260824T071530123456Z",
            reserved_at_unix_ms=2,
        )
    assert allocator.load_projection("person/workbench") == before_empty_catalog
    second = allocator.reserve_main(
        namespace="person/workbench", task_execution_id="task-2",
        scoped_external_idempotency_key=_scope("caller-2"), catalog=catalog,
        wall_clock="20260824T071530123456Z", reserved_at_unix_ms=2,
    )
    assert second.name_lease.name_snapshot.en == first.name_lease.name_snapshot.en + " (1)"
    reopened = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    projection = reopened.load_projection("person/workbench")
    assert projection.reservation_by_id(first.reservation_id) == first
    assert projection.reservation_by_id(second.reservation_id) == second
    assert reopened.reserve_main(
        namespace="person/workbench", task_execution_id="task-2",
        scoped_external_idempotency_key=_scope("caller-2"), catalog=catalog,
        wall_clock="20260824T071530123455Z", reserved_at_unix_ms=3,
    ) == second
    third = reopened.reserve_main(
        namespace="person/workbench", task_execution_id="task-3",
        scoped_external_idempotency_key=_scope("caller-3"), catalog=catalog,
        wall_clock="20260824T071530123455Z", reserved_at_unix_ms=3,
    )
    assert third.name_lease.name_snapshot.en == first.name_lease.name_snapshot.en + " (2)"
    assert third.identity.durable_hlc_time > second.identity.durable_hlc_time > first.identity.durable_hlc_time


def test_child_reservation_key_is_atomic_and_idempotent(tmp_path: Path) -> None:
    allocator = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    main = allocator.reserve_main(
        namespace="person/workbench",
        task_execution_id="task-1",
        scoped_external_idempotency_key=_scope("caller-1"),
        catalog=(_name("orion"),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=1,
    )
    child_catalog = (_name("sirius", category=AgentNameCategory.STAR),)
    child = allocator.reserve_child(
        namespace="person/workbench",
        task_execution_id="task-1",
        parent_main_agent=main.identity.as_ref(),
        assignment_id="assignment-1",
        slot_index=0,
        catalog=child_catalog,
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=2,
    )
    replay = allocator.reserve_child(
        namespace="person/workbench",
        task_execution_id="task-1",
        parent_main_agent=main.identity.as_ref(),
        assignment_id="assignment-1",
        slot_index=0,
        catalog=child_catalog,
        wall_clock="20260824T000000000000Z",
        reserved_at_unix_ms=99,
    )
    assert replay == child
    assert allocator.child_reservation_for_assignment(
        namespace="person/workbench",
        task_execution_id="task-1",
        parent_main_agent=main.identity.as_ref(),
        assignment_id="assignment-1",
        slot_index=0,
    ) == child
    assert (
        allocator.child_reservation_for_assignment(
            namespace="person/workbench",
            task_execution_id="task-1",
            parent_main_agent=main.identity.as_ref(),
            assignment_id="assignment-1",
            slot_index=1,
        )
        is None
    )
    with pytest.raises(NameLeaseConflictError):
        allocator.reserve_child(
            namespace="person/workbench",
            task_execution_id="task-1",
            parent_main_agent=main.identity.as_ref(),
            assignment_id="assignment-1",
            slot_index=1,
            catalog=child_catalog,
            wall_clock="20260824T071530123456Z",
            reserved_at_unix_ms=2,
        )
    second = allocator.reserve_child(
        namespace="person/workbench",
        task_execution_id="task-1",
        parent_main_agent=main.identity.as_ref(),
        assignment_id="assignment-2",
        slot_index=1,
        catalog=child_catalog,
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=3,
    )
    assert second.name_lease.name_snapshot.category == child.name_lease.name_snapshot.category
    assert second.name_lease.name_snapshot.en == child.name_lease.name_snapshot.en + " (1)"

    assert child.name_lease.state is NameLeaseState.RESERVED


def test_child_release_is_derived_from_exact_durable_result(tmp_path: Path) -> None:
    allocator = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    main = allocator.reserve_main(
        namespace="person/workbench",
        task_execution_id="task-1",
        scoped_external_idempotency_key=_scope("caller-1"),
        catalog=(_name("orion"),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=1,
    )
    child = allocator.reserve_child(
        namespace="person/workbench",
        task_execution_id="task-1",
        parent_main_agent=main.identity.as_ref(),
        assignment_id="assignment-1",
        slot_index=0,
        catalog=(_name("sirius", category=AgentNameCategory.STAR),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=2,
    )
    task_store = TaskExecutionStore(tmp_path)
    result = _commit_released_child_result(task_store, main, child)

    released = allocator.release_name(
        namespace="person/workbench",
        lease_id=child.name_lease.lease_id,
        reason=NameLeaseReleaseReason.CHILD_RESULT_RESOURCE_RELEASED,
        task_store=task_store,
        child_result_ref=result.child_result_record_id,
        released_at_unix_ms=4,
    )
    assert released.state is NameLeaseState.RELEASED
    fact = allocator._release_fact_for("person/workbench", released.lease_id)
    evidence = task_store.child_result_evidence(
        "task-1",
        child_result_record_id=result.child_result_record_id,
    )
    assert fact.child_result_payload_sha256 == evidence.event_payload_sha256
    assert fact.child_result_transaction_sha256 == evidence.transaction_sha256


def test_provisional_fold_rejects_conflicting_child_parent_and_main_session(
    tmp_path: Path,
) -> None:
    allocator = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    main = allocator.reserve_main(
        namespace="person/workbench",
        task_execution_id="task-1",
        scoped_external_idempotency_key=_scope("caller-1"),
        catalog=(_name("orion"),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=1,
    )
    child = allocator.reserve_child(
        namespace="person/workbench",
        task_execution_id="task-1",
        parent_main_agent=main.identity.as_ref(),
        assignment_id="assignment-1",
        slot_index=0,
        catalog=(_name("sirius", category=AgentNameCategory.STAR),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=2,
    )
    task_store = TaskExecutionStore(tmp_path)
    _publish_main_aggregate(task_store, main)
    foreign_parent = main.identity.as_ref().model_copy(
        update={"agent_id": "foreign@20260824T071530123456Z-000999"}
    )
    conflicting = ChildResultRecord(
        schema_version="2.0",
        child_result_record_id="child-result-conflict",
        assignment_id="assignment-1",
        task_execution_id="task-1",
        parent_main_agent=foreign_parent,
        child_identity=child.identity,
        child_name_snapshot=child.name_lease.name_snapshot,
        terminal_disposition=ChildWorkDisposition.COMPLETED,
        report_missing=False,
        conclusion_summary="This separately valid snapshot names another parent.",
        budget_consumed=BudgetVector(),
        budget_refunded=BudgetVector(),
        resource_state=ChildResourceState.RELEASED,
        committed_sequence=2,
        committed_at_unix_ms=3,
        committed_by_controller=True,
    )
    with pytest.raises(ProjectionError):
        task_store.commit(
            "task-1",
            (
                LedgerEvent.create(
                    event_id="child-result-conflict",
                    event_type=CHILD_RESULT_SNAPSHOT_EVENT,
                    payload=conflicting.model_dump(mode="json"),
                    task_execution_id="task-1",
                    agent_owner=main.identity.as_ref(),
                    occurred_at_unix_ms=3,
                ),
            ),
            expected_sequence=1,
            expected_generation=1,
            idempotency_key="child-result-conflict",
            committed_at_unix_ms=3,
        )
    assert task_store.load_head("task-1").sequence == 1

    projected_main = task_store.canonical_projections("task-1")[0].main_agent
    assert projected_main is not None
    missing_session = projected_main.model_copy(
        update={
            "state": AgentLogicalState.RUNNING,
            "current_session_id": "session-missing",
            "updated_at_unix_ms": 4,
        }
    )
    with pytest.raises(ProjectionError):
        task_store.commit(
            "task-1",
            (
                LedgerEvent.create(
                    event_id="main-missing-session",
                    event_type=MAIN_AGENT_SNAPSHOT_EVENT,
                    payload=missing_session.model_dump(mode="json"),
                    task_execution_id="task-1",
                    agent_owner=main.identity.as_ref(),
                    occurred_at_unix_ms=4,
                ),
            ),
            expected_sequence=1,
            expected_generation=1,
            idempotency_key="main-missing-session",
            committed_at_unix_ms=4,
        )
    assert task_store.load_head("task-1").sequence == 1


def test_main_reservation_uses_separate_scoped_external_and_task_indexes(
    tmp_path: Path,
) -> None:
    allocator = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    scope = _scope("owner-origin-port-caller-1")
    first = allocator.reserve_main(
        namespace="person/workbench",
        task_execution_id="task-1",
        scoped_external_idempotency_key=scope,
        catalog=(_name("orion"), _name("lyra")),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=1,
    )
    assert first.scoped_external_idempotency_key == scope
    assert (
        first.external_idempotency_scope_sha256
        != first.main_task_execution_index_sha256
    )
    assert (
        allocator.main_reservation_by_external_key(
            namespace="person/workbench",
            scoped_external_idempotency_key=scope,
        )
        == first
    )
    assert (
        allocator.main_reservation_for_task(
            namespace="person/workbench",
            task_execution_id="task-1",
        )
        == first
    )

    before = allocator._ledger("person/workbench").load_head()
    with pytest.raises(NameLeaseConflictError):
        allocator.reserve_main(
            namespace="person/workbench",
            task_execution_id="task-2",
            scoped_external_idempotency_key=scope,
            catalog=(_name("orion"), _name("lyra")),
            wall_clock="20260824T071530123456Z",
            reserved_at_unix_ms=2,
        )
    with pytest.raises(NameLeaseConflictError):
        allocator.reserve_main(
            namespace="person/workbench",
            task_execution_id="task-1",
            scoped_external_idempotency_key=_scope("another-scope"),
            catalog=(_name("orion"), _name("lyra")),
            wall_clock="20260824T071530123456Z",
            reserved_at_unix_ms=2,
        )
    assert allocator._ledger("person/workbench").load_head() == before

    for invalid in ("", " ", "raw-caller-key", "A" * 64):
        with pytest.raises(NameLeaseConflictError):
            allocator.reserve_main(
                namespace="person/workbench",
                task_execution_id="task-invalid",
                scoped_external_idempotency_key=invalid,
                catalog=(_name("lyra"),),
                wall_clock="20260824T071530123456Z",
                reserved_at_unix_ms=3,
            )


def test_concurrent_one_name_reservations_never_duplicate(tmp_path: Path) -> None:
    allocator = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    catalog = (_name("orion"),)

    def reserve(index: int):
        return IdentityAllocator(tmp_path, name_selector=lambda names: names[0]).reserve_main(
            namespace="person/workbench",
            task_execution_id=f"task-{index}",
            scoped_external_idempotency_key=_scope(f"caller-{index}"),
            catalog=catalog,
            wall_clock="20260824T071530123456Z",
            reserved_at_unix_ms=index,
        )

    with ThreadPoolExecutor(max_workers=2) as executor:
        results = list(executor.map(reserve, (1, 2)))
    assert len({item.identity.agent_id for item in results}) == 2
    assert {item.name_lease.name_snapshot.en for item in results} == {"Orion", "Orion (1)"}
    reserved = [
        lease
        for lease in allocator.load_projection("person/workbench").name_leases
        if lease.state is NameLeaseState.RESERVED
    ]
    assert len(reserved) == 2


def test_scoped_namespaces_and_cross_instance_hlc_allocation(tmp_path: Path) -> None:
    first_allocator = IdentityAllocator(
        tmp_path,
        name_selector=lambda names: names[0],
    )
    second_allocator = IdentityAllocator(
        tmp_path,
        name_selector=lambda names: names[0],
    )

    def allocate(index: int) -> str:
        allocator = first_allocator if index == 1 else second_allocator
        return allocator.allocate_hlc(
            "person/workbench",
            wall_clock="20260824T071530123456Z",
            idempotency_key=f"cross-instance-{index}",
            committed_at_unix_ms=index,
        )

    with ThreadPoolExecutor(max_workers=2) as executor:
        allocated = tuple(executor.map(allocate, (1, 2)))
    assert len(set(allocated)) == 2

    left = first_allocator.reserve_main(
        namespace="person-a/workbench",
        task_execution_id="task-a",
        scoped_external_idempotency_key=_scope("caller-a"),
        catalog=(_name("orion"),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=3,
    )
    right = first_allocator.reserve_main(
        namespace="person-b/workbench",
        task_execution_id="task-b",
        scoped_external_idempotency_key=_scope("caller-b"),
        catalog=(_name("orion"),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=3,
    )
    assert left.identity.agent_id == right.identity.agent_id
    assert left.identity.as_ref() != right.identity.as_ref()


def test_allocator_cannot_trim_ambiguous_corrupt_high_water_tail(
    tmp_path: Path,
) -> None:
    allocator = IdentityAllocator(tmp_path)
    allocator.allocate_hlc(
        "person/workbench",
        wall_clock="20260824T071530123456Z",
        idempotency_key="hlc-operation-1",
        committed_at_unix_ms=1,
    )
    partition = (
        tmp_path
        / "identity_allocator"
        / "namespaces"
        / allocator.namespace_hash("person/workbench")
    )
    (partition / "head.json").write_text("{", encoding="utf-8")
    ambiguous_tail = partition / "ledger" / f"{2:020d}-{'0' * 64}.json"
    ambiguous_tail.write_text("{", encoding="utf-8")

    with pytest.raises(LedgerCorruptionError):
        IdentityAllocator(tmp_path).load_projection("person/workbench")
    assert ambiguous_tail.exists()


def test_projection_damage_rebuilds_and_release_failure_stays_occupied(
    tmp_path: Path,
) -> None:
    allocator = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    reservation = allocator.reserve_main(
        namespace="person/workbench",
        task_execution_id="task-1",
        scoped_external_idempotency_key=_scope("caller-1"),
        catalog=(_name("orion"),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=1,
    )
    projection_path = (
        tmp_path
        / "identity_allocator"
        / "namespaces"
        / allocator.namespace_hash("person/workbench")
        / "name_leases_projection.json"
    )
    projection_path.write_text("{", encoding="utf-8")
    rebuilt = allocator.load_projection("person/workbench")
    assert rebuilt.lease_by_id(reservation.name_lease.lease_id) is not None

    failure = allocator.record_release_failure(
        namespace="person/workbench",
        lease_id=reservation.name_lease.lease_id,
        error_code="cleanup.external_release_failed",
        recorded_at_unix_ms=2,
    )
    assert allocator.leases_requiring_reconciliation("person/workbench") == (failure,)
    lease = allocator.load_projection("person/workbench").lease_by_id(
        reservation.name_lease.lease_id
    )
    assert lease is not None and lease.state is NameLeaseState.RESERVED


def test_same_watermark_allocator_projection_cannot_hide_a_live_lease(
    tmp_path: Path,
) -> None:
    allocator = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    first = allocator.reserve_main(
        namespace="person/workbench",
        task_execution_id="task-1",
        scoped_external_idempotency_key=_scope("caller-1"),
        catalog=(_name("orion"),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=1,
    )
    projection_path = (
        tmp_path
        / "identity_allocator"
        / "namespaces"
        / allocator.namespace_hash("person/workbench")
        / "name_leases_projection.json"
    )
    payload = json.loads(projection_path.read_text(encoding="utf-8"))
    payload["name_leases"] = []
    projection_path.write_text(json.dumps(payload), encoding="utf-8")

    second = allocator.reserve_main(
        namespace="person/workbench",
        task_execution_id="task-2",
        scoped_external_idempotency_key=_scope("caller-2"),
        catalog=(_name("orion"),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=2,
    )
    assert second.name_lease.name_snapshot.en == "Orion (1)"
    assert allocator.load_projection("person/workbench").lease_by_id(first.name_lease.lease_id) == first.name_lease


def test_name_release_requires_durable_authority_evidence(tmp_path: Path) -> None:
    allocator = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    main = allocator.reserve_main(
        namespace="person/workbench",
        task_execution_id="task-1",
        scoped_external_idempotency_key=_scope("caller-1"),
        catalog=(_name("orion"),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=1,
    )
    with pytest.raises(NameLeaseReleaseBlockedError):
        allocator.release_name(
            namespace="person/workbench",
            lease_id=main.name_lease.lease_id,
            reason=NameLeaseReleaseReason.FINAL_LEDGER_CLEANUP_COMPLETE,
            final_store=FinalLedgerStore(tmp_path),
            final_record_id="missing-final",
            released_at_unix_ms=2,
        )

    child = allocator.reserve_child(
        namespace="person/workbench",
        task_execution_id="task-1",
        parent_main_agent=main.identity.as_ref(),
        assignment_id="assignment-1",
        slot_index=0,
        catalog=(_name("sirius", category=AgentNameCategory.STAR),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=2,
    )
    with pytest.raises(NameLeaseReleaseBlockedError):
        allocator.release_name(
            namespace="person/workbench",
            lease_id=child.name_lease.lease_id,
            reason=NameLeaseReleaseReason.CHILD_RESULT_RESOURCE_RELEASED,
            task_store=TaskExecutionStore(tmp_path),
            child_result_ref="missing-result",
            released_at_unix_ms=3,
        )


def test_mark_published_requires_matching_task_ledger_evidence(tmp_path: Path) -> None:
    allocator = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    reservation = allocator.reserve_main(
        namespace="person/workbench",
        task_execution_id="task-1",
        scoped_external_idempotency_key=_scope("caller-1"),
        catalog=(_name("orion"),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=1,
    )
    task_store = TaskExecutionStore(tmp_path)
    task_store.commit(
        "task-1",
        (
            LedgerEvent.create(
                event_id="unrelated-fact",
                event_type="test.fact",
                payload={"unrelated": True},
                task_execution_id="task-1",
                occurred_at_unix_ms=2,
            ),
        ),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key="unrelated-fact",
        committed_at_unix_ms=2,
    )
    with pytest.raises(NameLeaseConflictError):
        allocator.mark_published(
            namespace="person/workbench",
            reservation_id=reservation.reservation_id,
            task_ledger_sequence=1,
            task_store=task_store,
            committed_at_unix_ms=3,
        )


def test_mark_published_freezes_matching_task_transaction_evidence(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    allocator = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    reservation = allocator.reserve_main(
        namespace="person/workbench",
        task_execution_id="task-1",
        scoped_external_idempotency_key=_scope("caller-1"),
        catalog=(_name("orion"),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=1,
    )
    task_store = TaskExecutionStore(tmp_path)
    _publish_main_aggregate(task_store, reservation)

    published = allocator.mark_published(
        namespace="person/workbench",
        reservation_id=reservation.reservation_id,
        task_ledger_sequence=1,
        task_store=task_store,
        committed_at_unix_ms=3,
    )
    assert published.published_to_task_ledger is True
    assert published.published_task_ledger_sequence == 1
    assert published.publication_evidence is not None
    publish_payload = (
        allocator._ledger("person/workbench").read_transactions()[-1].events[0].payload
    )
    assert (
        publish_payload["transaction_sha256"]
        == task_store.load_head("task-1").transaction_sha256
    )
    assert (
        published.publication_evidence.transaction_sha256
        == publish_payload["transaction_sha256"]
    )

    restarted = IdentityAllocator(tmp_path, name_selector=lambda names: names[0])
    assert (
        restarted.mark_published(
            namespace="person/workbench",
            reservation_id=reservation.reservation_id,
            task_ledger_sequence=1,
            task_store=task_store,
            committed_at_unix_ms=4,
        )
        == published
    )

    conflicting_evidence = published.publication_evidence.model_copy(
        update={"transaction_sha256": "0" * 64}
    )
    monkeypatch.setattr(
        task_store,
        "identity_publication_evidence",
        lambda *_args, **_kwargs: conflicting_evidence,
    )
    with pytest.raises(NameLeaseConflictError):
        restarted.mark_published(
            namespace="person/workbench",
            reservation_id=reservation.reservation_id,
            task_ledger_sequence=1,
            task_store=task_store,
            committed_at_unix_ms=5,
        )

    conflicting_payload = dict(publish_payload)
    conflicting_payload["transaction_sha256"] = "0" * 64
    projection = allocator.load_projection("person/workbench")
    allocator._ledger("person/workbench").commit(
        (
            LedgerEvent.create(
                event_id="conflicting-publication-evidence",
                event_type=IDENTITY_PUBLISHED_EVENT,
                payload=conflicting_payload,
                task_execution_id=reservation.task_execution_id,
                agent_owner=reservation.identity.as_ref(),
                occurred_at_unix_ms=6,
            ),
        ),
        expected_sequence=projection.last_sequence,
        expected_generation=0,
        idempotency_key="conflicting-publication-evidence",
        committed_at_unix_ms=6,
    )
    with pytest.raises(LedgerCorruptionError):
        allocator.load_projection("person/workbench")


def test_failed_release_write_does_not_free_the_name(tmp_path: Path) -> None:
    class Fault:
        enabled = False

        def __call__(self, stage: str, _path: Path) -> None:
            if self.enabled and stage == "transaction.before_replace":
                self.enabled = False
                raise OSError("injected release write failure")

    fault = Fault()
    allocator = IdentityAllocator(
        tmp_path,
        name_selector=lambda names: names[0],
        fault_injector=fault,
    )
    main = allocator.reserve_main(
        namespace="person/workbench",
        task_execution_id="task-1",
        scoped_external_idempotency_key=_scope("caller-1"),
        catalog=(_name("orion"),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=1,
    )
    child = allocator.reserve_child(
        namespace="person/workbench",
        task_execution_id="task-1",
        parent_main_agent=main.identity.as_ref(),
        assignment_id="assignment-1",
        slot_index=0,
        catalog=(_name("sirius", category=AgentNameCategory.STAR),),
        wall_clock="20260824T071530123456Z",
        reserved_at_unix_ms=2,
    )
    task_store = TaskExecutionStore(tmp_path)
    result = _commit_released_child_result(task_store, main, child)
    fault.enabled = True
    with pytest.raises(StoreUnavailableError):
        allocator.release_name(
            namespace="person/workbench",
            lease_id=child.name_lease.lease_id,
            reason=NameLeaseReleaseReason.CHILD_RESULT_RESOURCE_RELEASED,
            task_store=task_store,
            child_result_ref=result.child_result_record_id,
            released_at_unix_ms=4,
        )
    lease = (
        IdentityAllocator(tmp_path)
        .load_projection("person/workbench")
        .lease_by_id(child.name_lease.lease_id)
    )
    assert lease is not None and lease.state is NameLeaseState.RESERVED
