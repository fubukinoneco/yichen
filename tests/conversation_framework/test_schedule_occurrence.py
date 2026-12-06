"""Durable CONTROL occurrence tests; no model execution or authorization grants."""

from concurrent.futures import ThreadPoolExecutor
from threading import Barrier

import pytest

import core.conversation_framework.schedule_store as store_module
from core.conversation_framework.contracts import FrameworkError
from core.conversation_framework.schedule_contracts import (
    OccurrenceRecord, OwnerKey, ScheduleDefinition, ScheduleRecord,
    occurrence_id_for,
)
from core.conversation_framework import schedule_owner
from core.conversation_framework.schedule_archive import _chunk
from core.conversation_framework.schedule_owner import ScheduleOwner
from core.conversation_framework.schedule_store import ScheduleStateStore

OWNER = OwnerKey(subject_id="subject", workspace_id="workspace")
OTHER = OwnerKey(subject_id="other", workspace_id="workspace")
OTHER_WORKSPACE = OwnerKey(subject_id="subject", workspace_id="other")
MAX_MS = 253402300799999


def definition(**updates):
    return ScheduleDefinition.model_validate({
        "title": "Scheduled", "prompt": "metadata only",
        "target": {"kind": "new_conversation"},
        "timing": {"kind": "interval", "start_unix_ms": 0, "interval_seconds": 60},
        **updates,
    })


def must_not_commit(*args, **kwargs):
    pytest.fail("denial, rejection or terminal replay must not commit")


@pytest.fixture
def control(tmp_path):
    store = ScheduleStateStore(tmp_path)
    clock = [0]
    identifiers = iter(f"{number:032x}" for number in range(1, 257))
    api = ScheduleOwner(
        store, now_ms=lambda: clock[0], new_id=lambda: next(identifiers),
    )
    try:
        yield api, store, clock
    finally:
        store.close()


def retain(store, count, *, unresolved=False):
    """Seed retained history, including an optional removed unresolved schedule."""
    state = store.snapshot()
    assert not state.occurrences
    schedule = ScheduleRecord(
        schedule_id="f" * 32, owner=OTHER, revision=1,
        definition=definition(), next_due_unix_ms=0,
        created_at_unix_ms=0, updated_at_unix_ms=0,
    )
    for number in range(count):
        snapshot = schedule
        outcome = "completed"
        if unresolved and number == count - 1:
            snapshot = ScheduleRecord.model_validate({
                **schedule.model_dump(mode="python"), "schedule_id": "e" * 32,
            })
            outcome = "unknown"
        due = number * 60000
        item = OccurrenceRecord(
            occurrence_id=occurrence_id_for(snapshot, due), schedule=snapshot,
            due_unix_ms=due, claimed_at_unix_ms=due, updated_at_unix_ms=due,
            outcome=outcome, receipt={"retained": number},
        )
        state.occurrences[item.occurrence_id] = item
    store.commit(state.generation, state)


def test_claim_is_durable_detached_and_advances_without_revising(control):
    api, store, _ = control
    created = api.create(OWNER, "create", definition())
    original = api.inspect(OWNER, created.schedule_id)
    before = store.snapshot()
    claims = api.claim_due(OWNER, 0)
    assert len(claims) == 1
    item = claims[0]
    oid = item.occurrence_id
    assert oid == occurrence_id_for(original, 0)
    assert item.schedule == original
    assert (item.due_unix_ms, item.claimed_at_unix_ms, item.updated_at_unix_ms) == (0, 0, 0)
    assert (item.outcome, item.receipt) == ("claimed", {})
    persisted = store.snapshot()
    assert persisted.generation == before.generation + 1
    assert persisted.occurrences[oid] == item
    current = api.inspect(OWNER, created.schedule_id)
    assert (current.revision, current.next_due_unix_ms) == (1, 60000)
    assert persisted.operations == before.operations
    assert api.current_claim_denial(OWNER, oid) is None

    item.schedule.definition.prompt = "caller mutation"
    item.schedule.owner.subject_id = "caller"
    item.receipt["caller"] = {"changed": True}
    assert store.snapshot() == persisted
    assert api.create(OWNER, "create", definition()) == created
    assert api.claim_due(OWNER, 0) == []
    assert api.claim_due(OWNER, 60000) == []
    assert store.snapshot() == persisted


