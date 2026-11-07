from types import SimpleNamespace

import pytest

from core.yichen_llm_workbench.v2 import lifecycle
from core.yichen_llm_workbench.v2.contracts import AgentLogicalState, MainAgent, canonical_sha256
from core.yichen_llm_workbench.v2.store import LedgerEvent, LedgerTransaction, fold_task_projections
from core.yichen_llm_workbench.v2.store.events import (
    TASK_SNAPSHOT_EVENT, MAIN_AGENT_SNAPSHOT_EVENT, LIFECYCLE_STATE_DELTA_EVENT,
)
from core.yichen_llm_workbench.v2.store.projections import (
    _TaskProjectionFoldState, _apply_lifecycle_delta, lifecycle_state_delta,
    _advance_task_projection_state,
)
from tests.yichen_llm_workbench.v2.test_contracts import (
    _queued_task, _main_identity, _main_lease, _title,
)
from tests.yichen_llm_workbench.v2.test_incremental_live_projections import MemoryStore
from core.yichen_llm_workbench.v2 import budget, planning
from core.yichen_llm_workbench.v2.contracts import WorkbenchV2Contract


def _initial():
    task = _queued_task()
    main = MainAgent(schema_version="2.0", task_execution_id=task.execution_id, task_port_ref=task.task_port_ref,
                     identity=_main_identity(), name_lease=_main_lease(), title_snapshot=_title(),
                     state=AgentLogicalState.READY, current_generation=0,
                     created_at_unix_ms=1, updated_at_unix_ms=1)
    return task, main


def _transaction(history, events):
    sequence = len(history) + 1
    return LedgerTransaction.create(
        ledger_id="task-1", ledger_kind="task", sequence=sequence, generation=0,
        previous_transaction_sha256=history[-1].transaction_sha256 if history else None,
        idempotency_key=f"write-{sequence}",
        idempotency_payload_sha256=canonical_sha256([event.model_dump(mode="json") for event in events]),
        events=events, committed_at_unix_ms=sequence,
    )


def _event(event_type, payload, number, main):
    return LedgerEvent.create(event_type=event_type, payload=payload, event_id=f"event-{number}",
                              task_execution_id="task-1", agent_owner=main.identity.as_ref(),
                              occurred_at_unix_ms=number)


def test_delta_matches_legacy_snapshots_and_excludes_static_content():
    task, main = _initial()
    history = (_transaction((), (
        _event(TASK_SNAPSHOT_EVENT, task.model_dump(mode="json"), 1, main),
        _event(MAIN_AGENT_SNAPSHOT_EVENT, main.model_dump(mode="json"), 2, main),
    )),)
    next_task = task.model_copy(update={"ledger_sequence": 2, "updated_at_unix_ms": 2})
    next_main = main.model_copy(update={"updated_at_unix_ms": 2})
    delta = lifecycle_state_delta(task, main, next_task, next_main)
    assert delta == {"task": {"ledger_sequence": 2, "updated_at_unix_ms": 2},
                     "main": {"updated_at_unix_ms": 2}}
    changed = _transaction(history, (_event(LIFECYCLE_STATE_DELTA_EVENT, delta, 3, main),))
    legacy = _transaction(history, (
        _event(TASK_SNAPSHOT_EVENT, next_task.model_dump(mode="json"), 3, main),
        _event(MAIN_AGENT_SNAPSHOT_EVENT, next_main.model_dump(mode="json"), 4, main),
    ))
    current, _ = fold_task_projections(execution_id="task-1", transactions=(*history, changed))
    old, _ = fold_task_projections(execution_id="task-1", transactions=(*history, legacy))
    assert current.task_execution == old.task_execution == next_task
    assert current.main_agent == old.main_agent == next_main


