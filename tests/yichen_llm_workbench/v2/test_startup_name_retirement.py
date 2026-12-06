from datetime import datetime, timezone

import pytest

from core.yichen_llm_workbench.v2.contracts import BudgetVector, ChildResourceState, ChildResultRecord, ChildWorkDisposition, canonical_sha256
from core.yichen_llm_workbench.v2.identity_contracts import AgentNameCategory, NameLeaseReleaseReason, NameLeaseState
from core.yichen_llm_workbench.v2.store.events import CHILD_RESULT_SNAPSHOT_EVENT, LedgerEvent
from core.yichen_llm_workbench.v2.store import LedgerCorruptionError, StartupAuthorityError
from core.yichen_llm_workbench.v2.store.identity_allocator import (
    IdentityAllocator, NameLeaseConflictError, fold_allocator_projection,
)
from core.yichen_llm_workbench.v2.store.records import LedgerTransaction
from tests.yichen_llm_workbench.v2.test_admission import (
    _complete_store_startup_handoff, _controller, _request,
    _startup_coordinator_for_store, _startup_downstream,
)
from tests.yichen_llm_workbench.v2.test_identity_allocator import _name
from tests.yichen_llm_workbench.v2.test_scheduler import _origin


def test_startup_retires_name_occupancy_without_releasing_identity_or_responsibility(tmp_path):
    admission, store, allocator, scheduler = _controller(tmp_path)
    old = admission.submit(_request(key="old-name-owner"), origin=_origin("owner"))
    assert old.execution_id is not None
    _complete_store_startup_handoff(store)
    old_view = scheduler.lifecycle.read_lifecycle_view(old.execution_id)
    namespace = old_view.main_agent.identity.agent_authority_namespace
    child_arguments = dict(
        namespace=namespace, task_execution_id=old.execution_id,
        parent_main_agent=old_view.main_agent.identity.as_ref(), assignment_id="old-child",
        slot_index=0, catalog=(_name("sirius", category=AgentNameCategory.STAR),),
        wall_clock=datetime(2026, 8, 24, tzinfo=timezone.utc), reserved_at_unix_ms=1_777_000_000_000,
    )
    child = allocator.reserve_child(**child_arguments)
    before = allocator.load_projection(namespace)
    coordinator = _startup_coordinator_for_store(store)

    def restart():
        with coordinator.startup_authority() as authority:
            result = coordinator.recover(
                startup_authority=authority,
                downstream_port=_startup_downstream(coordinator, authority),
                _close_previous_tasks=True,
            )
        assert result.startup_state == "handoff_complete", result.startup_blockers

    restart()
    retired = allocator.load_projection(namespace)
    [fact] = retired.startup_name_retirements
    assert fact.reservation_ids == tuple(sorted(item.reservation_id for item in before.reservations))
    assert retired.last_sequence == before.last_sequence + 1
    assert retired.reservations == before.reservations
    assert retired.name_leases == before.name_leases
    assert retired.durable_hlc_high_water == before.durable_hlc_high_water
    assert all(item.state is NameLeaseState.RESERVED for item in retired.name_leases)
    assert scheduler.lifecycle.read_lifecycle_view(old.execution_id).main_agent.identity == old_view.main_agent.identity
    restart()
    assert allocator.load_projection(namespace) == retired
    cold = IdentityAllocator(tmp_path)
    assert cold.load_projection(namespace) == retired
    transactions = cold._ledger(namespace).read_transactions()
    assert fold_allocator_projection(namespace=namespace, transactions=transactions) == retired
    retirement_transaction = transactions[-1]
    retirement_event = retirement_transaction.events[0]
    incomplete = fact.model_dump(mode="json")
    incomplete["reservation_ids"] = [fact.reservation_ids[0]]
    damaged_event = LedgerEvent.create(
        event_id=retirement_event.event_id, event_type=retirement_event.event_type,
        payload=incomplete, task_execution_id=old.execution_id,
        agent_owner=retirement_event.agent_owner, occurred_at_unix_ms=retirement_event.occurred_at_unix_ms,
    )
    damaged_transaction = LedgerTransaction.create(**{
        field: getattr(retirement_transaction, field) for field in (
            "ledger_id", "ledger_kind", "sequence", "previous_transaction_sha256", "generation",
            "idempotency_key", "committed_at_unix_ms",
        )
    }, events=(damaged_event,), idempotency_payload_sha256=canonical_sha256([damaged_event.model_dump(mode="json")]))
    with pytest.raises(LedgerCorruptionError, match="startup_name_occupancy_retired"):
        fold_allocator_projection(namespace=namespace, transactions=(*transactions[:-1], damaged_transaction))
    assert allocator.reserve_child(**child_arguments) == child
    with pytest.raises(NameLeaseConflictError, match="retired Task"):
        allocator.reserve_child(**{**child_arguments, "assignment_id": "new-child-for-old-task", "slot_index": 1})

    new = admission.submit(_request(key="new-name-owner"), origin=_origin("owner"))
    assert new.execution_id is not None
    new_view = scheduler.lifecycle.read_lifecycle_view(new.execution_id)
    assert new_view.main_agent.identity.english_name_key == old_view.main_agent.identity.english_name_key
    assert new_view.main_agent.identity.agent_id != old_view.main_agent.identity.agent_id
    next_child = allocator.reserve_child(**{
        **child_arguments, "task_execution_id": new.execution_id,
        "parent_main_agent": new_view.main_agent.identity.as_ref(), "assignment_id": "new-child",
    })
    assert next_child.identity.english_name_key == child.identity.english_name_key
    assert next_child.identity.agent_id != child.identity.agent_id
    assert allocator.main_reservation_for_task(namespace=namespace, task_execution_id=old.execution_id).identity == old_view.main_agent.identity

    # A later genuine old-child closure releases only its old lease, never the
    # new same-name occupancy. No Main finalization proof is manufactured.
    head = store.load_head(old.execution_id)
    result = ChildResultRecord(
        schema_version="2.0", child_result_record_id="old-child-result",
        assignment_id=child.assignment_id, task_execution_id=old.execution_id,
        parent_main_agent=old_view.main_agent.identity.as_ref(), child_identity=child.identity,
        child_name_snapshot=child.name_lease.name_snapshot,
        terminal_disposition=ChildWorkDisposition.CANCELLED, report_missing=False,
        conclusion_summary="The never-started old child was cancelled.",
        budget_consumed=BudgetVector(), budget_refunded=BudgetVector(),
        resource_state=ChildResourceState.RELEASED, committed_sequence=head.sequence + 1,
        committed_at_unix_ms=1_777_000_000_001, committed_by_controller=True,
    )
    store.commit(old.execution_id, (LedgerEvent.create(
        event_id="old-child-result", event_type=CHILD_RESULT_SNAPSHOT_EVENT,
        payload=result.model_dump(mode="json"), task_execution_id=old.execution_id,
        agent_owner=old_view.main_agent.identity.as_ref(), occurred_at_unix_ms=result.committed_at_unix_ms,
    ),), expected_sequence=head.sequence, expected_generation=head.generation,
        idempotency_key="old-child-result", committed_at_unix_ms=result.committed_at_unix_ms)
    allocator.release_name(
        namespace=namespace, lease_id=child.name_lease.lease_id,
        reason=NameLeaseReleaseReason.CHILD_RESULT_RESOURCE_RELEASED,
        task_store=store, child_result_ref=result.child_result_record_id,
    )
    assert allocator.load_projection(namespace).lease_by_id(next_child.name_lease.lease_id).state is NameLeaseState.RESERVED
    third_child = allocator.reserve_child(**{
        **child_arguments, "task_execution_id": new.execution_id,
        "parent_main_agent": new_view.main_agent.identity.as_ref(), "assignment_id": "third-child", "slot_index": 1,
    })
    assert third_child.name_lease.name_snapshot.en == next_child.name_lease.name_snapshot.en + " (1)"
    assert len({item.identity.agent_id for item in (child, next_child, third_child)}) == 3
    with pytest.raises(StartupAuthorityError):
        allocator._retire_task_name_occupancy_for_startup(
            new.execution_id, source_head_sha256=store._startup_authority_snapshot(new.execution_id)[0],
            stopped_head_sha256=new_view.head_transaction_sha256, lifecycle=scheduler.lifecycle,
        )
