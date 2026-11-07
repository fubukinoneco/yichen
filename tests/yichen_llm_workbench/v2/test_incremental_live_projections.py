from concurrent.futures import ThreadPoolExecutor
import threading

import pytest

import core.yichen_llm_workbench.v2.lifecycle as lifecycle_module
import core.yichen_llm_workbench.v2.planning as planning_module
from core.yichen_llm_workbench.v2.contracts import WorkbenchV2Contract, canonical_sha256
from core.yichen_llm_workbench.v2.lifecycle import DomainEventView, LifecycleController
from core.yichen_llm_workbench.v2.planning import (
    B05CorruptionError, B05EventBasis, B05EventCodec, B05FoldState,
    DecodedB05Event,
)
from core.yichen_llm_workbench.v2.store import LedgerEvent, LedgerTransaction, TASK_SNAPSHOT_EVENT
from core.yichen_llm_workbench.v2.store.store import TaskExecutionStore, _LiveProjectionValue


class MemoryStore:
    _project_live_value = TaskExecutionStore._project_live_value

    def __init__(self):
        self.values = {}

    def _cached_live_value(self, execution, namespace, key, builder, **options):
        address = (execution, namespace, key)
        if address not in self.values:
            if options.get("replace_namespace"):
                self.values = {
                    item: value for item, value in self.values.items()
                    if item[:2] != address[:2]
                }
            self.values[address] = builder()
        return self.values[address]

    def _read_scope_domain_event_view(self, *_args):
        return None

    def _cache_read_scope_domain_event_view(self, *_args):
        pass

    def _read_scope_b05_fold_state(self, *_args, **_kwargs):
        return None

    def _cache_read_scope_b05_fold_state(self, *_args, **_kwargs):
        pass


class Body(WorkbenchV2Contract):
    number: int


def controller():
    owner = object.__new__(LifecycleController)
    owner.task_store = MemoryStore()
    return owner


def domain(owner, transactions):
    return owner._domain_event_view_from_transactions(
        "task-1", transactions, event_types=None,
    )


def history(*, foreign_event_type=TASK_SNAPSHOT_EVENT):
    owner = controller()
    codec = B05EventCodec({"b05.test": Body})
    transactions = []
    state = B05FoldState(execution_id="task-1")
    for sequence in range(1, 5):
        if sequence % 2 == 0:
            fact = codec.make_fact(
                event_type="b05.test", body=Body(number=sequence),
                command_id=f"command-{sequence}", command_payload_sha256="a" * 64,
                basis=B05EventBasis(
                    execution_id="task-1", previous_head_sequence=sequence - 1,
                    previous_head_transaction_sha256=transactions[-1].transaction_sha256,
                    generation=1, main_agent_owner_sha256="b" * 64,
                    session_id="session-1", lease_id="lease-1", lease_owner_ref="worker-1",
                ), previous_state=state,
            )
            event_type, payload = fact.event_type, fact.model_dump(mode="json")["payload"]
        else:
            event_type, payload = foreign_event_type, {"test": sequence}
        event = LedgerEvent.create(
            event_id=f"event-{sequence}", event_type=event_type,
            task_execution_id="task-1", payload=payload, occurred_at_unix_ms=sequence,
        )
        transactions.append(LedgerTransaction.create(
            ledger_id="task-1", ledger_kind="task", sequence=sequence,
            previous_transaction_sha256=(transactions[-1].transaction_sha256 if transactions else None),
            generation=1, idempotency_key=f"key-{sequence}",
            idempotency_payload_sha256=canonical_sha256([event.model_dump(mode="json")]),
            events=(event,), committed_at_unix_ms=sequence,
        ))
        if sequence % 2 == 0:
            state = codec.fold(owner._domain_event_view_from_transactions(
                "task-1",
                tuple(transactions),
                event_types=codec.event_types,
            ))
    return tuple(transactions), codec


def test_domain_append_shares_accepted_payload_and_protected_write_keeps_events(monkeypatch):
    transactions, _codec = history()
    owner = controller()
    monkeypatch.setattr(lifecycle_module, "canonical_json_bytes", lambda *_: pytest.fail("internal payload round-trip"))
    first = domain(owner, transactions[:2])
    assert first.events[0].payload is transactions[1].events[0].payload
    heartbeat = domain(owner, transactions[:3])
    assert heartbeat.head_sequence == 3
    assert heartbeat.events[0] is first.events[0]
    latest = domain(owner, transactions)
    assert latest.events[0] is first.events[0]
    assert latest.events[1].payload is transactions[3].events[0].payload
    assert len(domain(owner, transactions[:2]).events) == 1
    assert domain(owner, transactions) is latest