@pytest.mark.parametrize("change", ({"goal": "changed"}, {"ledger_sequence": True}, {"ledger_sequence": 99}))
def test_invalid_delta_does_not_publish_partial_snapshots(change):
    task, main = _initial()
    state = _TaskProjectionFoldState(execution_id="task-1", task_snapshot=task, main_snapshot=main)
    event = _event(LIFECYCLE_STATE_DELTA_EVENT, {"task": change, "main": {}}, 3, main)
    with pytest.raises(ValueError):
        _apply_lifecycle_delta(state, event, SimpleNamespace(sequence=2, generation=0))
    assert state.task_snapshot is task and state.main_snapshot is main


@pytest.mark.parametrize("task_changes,main_changes", (
    ({"updated_at_unix_ms": -1}, {}),
    ({"current_plan_revision_id": ""}, {}),
    ({"updated_at_unix_ms": 0}, {}),
    ({"lifecycle_state": "terminal"}, {}),
    ({"final_ledger_record_id": "final-1"}, {}),
    ({}, {"updated_at_unix_ms": -1}),
    ({}, {"current_session_id": ""}),
    ({}, {"updated_at_unix_ms": 0}),
    ({}, {"state": "running"}),
    ({}, {"current_session_id": "session-1"}),
))
def test_delta_preserves_field_and_aggregate_contracts(task_changes, main_changes):
    task, main = _initial()
    state = _TaskProjectionFoldState(execution_id="task-1", task_snapshot=task, main_snapshot=main)
    event = _event(LIFECYCLE_STATE_DELTA_EVENT,
                   {"task": {"ledger_sequence": 2, **task_changes}, "main": main_changes}, 3, main)
    with pytest.raises(ValueError):
        _apply_lifecycle_delta(state, event, SimpleNamespace(sequence=2, generation=0))
    assert state.task_snapshot is task and state.main_snapshot is main


def test_lifecycle_advances_only_new_facts_and_matches_cold_view(monkeypatch):
    task, main = _initial()
    history = (_transaction((), (
        _event(TASK_SNAPSHOT_EVENT, task.model_dump(mode="json"), 1, main),
        _event(MAIN_AGENT_SNAPSHOT_EVENT, main.model_dump(mode="json"), 2, main),
        _event(lifecycle.CANCEL_INTENT_EVENT, {"reason": "test", "requested_by": "caller"}, 3, main),
    )),)
    store = MemoryStore()
    store._read_scope_lifecycle_view = lambda *_: None
    store._cache_read_scope_lifecycle_view = lambda *_: None
    store._read_scope_task_projections = lambda *_: None
    store._current_task_projection_state = lambda execution, txs: (
        None, fold_task_projections(execution_id=execution, transactions=txs))
    owner = object.__new__(lifecycle.LifecycleController)
    owner.task_store = store
    calls = []
    original = lifecycle.canonical_json_bytes

    def encoded(value):
        calls.append(1)
        return original(value)

    monkeypatch.setattr(lifecycle, "canonical_json_bytes", encoded)
    first = owner._view_from_transactions("task-1", history)
    assert len(calls) == 1
    for _ in range(10):
        assert owner._view_from_transactions("task-1", history) is first
    for number in range(2, 12):
        history += (_transaction(history, (_event("test.note", {"number": number}, number + 3, main),)),)
        current = owner._view_from_transactions("task-1", history)
    assert len(calls) == 1
    assert current == owner._build_lifecycle_view_from_transactions("task-1", history)
    assert len(calls) == 2


class _NumberBody(WorkbenchV2Contract):
    number: int


