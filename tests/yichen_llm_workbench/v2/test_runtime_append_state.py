from contextlib import nullcontext
from types import SimpleNamespace

import pytest

import core.yichen_llm_workbench.v2.child_runtime as child
import core.yichen_llm_workbench.v2.provider_runtime as provider
from core.yichen_llm_workbench.v2.store.store import StoreUnavailableError


@pytest.mark.parametrize("kind", ("provider", "child"))
def test_runtime_append_uses_one_snapshot_and_returns_only_committed_state(kind):
    """Append orchestration must not recover its history again after publication."""
    calls = []
    transactions = (SimpleNamespace(sequence=7, generation=1),)
    fact = SimpleNamespace(model_dump=lambda **_kwargs: {"test_fact": "accepted"})
    if kind == "provider":
        identity = provider.ProviderAttemptIdentity.create(
            execution_id="task-1", step_id="step-1", attempt_id="attempt-1"
        )
        store = object.__new__(provider._ProviderAttemptStore)
        state = provider._ProviderAttemptState(identity=identity)
        event_type = provider._ATTEMPT_CLAIMED_EVENT
        store._operation_fence = lambda _identity: nullcontext()
    else:
        identity = child._ChildRuntimeIdentity.create(
            execution_id="task-1", assignment_id="child-1", generation=1
        )
        store = object.__new__(child._ChildRuntimeStore)
        state = child._ChildRuntimeState(identity=identity)
        event_type = child._CLAIMED_EVENT
    accepted = object()

    def read_transactions():
        calls.append("snapshot")
        return transactions

    def commit(events, **kwargs):
        calls.append("publish")
        assert len(events) == 1
        assert kwargs["expected_sequence"] == 7
        assert kwargs["expected_generation"] == 1
        assert kwargs["new_generation"] is None

    ledger = SimpleNamespace(read_transactions=read_transactions, commit=commit)
    store._ledger = lambda _identity: ledger
    store._task_store = SimpleNamespace()
    store._cached_state = lambda *_args, accepted_state=None: (
        accepted_state if accepted_state is not None else state
    )
    store._advance = lambda *_args: accepted

    def reread(_identity):
        pytest.fail("successful append reread its accepted history")

    store._read_fenced = reread
    if kind == "provider":
        result = store.append(
            identity, event_type=event_type, fact=fact, occurred_at_unix_ms=1
        )
    else:
        result = store.append_fenced(
            identity, event_type=event_type, fact=fact, occurred_at_unix_ms=1,
            idempotency_suffix="claim",
        )
    assert result is accepted
    assert calls == ["snapshot", "publish"]


def test_provider_append_does_not_return_candidate_after_failed_publication():
    identity = provider.ProviderAttemptIdentity.create(
        execution_id="task-1", step_id="step-1", attempt_id="attempt-1"
    )
    store = object.__new__(provider._ProviderAttemptStore)
    state = provider._ProviderAttemptState(identity=identity)
    fact = SimpleNamespace(model_dump=lambda **_kwargs: {"test_fact": "accepted"})

    def fail_publish(*_args, **_kwargs):
        raise StoreUnavailableError("injected publication failure")

    store._operation_fence = lambda _identity: nullcontext()
    store._ledger = lambda _identity: SimpleNamespace(
        read_transactions=lambda: (), commit=fail_publish
    )
    invalidated = []
    store._task_store = SimpleNamespace(
        _invalidate_live_task_volatile_state=invalidated.append
    )
    store._cached_state = lambda *_args: state
    store._advance = lambda *_args: object()
    with pytest.raises(provider.ProviderRuntimeCorruptionError):
        store.append(
            identity, event_type=provider._ATTEMPT_CLAIMED_EVENT,
            fact=fact, occurred_at_unix_ms=1,
        )
    assert invalidated == ["task-1"]


