import pytest

from core.yichen_llm_workbench.v2.contracts import (
    BudgetVector, ChildResourceState, ChildResultRecord, ChildWorkDisposition,
)
from core.yichen_llm_workbench.v2.store import LedgerConflictError, TaskExecutionStore
from core.yichen_llm_workbench.v2.store import projections
from core.yichen_llm_workbench.v2.store.events import (
    CHILD_RESULT_SNAPSHOT_EVENT, LIFECYCLE_STATE_DELTA_EVENT,
    MAIN_AGENT_SNAPSHOT_EVENT, TASK_SNAPSHOT_EVENT,
)
from core.yichen_llm_workbench.v2.store.store import _LiveLedgerState
from tests.yichen_llm_workbench.v2.test_contracts import _child_identity, _child_name
from tests.yichen_llm_workbench.v2.test_live_store_state import ledger, append
from tests.yichen_llm_workbench.v2.test_unified_state_mechanism import _initial, _transaction, _event


def _initial_history():
    task, main = _initial()
    return (_transaction((), (
        _event(TASK_SNAPSHOT_EVENT, task.model_dump(mode="json"), 1, main),
        _event(MAIN_AGENT_SNAPSHOT_EVENT, main.model_dump(mode="json"), 2, main),
    )),)


def test_generated_delta_keeps_accepted_aggregates_without_json(monkeypatch):
    history = _initial_history()
    state, _ = projections._build_task_projection_fold_state(execution_id="task-1", transactions=history)
    task, main = state.task_snapshot, state.main_snapshot
    updated = task.model_copy(update={"ledger_sequence": 2, "updated_at_unix_ms": 2})
    event = projections.remember_lifecycle_delta(
        _event(LIFECYCLE_STATE_DELTA_EVENT,
               projections.lifecycle_state_delta(task, main, updated, main), 3, main),
        task, main, updated, main,
    )
    transaction = _transaction(history, (event,))

    def no_encoding(*_args, **_kwargs):
        pytest.fail("accepted delta was encoded again")

    monkeypatch.setattr(projections, "canonical_json_bytes", no_encoding)
    candidate, (view, _) = projections._advance_task_projection_fold_state(state, transaction)
    assert candidate.task_snapshot is view.task_execution is updated
    assert candidate.main_snapshot is main
    assert state.task_snapshot is task and state.previous_sequence == 1


@pytest.mark.parametrize("history_size", (1, 10, 100))
def test_unrelated_append_does_not_revisit_relations_or_sorted_collections(monkeypatch, history_size):
    history = _initial_history()
    state, first_views = projections._build_task_projection_fold_state(execution_id="task-1", transactions=history)
    for number in range(1, history_size):
        transaction = _transaction(history, (_event("test.note", {"n": number}, number + 2, state.main_snapshot),))
        history += (transaction,)
        state, _ = projections._advance_task_projection_fold_state(state, transaction)
    observed = []
    monkeypatch.setattr(projections, "record_probe_metric", lambda name, **kw: observed.append((name, kw["units"])))
    transaction = _transaction(history, (_event("test.note", {"n": history_size}, history_size + 2, state.main_snapshot),))
    candidate, views = projections._advance_task_projection_fold_state(state, transaction)
    assert observed == [("store.projection-relations", 0)]
    assert views[0].agent_sessions is first_views[0].agent_sessions
    assert projections._project_task_projection_state(candidate) is views
    assert len(candidate.events_by_type["test.note"]) == history_size
    assert state.previous_sequence == history_size