@pytest.mark.parametrize(("policy", "now", "expected"), [
    (None, 1, None),
    ("skip", 119999, None),
    ("skip", 120000, 120000),
    ("latest", 0, 0),
    ("latest", 119999, 60000),
    ("latest", 120000, 120000),
    ("latest", 120001, 120000),
])
def test_missed_policy_and_missing_policy_default(control, policy, now, expected):
    api, store, _ = control
    options = {} if policy is None else {"missed_policy": policy}
    configured = definition(**options)
    if policy is None:
        assert configured.missed_policy == "skip"
    created = api.create(OWNER, "create", configured)
    original = api.inspect(OWNER, created.schedule_id)
    claims = api.claim_due(OWNER, now)
    assert [item.due_unix_ms for item in claims] == ([] if expected is None else [expected])
    current = api.inspect(OWNER, created.schedule_id)
    assert current.next_due_unix_ms == (now // 60000 + 1) * 60000
    assert current.next_due_unix_ms > now
    assert (current.revision, current.updated_at_unix_ms) == (1, now)
    if claims:
        assert claims[0].schedule == original
        assert claims[0].claimed_at_unix_ms == now
    else:
        # Skips persist a cursor, not an unbounded collection of missed rows.
        assert store.snapshot().occurrences == {}
    settled = store.snapshot()
    assert api.claim_due(OWNER, now) == []
    assert store.snapshot() == settled


@pytest.mark.parametrize(("policy", "at", "now", "expected"), [
    ("skip", 10, 10, 10),
    ("skip", 10, 11, None),
    ("latest", 10, 11, 10),
    ("skip", MAX_MS, MAX_MS, MAX_MS),
])
def test_once_future_and_exhaustion(control, policy, at, now, expected):
    api, store, _ = control
    created = api.create(OWNER, "create", definition(
        timing={"kind": "once", "at_unix_ms": at}, missed_policy=policy,
    ))
    before = store.snapshot()
    assert api.claim_due(OWNER, at - 1) == []
    assert store.snapshot() == before
    claims = api.claim_due(OWNER, now)
    assert [item.due_unix_ms for item in claims] == ([] if expected is None else [expected])
    assert api.inspect(OWNER, created.schedule_id).next_due_unix_ms is None
    settled = store.snapshot()
    assert api.claim_due(OWNER, now) == []
    assert store.snapshot() == settled


def test_limit_and_deterministic_selection(control):
    api, store, _ = control
    ids = [api.create(OWNER, str(number), definition()).schedule_id for number in range(3)]
    selected = []
    for _ in ids:
        claims = api.claim_due(OWNER, 0, limit=1)
        assert len(claims) == 1
        selected.append(claims[0].schedule.schedule_id)
    assert selected == sorted(ids)
    assert len(store.snapshot().occurrences) == 3
    assert api.claim_due(OWNER, 0, limit=128) == []


@pytest.mark.parametrize("limit", [True, False, 0, -1, 129, 1.0, "1", None])
def test_invalid_limits_do_not_write(control, limit):
    api, store, _ = control
    api.create(OWNER, "create", definition())
    before = store.snapshot()
    with pytest.raises(ValueError):
        api.claim_due(OWNER, 0, limit=limit)
    assert store.snapshot() == before


def test_outcome_cas_and_unresolved_transition_rules(control):
    api, store, _ = control
    api.create(OWNER, "create", definition())
    item = api.claim_due(OWNER, 0)[0]
    oid = item.occurrence_id
    before = store.snapshot()
    with pytest.raises(FrameworkError, match="schedule_occurrence_conflict"):
        api.record_outcome(OWNER, oid, "accepted", "completed", {}, 0)
    assert store.snapshot() == before
    accepted = api.record_outcome(
        OWNER, oid, "claimed", "accepted", {"phase": "accepted"}, 1,
    )
    assert accepted.outcome == "accepted"
    assert api.current_claim_denial(OWNER, oid) == "schedule_claim_denied"
    before = store.snapshot()
    for invalid in ("claimed", "accepted", "rejected", "missed"):
        with pytest.raises(FrameworkError, match="schedule_occurrence_conflict"):
            api.record_outcome(OWNER, oid, "accepted", invalid, {}, 2)
    assert store.snapshot() == before
    unknown = api.record_outcome(
        OWNER, oid, "accepted", "unknown", {"phase": "indeterminate"}, 2,
    )
    assert unknown.outcome == "unknown"
    before = store.snapshot()
    for invalid in ("claimed", "accepted", "unknown"):
        with pytest.raises(FrameworkError, match="schedule_occurrence_conflict"):
            api.record_outcome(OWNER, oid, "unknown", invalid, {}, 3)
    assert store.snapshot() == before
    completed = api.record_outcome(
        OWNER, oid, "unknown", "completed", {"observed": "complete"}, 3,
    )
    assert completed.outcome == "completed"
    assert completed.schedule == item.schedule
    assert store.snapshot().operations == before.operations


@pytest.mark.parametrize("terminal", ["rejected", "completed", "failed", "cancelled", "missed"])
def test_terminal_replay_is_exact_immutable_and_detached(control, monkeypatch, terminal):
    api, store, _ = control
    api.create(OWNER, "create", definition())
    item = api.claim_due(OWNER, 0)[0]
    oid = item.occurrence_id
    source = {"b": [1], "a": {"value": 1}}
    result = api.record_outcome(OWNER, oid, "claimed", terminal, source, 1)
    before = store.snapshot()
    source["b"].append(2)
    result.receipt["a"]["value"] = "caller mutation"
    result.schedule.definition.prompt = "caller mutation"
    assert store.snapshot() == before
    exact = {"a": {"value": 1}, "b": [1]}
    with monkeypatch.context() as patch:
        patch.setattr(store, "commit", must_not_commit)
        replay = api.record_outcome(OWNER, oid, "claimed", terminal, exact, 0)
        assert replay == before.occurrences[oid]
        assert replay.updated_at_unix_ms == 1
        other_terminal = "failed" if terminal != "failed" else "completed"
        for outcome, receipt in (
            ("claimed", exact),
            (other_terminal, exact),
            (terminal, {"a": {"value": True}, "b": [1]}),
            (terminal, {"different": True}),
        ):
            with pytest.raises(FrameworkError, match="schedule_occurrence_conflict"):
                api.record_outcome(OWNER, oid, terminal, outcome, receipt, 2)
    assert store.snapshot() == before
    assert api.current_claim_denial(OWNER, oid) == "schedule_claim_denied"


def test_concurrent_claims_on_one_owner_return_only_one_claim(control):
    api, store, _ = control
    api.create(OWNER, "create", definition())
    before = store.snapshot()
    start = Barrier(2)

    def claim(_):
        start.wait(timeout=10)
        return api.claim_due(OWNER, 0)

    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(claim, range(2)))
    assert sorted(len(result) for result in results) == [0, 1]
    assert len(store.snapshot().occurrences) == 1
    assert store.snapshot().generation == before.generation + 1