def _receipt_index_controller():
    from core.yichen_llm_workbench.v2.lifecycle import LifecycleController
    from core.yichen_llm_workbench.v2.store.store import _LiveProjectionValue

    controller = object.__new__(LifecycleController)
    cells = {}

    def project(execution_id, namespace, lineage, *, head_sequence,
                head_transaction_sha256, builder):
        cell = cells.setdefault((execution_id, namespace, lineage), _LiveProjectionValue())
        return cell.project(sequence=head_sequence, head=head_transaction_sha256,
                            builder=builder)

    controller._project_live_value = project
    return controller, cells


def _receipt_transaction(sequence, command_id=None, *, generation=1, digest=None,
                         receipt_generation=None):
    from core.yichen_llm_workbench.v2.lifecycle import (
        COMMAND_RECEIPT_EVENT, LifecycleCommandReceipt,
    )
    from core.yichen_llm_workbench.v2.store.events import LedgerEvent

    events = ()
    if command_id is not None:
        receipt = LifecycleCommandReceipt(
            command_id=command_id, operation="test.receipt",
            command_payload_sha256="a" * 64, committed_sequence=sequence,
            resulting_generation=(generation if receipt_generation is None
                                  else receipt_generation),
        )
        events = (LedgerEvent.create(
            event_id=f"receipt:{command_id}:{sequence}",
            event_type=COMMAND_RECEIPT_EVENT,
            occurred_at_unix_ms=sequence,
            payload=receipt.model_dump(mode="json"),
        ),)
    return SimpleNamespace(ledger_id="task-1", sequence=sequence, generation=generation,
                           transaction_sha256=digest or f"{sequence:064x}", events=events)


def test_command_receipt_index_decodes_only_new_receipts(monkeypatch):
    from core.yichen_llm_workbench.v2 import lifecycle

    controller, _cells = _receipt_index_controller()
    transactions = (_receipt_transaction(1), _receipt_transaction(2, "command-a"))
    decode_calls = []
    decode = lifecycle.projection_event_value

    def counted(model, event):
        decode_calls.append(1)
        return decode(model, event)

    monkeypatch.setattr(lifecycle, "projection_event_value", counted)
    original = controller._command_receipt_in(transactions, command_id="command-a")
    for _ in range(20):
        assert controller._command_receipt_in(transactions, command_id="command-a") is original
        assert controller._command_receipt_in(transactions, command_id="missing") is None
    assert len(decode_calls) == 1
    transactions += (_receipt_transaction(3),)
    assert controller._command_receipt_in(transactions, command_id="command-a") is original
    assert len(decode_calls) == 1
    transactions += (_receipt_transaction(4, "command-b"),)
    assert controller._command_receipt_in(transactions, command_id="command-b")[1].command_id == "command-b"
    assert len(decode_calls) == 2


@pytest.mark.parametrize("invalid", ("duplicate", "fence"))
def test_command_receipt_index_rejects_invalid_suffix(invalid):
    from core.yichen_llm_workbench.v2.lifecycle import LifecycleConflictError

    controller, _cells = _receipt_index_controller()
    transactions = (_receipt_transaction(1), _receipt_transaction(2, "command-a"))
    accepted = controller._command_receipt_in(transactions, command_id="command-a")
    bad = _receipt_transaction(3, "command-a" if invalid == "duplicate" else "command-b",
                               receipt_generation=2 if invalid == "fence" else 1)
    with pytest.raises(LifecycleConflictError):
        controller._command_receipt_in((*transactions, bad), command_id="command-b")
    assert controller._command_receipt_in(transactions, command_id="command-a") is accepted


def test_command_receipt_index_does_not_reuse_a_foreign_prefix():
    controller, cells = _receipt_index_controller()
    first = (_receipt_transaction(1), _receipt_transaction(2, "command-a"))
    controller._command_receipt_in(first, command_id="command-a")
    replaced = (_receipt_transaction(1),
                _receipt_transaction(2, "command-b", generation=2, digest="b" * 64))
    assert controller._command_receipt_in(replaced, command_id="command-a") is None
    assert controller._command_receipt_in(replaced, command_id="command-b")[1].resulting_generation == 2
    cells.clear()
    assert controller._command_receipt_in(first, command_id="command-b") is None
    assert controller._command_receipt_in(first, command_id="command-a")[1].command_id == "command-a"