@pytest.mark.parametrize("module,prefix", ((budget, "b06"), (planning, "b05")))
def test_typed_fact_survives_commit_but_copy_and_reload_require_acceptance(monkeypatch, module, prefix):
    codec_type = getattr(module, f"{prefix.upper()}EventCodec")
    basis_type = getattr(module, f"{prefix.upper()}EventBasis")
    state_type = getattr(module, f"{prefix.upper()}FoldState")
    corruption = getattr(module, f"{prefix.upper()}CorruptionError")
    body = _NumberBody(number=42)
    if module is budget:
        values = dict(fuse_ref="fuse-1", execution_id="task-1", reason="test",
                      triggering_dimensions=(), root_remaining_at_fuse=None,
                      activated_at_unix_ms=2, activated_by_controller=True,
                      trigger_kind=budget.FuseTriggerKind.CONTROL_EMERGENCY)
        body = budget.FuseActivatedEventData(fuse=budget.FuseRecord(
            **values, fuse_sha256=canonical_sha256({**values, "triggering_dimensions": []}),
        ))
    codec = codec_type({f"{prefix}.test": type(body)})
    fact = codec.make_fact(
        event_type=f"{prefix}.test", body=body,
        command_id="command-1", command_payload_sha256="a" * 64,
        basis=basis_type(
            execution_id="task-1", previous_head_sequence=1,
            previous_head_transaction_sha256="b" * 64, generation=1,
            main_agent_owner_sha256="c" * 64,
            session_id="session-1", lease_id="lease-1", lease_owner_ref="worker-1",
        ), previous_state=state_type(execution_id="task-1"),
    )
    record = lifecycle._domain_fact_record(
        fact, transaction_sequence=2, transaction_sha256="d" * 64,
        generation=1, event_index=0, event_id="candidate-1", occurred_at_unix_ms=2,
    )
    event = lifecycle._domain_fact_event(
        fact, event_id="committed-1", occurred_at_unix_ms=2, task_execution_id="task-1",
    )
    tx = _transaction((), (event,))
    owner = object.__new__(lifecycle.LifecycleController)
    owner.task_store = MemoryStore()
    committed = owner._domain_event_view_from_transactions(
        "task-1", (tx,), event_types=None,
    ).events[0]
    assert record.payload is committed.payload is fact.payload
    original = module.canonical_json_bytes
    calls = []

    def counted(value):
        calls.append(1)
        return original(value)

    monkeypatch.setattr(module, "canonical_json_bytes", counted)
    shared_codec = codec_type({f"{prefix}.test": type(body)})
    generated = codec.decode_record(record)
    assert shared_codec.decode_record(committed).body is generated.body
    assert calls == []
    cold = lifecycle.DomainEventRecord.model_validate_json(committed.model_dump_json())
    assert shared_codec.decode_record(cold).body == generated.body
    assert calls
    assert "_accepted_domain_payload" not in committed.model_dump()
    modified = committed.model_copy(update={"payload_sha256": "0" * 64})
    with pytest.raises(corruption, match="payload digest"):
        codec.decode_record(modified)


def test_typed_fact_does_not_cross_custom_body_codec_semantics():
    def adapter(number):
        return planning.B05EventBodyCodec(
            runtime_type=_NumberBody, wire_type=_NumberBody,
            encode_body=lambda body: body,
            decode_body=lambda encoded, context: _NumberBody(number=number),
            wire_schema_ref="same-schema",
        )
    first = planning.B05EventCodec({"b05.test": adapter(1)})
    second = planning.B05EventCodec({"b05.test": adapter(2)})
    assert first._registry_lineage != second._registry_lineage


def test_projection_clone_shares_unchanged_collections_and_isolates_new_writes():
    _, main = _initial()
    previous = _TaskProjectionFoldState(execution_id="task-1")
    changed = previous.clone()
    tx = _transaction((), (_event("test.note", {"number": 1}, 1, main),))
    _advance_task_projection_state(changed, tx)
    assert changed.sessions is previous.sessions
    assert changed.child_assignments is previous.child_assignments
    assert changed.inbox is previous.inbox
    assert previous.timeline == ()
    later = changed.clone()
    message = _event("inbox.upsert", {"inbox_id": "notice-1", "inbox_kind": "notice",
                                      "payload": {"text": "new"}}, 2, main)
    _advance_task_projection_state(later, _transaction((tx,), (message,)))
    assert changed.inbox == previous.inbox == {}
    assert later.inbox is not changed.inbox
    assert tuple(later.inbox) == ("notice-1",)
    assert len(changed.timeline) == 1 and len(later.timeline) == 2