def test_equal_child_result_occurrences_remain_ambiguous():
    history = _initial_history()
    _, main = _initial()
    result = ChildResultRecord(
        schema_version="2.0", child_result_record_id="child-result-1",
        assignment_id="assignment-1", task_execution_id="task-1",
        parent_main_agent=main.identity.as_ref(), child_identity=_child_identity(),
        child_name_snapshot=_child_name(), terminal_disposition=ChildWorkDisposition.COMPLETED,
        report_missing=False, conclusion_summary="done", parent_plan_recommendations=(),
        budget_consumed=BudgetVector(wall_time_ms=0), budget_refunded=BudgetVector(wall_time_ms=0),
        resource_state=ChildResourceState.RELEASED, committed_sequence=2,
        committed_at_unix_ms=2, committed_by_controller=True,
    )
    history += (_transaction(history, tuple(
        _event(CHILD_RESULT_SNAPSHOT_EVENT, result.model_dump(mode="json"), number, main)
        for number in (3, 4)
    )),)
    accepted = projections._build_task_projection_fold_state(execution_id="task-1", transactions=history)
    store = object.__new__(TaskExecutionStore)
    store.read_transactions = lambda _execution: history
    store._current_task_projection_state = lambda *_: accepted
    assert len(accepted[0].child_results) == 1
    assert len(accepted[0].child_result_sources["child-result-1"]) == 2
    with pytest.raises(LedgerConflictError, match="missing or not immutable"):
        store.child_result_evidence("task-1", child_result_record_id="child-result-1")


@pytest.mark.parametrize("history_size", (1, 10, 100))
def test_source_append_shares_prefix_without_reading_it(monkeypatch, history_size):
    history = _initial_history()
    state, _ = projections._build_task_projection_fold_state(execution_id="task-1", transactions=history)
    for number in range(history_size):
        transaction = _transaction(history, (_event("test.note", {"n": number}, number + 2, state.main_snapshot),))
        history += (transaction,)
        state, _ = projections._advance_task_projection_fold_state(state, transaction)
    prefix = state.events_by_type["test.note"]
    original_items = tuple(prefix)
    transaction = _transaction(history, (_event("test.note", {"n": "next"}, history_size + 2, state.main_snapshot),))

    def no_prefix_access(*args, **kwargs):
        pytest.fail("source append visited the accepted prefix")

    with monkeypatch.context() as patch:
        patch.setattr(projections._EventSourceLog, "__iter__", no_prefix_access)
        patch.setattr(projections._EventSourceLog, "__getitem__", no_prefix_access)
        candidate, _ = projections._advance_task_projection_fold_state(state, transaction)
    sources = candidate.events_by_type["test.note"]
    assert sources.previous is prefix
    assert len(sources) == history_size + 1
    assert state.events_by_type["test.note"] is prefix
    assert tuple(prefix) == original_items
    assert sources[-1] == (transaction, transaction.events[0])
    assert sources[history_size - 1] is prefix[-1]
    assert sources[history_size:] == ((transaction, transaction.events[0]),)
    expected = (*original_items, (transaction, transaction.events[0]))
    assert tuple(sources) == expected
    for selection in (slice(None), slice(0, 0), slice(-2, None), slice(None, None, -1), slice(1, None, 2)):
        assert sources[selection] == expected[selection]
    with pytest.raises(IndexError):
        sources[len(sources)]


def test_successful_ledger_append_preserves_owned_indexes(live_graph, monkeypatch):
    target = ledger(live_graph, "integrated-index")
    first = append(target, "integrated-index-1")
    state = target._live_state()
    ids, events = state.idempotency_transactions, state.event_ids
    old_remember = _LiveLedgerState.remember
    observations = []

    def remember(self, transactions, head):
        observations.append((self is state, self.transactions[-1] is first))
        return old_remember(self, transactions, head)

    monkeypatch.setattr(_LiveLedgerState, "remember", remember)
    second = append(target, "integrated-index-2", sequence=1)
    assert observations == [(True, True)]
    assert state.idempotency_transactions is ids and state.event_ids is events
    assert ids["integrated-index-2"] is second
    assert append(target, "integrated-index-2", sequence=1) is second
    assert len(target.read_transactions()) == 2


def test_projection_rejects_invalid_empty_identity():
    with pytest.raises(ValueError):
        projections.fold_task_projections(execution_id="", transactions=())