def test_multiple_owner_instances_use_generation_without_retry(control, monkeypatch):
    api, store, _ = control
    api.create(OWNER, "create", definition())
    second = ScheduleOwner(store, now_ms=lambda: 0)
    before = store.snapshot()
    real_snapshot = store.snapshot
    rendezvous = Barrier(2)

    def synchronized_snapshot():
        value = real_snapshot()
        rendezvous.wait(timeout=10)
        return value

    def claim(worker):
        try:
            return worker.claim_due(OWNER, 0)
        except FrameworkError as error:
            return str(error)

    with monkeypatch.context() as patch:
        patch.setattr(store, "snapshot", synchronized_snapshot)
        with ThreadPoolExecutor(max_workers=2) as pool:
            results = list(pool.map(claim, (api, second)))
    successes = [result for result in results if isinstance(result, list)]
    errors = [result for result in results if isinstance(result, str)]
    assert len(successes) == len(errors) == 1
    assert len(successes[0]) == 1
    assert "schedule_generation_conflict" in errors[0]
    assert len(store.snapshot().occurrences) == 1
    assert store.snapshot().generation == before.generation + 1


@pytest.mark.parametrize("identical", [False, True])
def test_concurrent_outcome_cas_or_identical_terminal_replay(control, identical):
    api, store, _ = control
    api.create(OWNER, "create", definition())
    oid = api.claim_due(OWNER, 0)[0].occurrence_id
    before = store.snapshot()
    start = Barrier(2)

    def record(number):
        start.wait(timeout=10)
        try:
            return api.record_outcome(
                OWNER, oid, "claimed", "completed",
                {"winner": 0 if identical else number}, 1,
            )
        except FrameworkError as error:
            return str(error)

    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(record, range(2)))
    records = [result for result in results if isinstance(result, OccurrenceRecord)]
    errors = [result for result in results if isinstance(result, str)]
    assert len(records) == (2 if identical else 1)
    assert len(errors) == (0 if identical else 1)
    assert all("schedule_occurrence_conflict" in error for error in errors)
    assert store.snapshot().generation == before.generation + 1
    if identical:
        assert records[0] == records[1]
        records[0].receipt["winner"] = "caller"
        assert records[1].receipt == {"winner": 0}


@pytest.mark.parametrize("outcome", ["claimed", "accepted", "unknown"])
def test_restart_never_reissues_unresolved_claims(control, tmp_path, outcome):
    api, store, _ = control
    configured = definition(missed_policy="latest")
    created = api.create(OWNER, "create", configured)
    first = api.claim_due(OWNER, 0)[0]
    if outcome != "claimed":
        api.record_outcome(
            OWNER, first.occurrence_id, "claimed", outcome, {"state": outcome}, 1,
        )
    before = store.snapshot()
    store.close()
    reopened = ScheduleStateStore(tmp_path)
    try:
        recovered = ScheduleOwner(reopened, now_ms=lambda: 60000)
        assert recovered.claim_due(OWNER, 60000) == []
        assert reopened.snapshot() == before
        assert recovered.create(OWNER, "create", configured) == created
        recovered.record_outcome(
            OWNER, first.occurrence_id, outcome, "completed",
            {"reconciled": True}, 60000,
        )
        next_claim = recovered.claim_due(OWNER, 60000)
        assert [item.due_unix_ms for item in next_claim] == [60000]
        assert next_claim[0].occurrence_id != first.occurrence_id
        state = reopened.snapshot()
        assert len(state.occurrences) == 2
        assert state.occurrences[first.occurrence_id].schedule == first.schedule
        assert state.operations == before.operations
    finally:
        reopened.close()


@pytest.mark.parametrize("change", ["pause", "remove", "revise"])
def test_pending_claim_preflight_denies_edits_and_preserves_history(control, change):
    api, store, clock = control
    created = api.create(OWNER, "create", definition(missed_policy="latest"))
    sid = created.schedule_id
    first = api.claim_due(OWNER, 0)[0]
    before = store.snapshot()
    clock[0] = 1
    if change == "pause":
        api.set_enabled(OWNER, "pause", sid, 1, False)
    elif change == "remove":
        api.remove(OWNER, "remove", sid, 1)
    else:
        api.update(OWNER, "revise", sid, 1, definition(
            missed_policy="latest", prompt="new definition",
        ))
    assert api.current_claim_denial(OWNER, first.occurrence_id) == "schedule_claim_denied"
    assert store.snapshot().occurrences[first.occurrence_id] == first
    assert api.claim_due(OWNER, 60000) == []
    cancelled = api.record_outcome(
        OWNER, first.occurrence_id, "claimed", "cancelled",
        {"reason": "preflight denied"}, 60000,
    )
    if change == "pause":
        assert api.claim_due(OWNER, 60000) == []
        clock[0] = 60000
        api.set_enabled(OWNER, "resume", sid, 2, True)
    claims = api.claim_due(OWNER, 60000)
    if change == "remove":
        assert claims == []
    else:
        assert len(claims) == 1
        assert claims[0].schedule.revision == (3 if change == "pause" else 2)
        assert claims[0].due_unix_ms == 60000
        assert api.current_claim_denial(OWNER, claims[0].occurrence_id) is None
        if change == "revise":
            assert claims[0].schedule.definition.prompt == "new definition"
    state = store.snapshot()
    assert state.occurrences[first.occurrence_id] == cancelled
    assert cancelled.schedule == first.schedule
    assert all(state.operations[key] == value for key, value in before.operations.items())


