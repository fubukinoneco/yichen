import pytest

from core.yichen_llm_workbench.v2.contracts import canonical_json_bytes, canonical_sha256
from core.yichen_llm_workbench.v2.store import LedgerTransaction, fold_task_projections
from core.yichen_llm_workbench.v2.store import projections, records
from core.yichen_llm_workbench.v2.store.events import (
    LIFECYCLE_COMMAND_COMMITTED_EVENT, LIFECYCLE_STATE_DELTA_EVENT,
    MAIN_AGENT_SNAPSHOT_EVENT, TASK_SNAPSHOT_EVENT,
)
from tests.yichen_llm_workbench.v2.test_integrated_store_state import _initial_history
from tests.yichen_llm_workbench.v2.test_unified_state_mechanism import _event, _transaction


def _command(history, **changes):
    state, _ = projections._build_task_projection_fold_state(execution_id="task-1", transactions=history)
    fact = projections.LifecycleCommandFact(
        command_id="command-1", operation="fixture.command", command_payload_sha256="a" * 64,
        task=changes.get("task", {"updated_at_unix_ms": 7}),
        main=changes.get("main", {"updated_at_unix_ms": 11}),
    )
    return _event(LIFECYCLE_COMMAND_COMMITTED_EVENT, fact.model_dump(mode="json"), 5, state.main_snapshot)


def test_command_matches_legacy_formats_and_keeps_distinct_times():
    history = _initial_history()
    state, _ = projections._build_task_projection_fold_state(execution_id="task-1", transactions=history)
    task = state.task_snapshot.model_copy(update={"ledger_sequence": 2, "updated_at_unix_ms": 7})
    main = state.main_snapshot.model_copy(update={"updated_at_unix_ms": 11})
    alternatives = (
        (_command(history),),
        (_event(LIFECYCLE_STATE_DELTA_EVENT, projections.lifecycle_state_delta(
            state.task_snapshot, state.main_snapshot, task, main), 3, main),),
        (_event(TASK_SNAPSHOT_EVENT, task.model_dump(mode="json"), 3, main),
         _event(MAIN_AGENT_SNAPSHOT_EVENT, main.model_dump(mode="json"), 4, main)),
    )
    for events in alternatives:
        transaction = _transaction(history, events)
        cold = LedgerTransaction.model_validate_json(transaction.encoded())
        view, _ = fold_task_projections(execution_id="task-1", transactions=(*history, cold))
        assert view.task_execution == task
        assert view.main_agent == main
        assert cold.committed_at_unix_ms == 2
    unrelated = _transaction(history, (_event("fixture.note", {}, 3, main),))
    view, _ = fold_task_projections(execution_id="task-1", transactions=(*history, unrelated))
    assert view.task_execution == state.task_snapshot
    assert view.main_agent == state.main_snapshot


@pytest.mark.parametrize("extra_type", (TASK_SNAPSHOT_EVENT, MAIN_AGENT_SNAPSHOT_EVENT,
                                       LIFECYCLE_STATE_DELTA_EVENT, "lifecycle.command_receipt"))
def test_command_rejects_competing_authority_before_publishing_candidate(extra_type):
    history = _initial_history()
    state, _ = projections._build_task_projection_fold_state(execution_id="task-1", transactions=history)
    transaction = _transaction(history, (_command(history), _event(extra_type, {}, 6, state.main_snapshot)))
    with pytest.raises(projections.ProjectionError, match="competing state authorities"):
        projections._advance_task_projection_fold_state(state, transaction)
    assert state.previous_sequence == 1
    assert state.task_snapshot.ledger_sequence == 1


@pytest.mark.parametrize("changes", ({"ledger_sequence": 2}, {"generation": 0}, {"goal": "new"}))
def test_command_rejects_derived_and_immutable_fields(changes):
    with pytest.raises(ValueError, match="invalid or transaction-derived"):
        _command(_initial_history(), task=changes)


@pytest.mark.parametrize("new_fact", (False, True))
def test_cold_transaction_version_cannot_downgrade_command_capability(new_fact):
    history = _initial_history()
    event = _command(history)
    if not new_fact:
        event = event.model_copy(update={"event_type": "fixture.note"})
    transaction = _transaction(history, (event,))
    wire = transaction.model_dump(mode="json")
    wire["schema_version"] = "2.0" if new_fact else "2.1"
    wire["transaction_sha256"] = canonical_sha256({key: value for key, value in wire.items() if key != "transaction_sha256"})
    with pytest.raises(ValueError, match="version does not authorize"):
        LedgerTransaction.model_validate_json(canonical_json_bytes(wire))


def test_generated_command_shares_accepted_aggregates_without_encoding(monkeypatch):
    history = _initial_history()
    state, _ = projections._build_task_projection_fold_state(execution_id="task-1", transactions=history)
    task = state.task_snapshot.model_copy(update={"ledger_sequence": 2, "updated_at_unix_ms": 7})
    main = state.main_snapshot.model_copy(update={"updated_at_unix_ms": 11})
    event = _command(history)
    fact = projections.LifecycleCommandFact.model_validate_json(canonical_json_bytes(event.payload))
    projections.remember_lifecycle_command(event, fact, state.task_snapshot, state.main_snapshot, task, main)
    transaction = _transaction(history, (event,))
    monkeypatch.setattr(projections, "canonical_json_bytes", lambda *_: pytest.fail("accepted command was re-encoded"))
    candidate, _ = projections._advance_task_projection_fold_state(state, transaction)
    assert candidate.task_snapshot is task
    assert candidate.main_snapshot is main


def test_command_derives_generation_and_sequence_only_from_own_transaction():
    history = _initial_history()
    event = _command(history)
    result = records._prepare_ledger_transaction(
        prepared_events=records._prepare_ledger_events((event,)), ledger_id="task-1",
        ledger_kind="task", sequence=2, previous_transaction_sha256=history[-1].transaction_sha256,
        generation=1, idempotency_key="generation-command", committed_at_unix_ms=20,
    )
    view, _ = fold_task_projections(execution_id="task-1", transactions=(*history, result.transaction))
    assert view.task_execution.generation == view.main_agent.current_generation == 1
    assert view.task_execution.ledger_sequence == 2
    assert view.task_execution.updated_at_unix_ms == 7
    assert view.main_agent.updated_at_unix_ms == 11


@pytest.mark.parametrize("sequence", (1, 2))
def test_transaction_envelope_two_groups_match_canonical_bytes(monkeypatch, sequence):
    from core.yichen_llm_workbench.v2.store import LedgerEvent

    event = LedgerEvent.create(event_type="fixture.unicode", event_id="wire-1", payload={
        "text": "\u6613\u8fb0\\\"\n", "nested": [None, 4, True],
    }, occurred_at_unix_ms=1)
    prepared = records._prepare_ledger_events((event,))
    observed = []
    monkeypatch.setattr(records, "record_probe_metric", lambda name, **kw: observed.append((name, kw["units"])))
    result = records._prepare_ledger_transaction(
        prepared_events=prepared, ledger_id="task-1", ledger_kind="task", sequence=sequence,
        previous_transaction_sha256=None if sequence == 1 else "b" * 64, generation=3,
        idempotency_key='quote"backslash\\', committed_at_unix_ms=123,
    )
    assert result.encoded == canonical_json_bytes(result.transaction)
    digest_payload = result.transaction.model_dump(mode="json", exclude={"transaction_sha256"})
    assert result.transaction_sha256 == canonical_sha256(digest_payload)
    assert ("store.transaction-envelope-group-encodings", 2) in observed
    assert not any("scalar-encodings" in name for name, _ in observed)