def test_b05_only_decodes_new_events_and_matches_cold_fold(monkeypatch):
    transactions, codec = history()
    owner = controller()
    decoded = []
    original = codec.decode_record

    def decode(record, **kwargs):
        decoded.append(record.event_id)
        return original(record, **kwargs)

    monkeypatch.setattr(codec, "decode_record", decode)
    first = codec.fold_read_stream(owner, domain(owner, transactions[:2]))
    unchanged = codec.fold_read_stream(owner, domain(owner, transactions[:3]))
    assert unchanged is first
    latest_stream = domain(owner, transactions)
    latest = codec.fold_read_stream(owner, latest_stream)
    assert decoded == ["event-2", "event-4"]
    assert latest.decoded_events[0] is first.decoded_events[0]
    assert first.aggregate_revision == 1
    assert latest == codec.fold(latest_stream)


@pytest.mark.parametrize("first_scope", ("filtered", "unfiltered"))
def test_b05_cache_shares_filtered_and_unfiltered_streams_by_b05_prefix(
    monkeypatch,
    first_scope,
):
    transactions, codec = history(foreign_event_type="test.heartbeat")
    owner = controller()
    decoded = []
    original = codec.decode_record

    def decode(record, **kwargs):
        decoded.append(record.event_id)
        return original(record, **kwargs)

    monkeypatch.setattr(codec, "decode_record", decode)

    def stream(count, scope):
        return owner._domain_event_view_from_transactions(
            "task-1",
            transactions[:count],
            event_types=(codec.event_types if scope == "filtered" else None),
        )

    other_scope = "unfiltered" if first_scope == "filtered" else "filtered"
    first = codec.fold_read_stream(owner, stream(2, first_scope))
    shared = codec.fold_read_stream(owner, stream(2, other_scope))
    non_b05_head = codec.fold_read_stream(owner, stream(3, other_scope))
    latest = codec.fold_read_stream(owner, stream(4, first_scope))

    assert shared is first
    assert non_b05_head is first
    assert decoded == ["event-2", "event-4"]
    assert latest.aggregate_revision == 2


def test_valid_b05_decode_constructs_wrapper_after_strict_inner_validation(
    monkeypatch,
):
    transactions, codec = history()
    record = domain(controller(), transactions[:2]).events[0]
    body_payload = record.payload["body"]
    body_digest_calls = []
    original_hash = planning_module.canonical_sha256

    def observed_hash(value):
        if value == body_payload:
            body_digest_calls.append(value)
        return original_hash(value)

    def reject_redundant_init(*_args, **_kwargs):
        pytest.fail("DecodedB05Event wrapper revalidated an already-checked envelope")

    monkeypatch.setattr(planning_module, "canonical_sha256", observed_hash)
    monkeypatch.setattr(DecodedB05Event, "__init__", reject_redundant_init)
    decoded = codec.decode_record(record)

    assert len(body_digest_calls) == 1
    assert decoded.record is record
    assert decoded.envelope.event_type == record.event_type
    assert type(decoded.body) is Body


def test_b05_new_external_corruption_is_not_hidden_by_incremental_state():
    transactions, codec = history()
    owner = controller()
    codec.fold_read_stream(owner, domain(owner, transactions[:2]))
    current = domain(owner, transactions)
    broken = current.events[-1].model_copy(update={"payload_sha256": "0" * 64})
    stream = DomainEventView(
        execution_id=current.execution_id, head_sequence=current.head_sequence,
        head_transaction_sha256=current.head_transaction_sha256, generation=current.generation,
        events=(*current.events[:-1], broken),
    )
    with pytest.raises(B05CorruptionError, match="payload digest"):
        codec.fold_read_stream(owner, stream)


def test_projection_racing_old_snapshot_cannot_overwrite_current():
    cell = _LiveProjectionValue()
    entered, finish = threading.Event(), threading.Event()

    def slow(previous):
        assert previous is None
        entered.set()
        assert finish.wait(5)
        return ("old",)

    with ThreadPoolExecutor(max_workers=1) as pool:
        old = pool.submit(cell.project, sequence=1, head="a", builder=slow)
        assert entered.wait(5)
        assert cell.project(sequence=2, head="b", builder=lambda _: ("new",)) == ("new",)
        finish.set()
        assert old.result(timeout=5) == ("old",)
    assert cell.project(sequence=2, head="b", builder=lambda _: pytest.fail("rebuilt current")) == ("new",)
    assert cell.project(sequence=1, head="a", builder=lambda previous: (previous,)) == (None,)


def test_projection_same_sequence_different_head_does_not_share_state():
    cell = _LiveProjectionValue()
    assert cell.project(sequence=1, head="a", builder=lambda _: "accepted") == "accepted"
    assert cell.project(sequence=1, head="b", builder=lambda previous: previous) is None
    assert cell.project(sequence=1, head="a", builder=lambda _: pytest.fail("changed current")) == "accepted"


def test_projection_exception_does_not_publish_partial_state():
    cell = _LiveProjectionValue()
    original = (1,)
    cell.project(sequence=1, head="a", builder=lambda _: original)

    def fail(previous):
        assert previous is original
        raise ValueError("new fact rejected")

    with pytest.raises(ValueError, match="rejected"):
        cell.project(sequence=2, head="b", builder=fail)
    assert cell.project(sequence=1, head="a", builder=lambda _: None) is original