@pytest.mark.parametrize("outcome", ["claimed", "accepted", "unknown"])
def test_unresolved_blocks_even_a_new_revision_with_reset_due(control, outcome):
    api, store, clock = control
    created = api.create(OWNER, "create", definition(missed_policy="latest"))
    first = api.claim_due(OWNER, 0)[0]
    if outcome != "claimed":
        api.record_outcome(
            OWNER, first.occurrence_id, "claimed", outcome, {"state": outcome}, 1,
        )
    historical = store.snapshot().occurrences[first.occurrence_id]
    clock[0] = 60000
    changed = api.update(OWNER, "revise", created.schedule_id, 1, definition(
        prompt="revised task", missed_policy="latest",
        timing={"kind": "interval", "start_unix_ms": 60000, "interval_seconds": 60},
    ))
    assert (changed.revision, changed.next_due_unix_ms) == (2, 60000)
    before = store.snapshot()
    assert api.claim_due(OWNER, 60000) == []
    assert store.snapshot() == before
    assert before.occurrences[first.occurrence_id] == historical
    api.record_outcome(
        OWNER, first.occurrence_id, outcome, "cancelled", {"reconciled": True}, 60000,
    )
    second = api.claim_due(OWNER, 60000)[0]
    assert (second.schedule.revision, second.due_unix_ms) == (2, 60000)
    assert second.schedule.definition.prompt == "revised task"
    assert second.occurrence_id != first.occurrence_id


def test_disabled_and_removed_schedules_without_claims_are_not_candidates(control):
    api, store, _ = control
    paused = api.create(OWNER, "paused", definition())
    removed = api.create(OWNER, "removed", definition())
    api.set_enabled(OWNER, "pause", paused.schedule_id, 1, False)
    api.remove(OWNER, "remove", removed.schedule_id, 1)
    before = store.snapshot()
    assert api.claim_due(OWNER, 60000) == []
    assert store.snapshot() == before
    assert before.occurrences == {}


@pytest.mark.parametrize("stranger", [OTHER, OTHER_WORKSPACE])
def test_occurrences_do_not_leak_to_another_owner(control, monkeypatch, stranger):
    api, store, _ = control
    own = api.create(OWNER, "same", definition())
    foreign = api.create(stranger, "same", definition())
    claims = api.claim_due(OWNER, 0)
    assert [item.schedule.schedule_id for item in claims] == [own.schedule_id]
    oid = claims[0].occurrence_id
    before = store.snapshot()
    with monkeypatch.context() as patch:
        patch.setattr(store, "commit", must_not_commit)
        for key in (oid, "a" * 32):
            assert api.current_claim_denial(stranger, key) == "schedule_claim_denied"
            with pytest.raises(FrameworkError, match="schedule_occurrence_not_found"):
                api.record_outcome(stranger, key, "claimed", "completed", {}, 0)
    assert store.snapshot() == before
    foreign_claims = api.claim_due(stranger, 0)
    assert [item.schedule.schedule_id for item in foreign_claims] == [foreign.schedule_id]
    assert store.snapshot().occurrences[oid] == before.occurrences[oid]


@pytest.mark.parametrize("now", [True, False, -1, MAX_MS + 1, 0.5, "0", None])
def test_explicit_clock_validation_does_not_write(control, now):
    api, store, _ = control
    api.create(OWNER, "create", definition())
    oid = api.claim_due(OWNER, 0)[0].occurrence_id
    before = store.snapshot()
    with pytest.raises(ValueError):
        api.claim_due(OWNER, now)
    with pytest.raises(ValueError):
        api.claim_due(OWNER, now, active_window_start_ms=0)
    with pytest.raises(ValueError):
        api.record_outcome(OWNER, oid, "claimed", "completed", {}, now)
    assert store.snapshot() == before


def test_clock_regression_checks_current_and_unresolved_metadata(control):
    api, store, clock = control
    clock[0] = 10
    created = api.create(OWNER, "create", definition())
    with pytest.raises(FrameworkError, match="schedule_clock_regressed"):
        api.claim_due(OWNER, 9)
    item = api.claim_due(OWNER, 60000)[0]
    with pytest.raises(FrameworkError, match="schedule_clock_regressed"):
        api.record_outcome(OWNER, item.occurrence_id, "claimed", "completed", {}, 59999)
    api.record_outcome(OWNER, item.occurrence_id, "claimed", "accepted", {}, 60001)
    with pytest.raises(FrameworkError, match="schedule_clock_regressed"):
        api.claim_due(OWNER, 60000)
    clock[0] = 70000
    api.update(OWNER, "revise", created.schedule_id, 1, definition(prompt="revised"))
    before = store.snapshot()
    with pytest.raises(FrameworkError, match="schedule_clock_regressed"):
        api.record_outcome(OWNER, item.occurrence_id, "accepted", "completed", {}, 69999)
    assert store.snapshot() == before
    api.record_outcome(OWNER, item.occurrence_id, "accepted", "completed", {}, 70000)


@pytest.mark.parametrize("receipt", [{"value": "x" * 8192}, {"value": float("nan")}])
def test_invalid_or_oversized_receipt_is_not_persisted(control, receipt):
    api, store, _ = control
    api.create(OWNER, "create", definition())
    oid = api.claim_due(OWNER, 0)[0].occurrence_id
    before = store.snapshot()
    with pytest.raises(ValueError):
        api.record_outcome(OWNER, oid, "claimed", "completed", receipt, 1)
    assert store.snapshot() == before


@pytest.mark.parametrize("persisted", [False, True])
def test_unknown_claim_commit_stops_until_reopen_without_retry(
    control, tmp_path, monkeypatch, persisted,
):
    api, store, _ = control
    created = api.create(OWNER, "create", definition(missed_policy="latest"))
    original = api.inspect(OWNER, created.schedule_id)
    oid = occurrence_id_for(original, 0)
    real_write = store_module._atomic_write_bytes
    attempts = []

    def uncertain_write(*args, **kwargs):
        attempts.append(True)
        if persisted:
            real_write(*args, **kwargs)
        raise OSError("simulated lost commit acknowledgement")

    with monkeypatch.context() as patch:
        patch.setattr(store_module, "_atomic_write_bytes", uncertain_write)
        with pytest.raises(FrameworkError, match="storage_result_unknown"):
            api.claim_due(OWNER, 0)
        with pytest.raises(FrameworkError, match="storage_result_unknown"):
            api.claim_due(OWNER, 0)
        with pytest.raises(FrameworkError, match="storage_result_unknown"):
            api.current_claim_denial(OWNER, oid)
        assert len(attempts) == 1
    store.close()
    reopened = ScheduleStateStore(tmp_path)
    try:
        recovered = ScheduleOwner(reopened, now_ms=lambda: 60000)
        state = reopened.snapshot()
        if persisted:
            assert state.occurrences[oid].outcome == "claimed"
            assert state.occurrences[oid].schedule == original
            assert state.schedules[created.schedule_id].next_due_unix_ms == 60000
            assert recovered.claim_due(OWNER, 60000) == []
            assert reopened.snapshot() == state
        else:
            # No intent reached disk, and no claim was returned for dispatch.
            assert state.occurrences == {}
            claims = recovered.claim_due(OWNER, 0)
            assert [item.occurrence_id for item in claims] == [oid]
    finally:
        reopened.close()


@pytest.mark.parametrize("persisted", [False, True])
def test_unknown_outcome_commit_reconciles_metadata_not_effects(
    control, tmp_path, monkeypatch, persisted,
):
    api, store, _ = control
    api.create(OWNER, "create", definition(missed_policy="latest"))
    first = api.claim_due(OWNER, 0)[0]
    operations = store.snapshot().operations
    real_write = store_module._atomic_write_bytes
    attempts = []
    receipt = {"observed": "complete"}

    def uncertain_write(*args, **kwargs):
        attempts.append(True)
        if persisted:
            real_write(*args, **kwargs)
        raise OSError("simulated lost outcome acknowledgement")

    with monkeypatch.context() as patch:
        patch.setattr(store_module, "_atomic_write_bytes", uncertain_write)
        with pytest.raises(FrameworkError, match="storage_result_unknown"):
            api.record_outcome(
                OWNER, first.occurrence_id, "claimed", "completed", receipt, 1,
            )
        assert len(attempts) == 1
    store.close()
    reopened = ScheduleStateStore(tmp_path)
    try:
        recovered = ScheduleOwner(reopened, now_ms=lambda: 60000)
        if persisted:
            with monkeypatch.context() as patch:
                patch.setattr(reopened, "commit", must_not_commit)
                result = recovered.record_outcome(
                    OWNER, first.occurrence_id, "claimed", "completed", receipt, 0,
                )
                assert result.updated_at_unix_ms == 1
        else:
            before = reopened.snapshot()
            assert recovered.claim_due(OWNER, 60000) == []
            assert reopened.snapshot() == before
            result = recovered.record_outcome(
                OWNER, first.occurrence_id, "claimed", "completed", receipt, 60000,
            )
        assert result.outcome == "completed"
        assert result.schedule == first.schedule
        assert recovered.current_claim_denial(OWNER, first.occurrence_id) == "schedule_claim_denied"
        assert reopened.snapshot().operations == operations
    finally:
        reopened.close()


def test_full_hot_state_archives_only_settled_and_preserves_unknown(control):
    api, store, _ = control
    api.create(OWNER, "create", definition(missed_policy="latest"))
    retain(store, 1024, unresolved=True)
    before = store.snapshot()
    claimed, = api.claim_due(OWNER, 0)
    assert len(before.occurrences) == 1024
    unknown = next(item for item in before.occurrences.values() if item.outcome == "unknown")
    after = store.snapshot()
    assert after.occurrences[unknown.occurrence_id] == unknown
    assert after.occurrences[claimed.occurrence_id] == claimed
    removed = set(before.occurrences).difference(after.occurrences)
    assert removed
    assert all(api._occurrence(OTHER, key) == before.occurrences[key] for key in removed)


def test_archive_preserves_a_live_plan_latest_receipt_when_possible(control, monkeypatch):
    api, store, clock = control
    monkeypatch.setattr(schedule_owner, "_MAX_OCCURRENCES", 2)

    def settle(key, title):
        saved = api.create(key, title, definition(timing={"kind": "once", "at_unix_ms": clock[0]}))
        item, = api.claim_due(key, clock[0])
        return saved, api.record_outcome(key, item.occurrence_id, "claimed", "completed", {}, clock[0])

    saved, older = settle(OWNER, "live")
    clock[0] += 1
    removed, orphan = settle(OTHER, "removed")
    api.remove(OTHER, "remove", removed.schedule_id, removed.revision)
    clock[0] += 1
    _, new = settle(OWNER, "new")
    state = store.snapshot()
    assert state.occurrences == {older.occurrence_id: older, new.occurrence_id: new}
    assert schedule_owner.latest_occurrences(state)[saved.schedule_id] == older
    assert store.archived(OTHER, orphan.occurrence_id) == orphan


def test_hot_capacity_moves_original_receipts_and_never_caps_execution_lifetime(control):
    api, store, _ = control
    ids = [
        api.create(OWNER, str(number), definition(missed_policy="latest")).schedule_id
        for number in range(2)
    ]
    retain(store, 1023)
    before = store.snapshot()
    first, second = api.claim_due(OWNER, 0, limit=2)
    assert first.schedule.schedule_id == min(ids)
    assert second.schedule.schedule_id == max(ids)
    api.record_outcome(
        OWNER, first.occurrence_id, "claimed", "completed", {"keep": True}, 1,
    )
    full = store.snapshot()
    assert len(full.occurrences) < 1024
    assert api.claim_due(OWNER, 1, limit=1) == []
    assert store.snapshot() == full
    moved = before.occurrences.keys() - full.occurrences.keys()
    assert all(api._occurrence(OTHER, key) == before.occurrences[key] for key in moved)
    assert all(full.occurrences[key] == before.occurrences[key] for key in before.occurrences.keys() - moved)
    assert full.operations == before.operations


def test_skip_needs_no_occurrence_capacity_and_keeps_all_receipts(control):
    api, store, _ = control
    created = api.create(OWNER, "create", definition())
    retain(store, 1024, unresolved=True)
    before = store.snapshot()
    assert api.claim_due(OWNER, 1) == []
    after = store.snapshot()
    assert after.generation == before.generation + 1
    assert after.schedules[created.schedule_id].next_due_unix_ms == 60000
    assert after.occurrences == before.occurrences
    assert after.operations == before.operations


@pytest.mark.parametrize(("policy", "start", "now", "expected"), [
    ("skip", 0, 180001, 180000),
    ("skip", 60000, 60005, 60000),
    ("skip", 60001, 60005, None),
    ("skip", 60005, 60005, None),
    ("skip", 60000, 60000, 60000),
    ("latest", 0, 180001, 180000),
    ("latest", 60001, 60005, 60000),
    ("latest", 60005, 60005, 60000),
])
def test_active_window_policy_and_inclusive_bounds(
    control, policy, start, now, expected,
):
    api, store, _ = control
    created = api.create(OWNER, "create", definition(missed_policy=policy))
    original = api.inspect(OWNER, created.schedule_id)
    claims = api.claim_due(OWNER, now, active_window_start_ms=start)
    assert [item.due_unix_ms for item in claims] == ([] if expected is None else [expected])
    current = api.inspect(OWNER, created.schedule_id)
    assert current.next_due_unix_ms == (now // 60000 + 1) * 60000
    assert (current.revision, current.updated_at_unix_ms) == (1, now)
    assert len(store.snapshot().occurrences) == len(claims)
    if claims:
        assert claims[0].schedule == original
        assert claims[0].claimed_at_unix_ms == now


def test_skip_active_window_handles_jitter_and_repeated_polls(control, monkeypatch):
    api, store, _ = control
    api.create(OWNER, "create", definition())
    assert api.claim_due(OWNER, 59997) == []
    seen = []
    for start, now, expected in (
        (59997, 60007, 60000),
        (60007, 119993, None),
        (119993, 120011, 120000),
        (120011, 180003, 180000),
    ):
        claims = api.claim_due(OWNER, now, active_window_start_ms=start)
        assert [item.due_unix_ms for item in claims] == ([] if expected is None else [expected])
        for item in claims:
            seen.append(item.occurrence_id)
            api.record_outcome(
                OWNER, item.occurrence_id, "claimed", "completed", {}, now,
            )
        # Terminal outcomes ensure the cursor, not unresolved blocking, prevents duplicates.
        settled = store.snapshot()
        with monkeypatch.context() as patch:
            patch.setattr(store, "commit", must_not_commit)
            assert api.claim_due(OWNER, now, active_window_start_ms=start) == []
        assert store.snapshot() == settled
    assert len(seen) == len(set(seen)) == 3


def test_active_window_keeps_boundary_while_draining_limited_batches(control):
    api, store, clock = control
    assert api.claim_due(OWNER, 60000) == []
    clock[0] = 60000
    ids = [api.create(OWNER, str(number), definition()).schedule_id for number in range(3)]
    selected = []
    for now in (60000, 60007, 60014):
        claims = api.claim_due(
            OWNER, now, limit=1, active_window_start_ms=60000,
        )
        assert len(claims) == 1
        item = claims[0]
        assert item.due_unix_ms == 60000
        selected.append(item.schedule.schedule_id)
        api.record_outcome(
            OWNER, item.occurrence_id, "claimed", "completed", {}, now,
        )
    assert selected == sorted(ids)
    settled = store.snapshot()
    assert api.claim_due(
        OWNER, 60021, limit=1, active_window_start_ms=60000,
    ) == []
    assert store.snapshot() == settled


@pytest.mark.parametrize(("policy", "now", "expected"), [
    ("skip", 180001, None),
    ("skip", 180000, 180000),
    ("latest", 180001, 180000),
    ("latest", 180000, 180000),
])
def test_cold_restart_does_not_reuse_prior_poll_boundary(
    control, tmp_path, policy, now, expected,
):
    api, store, _ = control
    created = api.create(OWNER, "create", definition(missed_policy=policy))
    prior = api.claim_due(OWNER, 60000)[0]
    api.record_outcome(
        OWNER, prior.occurrence_id, "claimed", "completed", {}, 60000,
    )
    before = store.snapshot()
    store.close()
    reopened = ScheduleStateStore(tmp_path)
    try:
        recovered = ScheduleOwner(reopened, now_ms=lambda: now)
        claims = recovered.claim_due(OWNER, now)
        assert [item.due_unix_ms for item in claims] == ([] if expected is None else [expected])
        after = reopened.snapshot()
        assert after.generation == before.generation + 1
        assert after.schedules[created.schedule_id].next_due_unix_ms == 240000
        assert after.occurrences[prior.occurrence_id] == before.occurrences[prior.occurrence_id]
        assert len(after.occurrences) == len(before.occurrences) + len(claims)
        assert after.operations == before.operations
        assert recovered.claim_due(OWNER, now, active_window_start_ms=None) == []
        assert reopened.snapshot() == after
    finally:
        reopened.close()


@pytest.mark.parametrize("policy", ["skip", "latest"])
@pytest.mark.parametrize("start", [True, False, -1, MAX_MS + 1, 0.0, "0", 60001])
def test_invalid_active_windows_do_not_write(control, monkeypatch, policy, start):
    api, store, _ = control
    api.create(OWNER, "create", definition(missed_policy=policy))
    before = store.snapshot()
    with monkeypatch.context() as patch:
        patch.setattr(store, "commit", must_not_commit)
        with pytest.raises(ValueError):
            api.claim_due(OWNER, 60000, active_window_start_ms=start)
    assert store.snapshot() == before


@pytest.mark.parametrize("outcome", ["claimed", "accepted", "unknown"])
def test_active_window_preserves_unresolved_blocking_and_clock_checks(
    control, monkeypatch, outcome,
):
    api, store, _ = control
    api.create(OWNER, "create", definition())
    first = api.claim_due(OWNER, 60001, active_window_start_ms=60000)[0]
    if outcome != "claimed":
        api.record_outcome(
            OWNER, first.occurrence_id, "claimed", outcome, {}, 60002,
        )
    before = store.snapshot()
    regressed_now = 60000 if outcome == "claimed" else 60001
    with monkeypatch.context() as patch:
        patch.setattr(store, "commit", must_not_commit)
        with pytest.raises(FrameworkError, match="schedule_clock_regressed"):
            api.claim_due(OWNER, regressed_now, active_window_start_ms=60000)
        assert api.claim_due(OWNER, 120001, active_window_start_ms=60001) == []
    assert store.snapshot() == before


@pytest.mark.parametrize("stranger", [OTHER, OTHER_WORKSPACE])
def test_active_windows_and_clocks_are_isolated_by_owner(control, stranger):
    api, store, _ = control
    own = api.create(OWNER, "same", definition())
    foreign = api.create(stranger, "same", definition())
    initial = store.snapshot()
    own_claims = api.claim_due(OWNER, 180005, active_window_start_ms=180000)
    assert [item.schedule.schedule_id for item in own_claims] == [own.schedule_id]
    before = store.snapshot()
    assert before.schedules[foreign.schedule_id] == initial.schedules[foreign.schedule_id]
    # Cold polling must not inherit another owner's window or future clock.
    assert api.claim_due(stranger, 60001) == []
    cold = store.snapshot()
    assert cold.schedules[foreign.schedule_id].next_due_unix_ms == 120000
    assert cold.schedules[own.schedule_id] == before.schedules[own.schedule_id]
    assert cold.occurrences == before.occurrences
    foreign_claims = api.claim_due(stranger, 120007, active_window_start_ms=60001)
    assert [item.schedule.schedule_id for item in foreign_claims] == [foreign.schedule_id]
    assert foreign_claims[0].due_unix_ms == 120000
    after = store.snapshot()
    assert after.schedules[own.schedule_id] == before.schedules[own.schedule_id]
    oid = own_claims[0].occurrence_id
    assert after.occurrences[oid] == before.occurrences[oid]


def test_active_window_skip_at_hot_capacity_uses_archive_without_losing_records(control):
    api, store, _ = control
    api.create(OWNER, "create", definition())
    retain(store, 1024, unresolved=True)
    before = store.snapshot()
    claim, = api.claim_due(OWNER, 60001, active_window_start_ms=60000)
    assert claim.due_unix_ms == 60000
    for key in before.occurrences.keys() - store.snapshot().occurrences.keys():
        assert api._occurrence(OTHER, key) == before.occurrences[key]


def all_occurrences(owner, key):
    collected = {}
    after = None
    while True:
        page, after = owner._occurrence_page(key, after=after, limit=3)
        assert all(item.occurrence_id not in collected for item in page)
        collected.update((item.occurrence_id, item) for item in page)
        if after is None:
            return collected


def test_repeated_rolling_archive_survives_restart_clock_rollback_edit_and_remove(control, tmp_path, monkeypatch):
    api, store, clock = control
    monkeypatch.setattr(schedule_owner, "_MAX_OCCURRENCES", 3)
    monkeypatch.setattr(schedule_owner, "_ARCHIVE_BATCH", 2)
    schedule_id = api.create(OWNER, "create", definition(missed_policy="latest")).schedule_id
    expected = {}
    for number in range(7):
        now = clock[0] = number * 60_000
        item, = api.claim_due(OWNER, now)
        item = api.record_outcome(OWNER, item.occurrence_id, "claimed", "completed", {"number": number}, now)
        expected[item.occurrence_id] = item
    assert len(store.snapshot().occurrences) <= 3
    with pytest.raises(FrameworkError, match="schedule_clock_regressed"):
        api.claim_due(OWNER, 0)
    assert api.claim_due(OWNER, clock[0]) == []
    clock[0] += 60_000
    edited = api.update(OWNER, "rename", schedule_id, 1, definition(title="new title", missed_policy="latest"))
    assert edited.revision == 2
    api.remove(OWNER, "remove", schedule_id, edited.revision)
    store.close()

    reopened = ScheduleStateStore(tmp_path)
    try:
        next_owner = ScheduleOwner(reopened, now_ms=lambda: clock[0])
        assert next_owner.claim_due(OWNER, 0) == []
        assert all_occurrences(next_owner, OWNER) == expected
        assert all_occurrences(next_owner, OTHER) == {}
        for item in expected.values():
            assert next_owner.current_claim_denial(OWNER, item.occurrence_id) == "schedule_claim_denied"
            assert next_owner.record_outcome(OWNER, item.occurrence_id, "claimed", "completed", item.receipt, 0) == item
            with pytest.raises(FrameworkError, match="schedule_occurrence_not_found"):
                next_owner._occurrence(OTHER, item.occurrence_id)
    finally:
        reopened.close()


@pytest.mark.parametrize("phase", ["archive_write", "hot_before_replace", "hot_after_replace"])
def test_archive_or_hot_commit_fault_never_loses_original_metadata(control, tmp_path, monkeypatch, phase):
    api, store, _ = control
    monkeypatch.setattr(schedule_owner, "_MAX_OCCURRENCES", 1)
    api.create(OWNER, "create", definition(missed_policy="latest"))
    first, = api.claim_due(OWNER, 0)
    original = api.record_outcome(OWNER, first.occurrence_id, "claimed", "completed", {"first": True}, 0)
    before = store.snapshot()
    from core.conversation_framework import schedule_archive, schedule_store

    def fail(*_, **__):
        raise PermissionError("fake unavailable storage")

    replace = schedule_store._atomic_write_bytes

    def hot_fault(*args, **kwargs):
        if phase == "hot_after_replace":
            replace(*args, **kwargs)
        raise PermissionError("lost hot commit confirmation")

    with monkeypatch.context() as failpoint:
        if phase != "archive_write":
            failpoint.setattr(schedule_store, "_atomic_write_bytes", hot_fault)
            expected_error = "storage_result_unknown"
        else:
            failpoint.setattr(schedule_archive, "_write_pinned_regular_file", fail)
            expected_error = "schedule_archive_unavailable"
        with pytest.raises(FrameworkError, match=expected_error):
            api.claim_due(OWNER, 60_000)
    store.close()

    reopened = ScheduleStateStore(tmp_path)
    try:
        next_owner = ScheduleOwner(reopened, now_ms=lambda: 60_000)
        current = reopened.snapshot()
        assert reopened.archived(OWNER, original.occurrence_id) == (
            None if phase == "archive_write" else original)
        if phase == "hot_after_replace":
            live, = current.occurrences.values()
            assert live.outcome == "claimed" and live.occurrence_id != first.occurrence_id
            assert all_occurrences(next_owner, OWNER) == {original.occurrence_id: original, live.occurrence_id: live}
            assert next_owner.claim_due(OWNER, 60_000) == []
        else:
            assert current == before
            assert all_occurrences(next_owner, OWNER) == {original.occurrence_id: original}
            second, = next_owner.claim_due(OWNER, 60_000)
            assert second.occurrence_id != first.occurrence_id
        saved = reopened.archived(OWNER, original.occurrence_id)
        assert saved == original
    finally:
        reopened.close()


@pytest.mark.parametrize("alias", [False, True])
def test_conflicting_or_aliased_archive_does_not_remove_hot_record(control, tmp_path, monkeypatch, alias):
    api, store, _ = control
    monkeypatch.setattr(schedule_owner, "_MAX_OCCURRENCES", 1)
    api.create(OWNER, "create", definition(missed_policy="latest"))
    first, = api.claim_due(OWNER, 0)
    original = api.record_outcome(OWNER, first.occurrence_id, "claimed", "completed", {"first": True}, 0)
    before = store.snapshot()
    target = store._archive._leaf(OWNER, original.occurrence_id)
    target.parent.mkdir(parents=True)
    if alias:
        import os
        outside = tmp_path / "not-owned-by-archive"
        outside.write_bytes(_chunk(original))
        try:
            os.link(outside, target)
        except OSError:
            pytest.skip("hard links unavailable on the test filesystem")
    else:
        target.write_bytes(_chunk(original.model_copy(update={"receipt": {"wrong": True}})))
    initial_bytes = target.read_bytes()
    expected = "schedule_archive_unavailable" if alias else "schedule_archive_conflict"
    with pytest.raises(FrameworkError, match=expected):
        api.claim_due(OWNER, 60_000)
    assert store.snapshot() == before
    assert target.read_bytes() == initial_bytes


def test_redirected_archive_directory_never_reaches_external_target(control, tmp_path, monkeypatch):
    api, store, _ = control
    monkeypatch.setattr(schedule_owner, "_MAX_OCCURRENCES", 1)
    api.create(OWNER, "create", definition(missed_policy="latest"))
    first, = api.claim_due(OWNER, 0)
    api.record_outcome(OWNER, first.occurrence_id, "claimed", "completed", {"first": True}, 0)
    before = store.snapshot()
    target = store._archive._directory(OWNER)
    target.parent.mkdir(parents=True)
    outside = tmp_path / "not-owned-directory"
    outside.mkdir()
    try:
        target.symlink_to(outside, target_is_directory=True)
    except OSError:
        pytest.skip("directory symlinks unavailable on the test filesystem")
    with pytest.raises(FrameworkError, match="schedule_archive_unavailable"):
        api.claim_due(OWNER, 60_000)
    assert store.snapshot() == before
    assert not list(outside.iterdir())


def test_unsettled_hot_capacity_remains_atomic_and_does_not_archive(control, monkeypatch):
    api, store, _ = control
    monkeypatch.setattr(schedule_owner, "_MAX_OCCURRENCES", 1)
    api.create(OWNER, "first", definition(missed_policy="latest"))
    first, = api.claim_due(OWNER, 0)
    item = api.record_outcome(OWNER, first.occurrence_id, "claimed", "unknown", {"no_replay": True}, 0)
    api.create(OWNER, "second", definition(missed_policy="latest"))
    before = store.snapshot()
    with pytest.raises(FrameworkError, match="schedule_capacity"):
        api.claim_due(OWNER, 0)
    assert store.snapshot() == before
    assert store.archived(OWNER, first.occurrence_id) is None
    assert api._occurrence(OWNER, first.occurrence_id) == item
