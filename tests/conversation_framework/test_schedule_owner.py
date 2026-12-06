"""CONTROL policy tests using the real durable store, without execution."""

from concurrent.futures import ThreadPoolExecutor
from threading import Barrier

import pytest

from core.conversation_framework.contracts import FrameworkError
from core.conversation_framework.schedule_contracts import (
    ControlReceipt, MutationResult, OccurrenceRecord, OwnerKey,
    ScheduleDefinition, ScheduleRecord, occurrence_id_for, operation_key,
)
from core.conversation_framework.schedule_owner import ScheduleOwner
from core.conversation_framework.schedule_store import ScheduleStateStore

OWNER = OwnerKey(subject_id="subject", workspace_id="workspace")
OTHER = OwnerKey(subject_id="other", workspace_id="workspace")
OTHER_WORKSPACE = OwnerKey(subject_id="subject", workspace_id="other")
MAX_MS = 253402300799999
CALENDAR = {"kind": "calendar", "timezone": "UTC", "local_time": "00:00"}


def definition(**updates):
    return ScheduleDefinition.model_validate({
        "title": "Scheduled", "prompt": "hello",
        "target": {"kind": "new_conversation"},
        "timing": {"kind": "interval", "start_unix_ms": 0, "interval_seconds": 60},
        **updates,
    })


def row(schedule_id, owner=OTHER):
    return ScheduleRecord(
        schedule_id=schedule_id, owner=owner, revision=1,
        definition=definition(), next_due_unix_ms=0,
        created_at_unix_ms=0, updated_at_unix_ms=0,
    )


def occurrence(schedule, due, outcome):
    return OccurrenceRecord(
        occurrence_id=occurrence_id_for(schedule, due), schedule=schedule,
        due_unix_ms=due, claimed_at_unix_ms=due, updated_at_unix_ms=due,
        outcome=outcome, receipt={"run": {"marker": "keep"}},
    )


def receipt(owner, operation_id, schedule_id, *, removed=False):
    return ControlReceipt(
        owner=owner, operation_id=operation_id, fingerprint="a" * 64,
        result=MutationResult(
            schedule_id=schedule_id, revision=2 if removed else 1,
            changed=True, removed=removed, next_due_unix_ms=None,
        ),
    )


def must_not_commit(*args, **kwargs):
    pytest.fail("rejection or replay must precede commit")


@pytest.fixture
def store(tmp_path):
    value = ScheduleStateStore(tmp_path)
    try:
        yield value
    finally:
        value.close()


@pytest.fixture
def control(store):
    clock = [0]
    identifiers = iter(f"{number:032x}" for number in range(4096, 0, -1))
    return ScheduleOwner(
        store, now_ms=lambda: clock[0], new_id=lambda: next(identifiers),
    ), clock


def test_crud_sorted_listing_and_detached_results(control, store):
    api, clock = control
    created = api.create(OWNER, "create", definition())
    second = api.create(OWNER, "second", definition(title="Second"))
    sid = created.schedule_id
    assert created == MutationResult(
        schedule_id=sid, revision=1, changed=True, removed=False, next_due_unix_ms=0,
    )
    assert api.list(OWNER) == tuple(sorted((sid, second.schedule_id)))
    original, detached = api.inspect(OWNER, sid), api.inspect(OWNER, sid)
    detached.definition.prompt = "mutated"
    detached.owner.subject_id = "mutated"
    created.revision = 99
    assert api.inspect(OWNER, sid) == original
    assert api.create(OWNER, "create", definition()).revision == 1

    clock[0] = 10
    updated = api.update(OWNER, "update", sid, 1, definition(prompt="new"))
    assert (updated.revision, updated.changed, updated.next_due_unix_ms) == (2, True, 0)
    current = api.inspect(OWNER, sid)
    assert (current.created_at_unix_ms, current.updated_at_unix_ms) == (0, 10)
    disabled = api.set_enabled(OWNER, "disable", sid, 2, False)
    assert (disabled.revision, disabled.next_due_unix_ms) == (3, None)
    clock[0] = 11
    assert api.remove(OWNER, "remove", sid, 3) == MutationResult(
        schedule_id=sid, revision=4, changed=True, removed=True, next_due_unix_ms=None,
    )
    assert api.list(OWNER) == (second.schedule_id,)
    with pytest.raises(FrameworkError, match="schedule_not_found"):
        api.inspect(OWNER, sid)
    assert store.snapshot().occurrences == {}


@pytest.mark.parametrize("stranger", [OTHER, OTHER_WORKSPACE])
def test_owner_isolation_and_not_found_before_revision(control, store, stranger):
    api, _ = control
    own = api.create(OWNER, "same-operation", definition())
    foreign = api.create(stranger, "same-operation", definition())
    assert api.list(OWNER) == (own.schedule_id,)
    assert api.list(stranger) == (foreign.schedule_id,)
    before = store.snapshot()
    for sid in (own.schedule_id, "f" * 32):
        calls = (
            lambda: api.inspect(stranger, sid),
            lambda: api.update(stranger, "update-" + sid, sid, 999, definition()),
            lambda: api.set_enabled(stranger, "enable-" + sid, sid, 999, False),
            lambda: api.remove(stranger, "remove-" + sid, sid, 999),
        )
        for call in calls:
            with pytest.raises(FrameworkError, match="schedule_not_found"):
                call()
    assert store.snapshot() == before


def test_replay_after_changes_and_removal_and_input_conflicts(control, store):
    api, clock = control
    wire = definition().model_dump(mode="python", exclude_unset=True)
    created = api.create(OWNER, "create", wire)
    sid = created.schedule_id
    revised = definition(prompt="revised")
    clock[0] = 10
    updated = api.update(OWNER, "update", sid, 1, revised)
    assert api.create(OWNER, "create", definition()) == created
    noop = api.update(OWNER, "noop", sid, 2, revised)
    clock[0] = 20
    disabled = api.set_enabled(OWNER, "enabled", sid, 2, False)
    assert api.update(OWNER, "update", sid, 1, revised) == updated
    clock[0] = 30
    removed = api.remove(OWNER, "remove", sid, 3)
    before = store.snapshot()

    def unexpected():
        pytest.fail("replay must not sample clock or allocate an ID")

    replay = ScheduleOwner(store, now_ms=unexpected, new_id=unexpected)
    cases = (
        (lambda: replay.create(OWNER, "create", definition()), created),
        (lambda: replay.update(OWNER, "update", sid, 1, revised), updated),
        (lambda: replay.update(OWNER, "noop", sid, 2, revised), noop),
        (lambda: replay.set_enabled(OWNER, "enabled", sid, 2, False), disabled),
        (lambda: replay.remove(OWNER, "remove", sid, 3), removed),
    )
    for call, expected in cases:
        actual = call()
        assert actual == expected
        actual.revision = 999
        assert call() == expected
    conflicts = (
        lambda: replay.create(OWNER, "create", definition(title="different")),
        lambda: replay.update(OWNER, "update", sid, 2, revised),
        lambda: replay.update(OWNER, "update", sid, 1, definition()),
        lambda: replay.update(OWNER, "update", "f" * 32, 1, revised),
        lambda: replay.set_enabled(OWNER, "enabled", sid, 2, True),
        lambda: replay.remove(OWNER, "remove", sid, 4),
        lambda: replay.remove(OWNER, "create", sid, 1),
    )
    for call in conflicts:
        with pytest.raises(FrameworkError, match="schedule_operation_conflict"):
            call()
    assert store.snapshot() == before


def test_revision_cas_and_noops_record_once_without_changing_row(control, store):
    api, clock = control
    sid = api.create(OWNER, "create", definition()).schedule_id
    original = api.inspect(OWNER, sid)
    clock[0] = 100
    for call in (
        lambda: api.update(OWNER, "noop-update", sid, 1, definition()),
        lambda: api.set_enabled(OWNER, "noop-enable", sid, 1, True),
    ):
        before = store.snapshot()
        result = call()
        assert (result.revision, result.changed, result.removed) == (1, False, False)
        assert api.inspect(OWNER, sid) == original
        assert store.snapshot().generation == before.generation + 1
        after = store.snapshot()
        assert call() == result
        assert store.snapshot() == after
    assert api.update(OWNER, "change", sid, 1, definition(title="changed")).revision == 2
    before = store.snapshot()
    for call in (
        lambda: api.update(OWNER, "stale-update", sid, 1, definition()),
        lambda: api.set_enabled(OWNER, "stale-enable", sid, 1, False),
        lambda: api.remove(OWNER, "stale-remove", sid, 1),
    ):
        with pytest.raises(FrameworkError, match="schedule_revision_conflict"):
            call()
    assert store.snapshot() == before


@pytest.mark.parametrize("enabled", [True, False])
@pytest.mark.parametrize("timing,now,due", [
    ({"kind": "once", "at_unix_ms": 0}, 0, 0),
    ({"kind": "once", "at_unix_ms": 0}, 1, None),
    ({"kind": "once", "at_unix_ms": 10}, 0, 10),
    ({"kind": "once", "at_unix_ms": MAX_MS}, MAX_MS, MAX_MS),
    ({"kind": "interval", "start_unix_ms": 0, "interval_seconds": 60}, 0, 0),
    ({"kind": "interval", "start_unix_ms": 0, "interval_seconds": 60}, 1, 60000),
    ({"kind": "interval", "start_unix_ms": 60000, "interval_seconds": 60}, 0, 60000),
    ({"kind": "interval", "start_unix_ms": 0, "interval_seconds": 60}, MAX_MS, None),
    ({**CALENDAR, "frequency": "daily"}, 1, 86400000),
    ({**CALENDAR, "frequency": "weekly", "weekdays": [3]}, 0, 0),
    ({**CALENDAR, "frequency": "monthly", "day": 1}, 0, 0),
    ({**CALENDAR, "frequency": "yearly", "month": 1, "day": 1}, 0, 0),
])
def test_initial_due_inclusive_disabled_and_exhausted(
    control, store, timing, now, due, enabled,
):
    api, clock = control
    clock[0] = now
    result = api.create(OWNER, "create", definition(timing=timing, enabled=enabled))
    assert result.next_due_unix_ms == (due if enabled else None)
    assert api.inspect(OWNER, result.schedule_id).next_due_unix_ms == result.next_due_unix_ms
    assert store.snapshot().occurrences == {}


def test_content_keeps_overdue_but_timing_and_enable_transitions_recompute(control, store):
    api, clock = control
    sid = api.create(OWNER, "create", definition()).schedule_id
    clock[0] = 90000
    content = definition(
        title="Changed", prompt="Changed prompt", model_option_ref="local-model",
        missed_policy="latest", target={
            "kind": "existing_conversation", "project_id": "a" * 32,
            "conversation_id": "b" * 32,
        },
    )
    assert api.update(OWNER, "content", sid, 1, content).next_due_unix_ms == 0
    unchanged = api.set_enabled(OWNER, "already-on", sid, 2, True)
    assert not unchanged.changed and unchanged.next_due_unix_ms == 0
    off = api.update(
        OWNER, "off", sid, 2, content.model_copy(update={"enabled": False}),
    )
    assert (off.revision, off.next_due_unix_ms) == (3, None)
    clock[0] = 120000
    on = api.set_enabled(OWNER, "on", sid, 3, True)
    assert (on.revision, on.next_due_unix_ms) == (4, 120000)
    clock[0] = 180000
    exact = definition(timing={"kind": "once", "at_unix_ms": 180000})
    assert api.update(OWNER, "timing", sid, 4, exact).next_due_unix_ms == 180000
    clock[0] = 180001
    past = definition(timing={"kind": "once", "at_unix_ms": 0})
    assert api.update(OWNER, "past", sid, 5, past).next_due_unix_ms is None
    assert store.snapshot().occurrences == {}


def test_clock_regression_rejects_changes_noops_and_remove(control, store):
    api, clock = control
    clock[0] = 10
    sid = api.create(OWNER, "create", definition()).schedule_id
    before = store.snapshot()
    clock[0] = 9
    for call in (
        lambda: api.update(OWNER, "change", sid, 1, definition(title="changed")),
        lambda: api.update(OWNER, "noop", sid, 1, definition()),
        lambda: api.set_enabled(OWNER, "off", sid, 1, False),
        lambda: api.set_enabled(OWNER, "noop-enable", sid, 1, True),
        lambda: api.remove(OWNER, "remove", sid, 1),
    ):
        with pytest.raises(FrameworkError, match="schedule_clock_regressed"):
            call()
    assert api.inspect(OWNER, sid).updated_at_unix_ms == 10
    assert store.snapshot() == before


@pytest.mark.parametrize("bad", [-1, MAX_MS + 1, True, 0.0, "0", None])
def test_clock_is_strict_and_prepublication(control, store, bad):
    api, clock = control
    sid = api.create(OWNER, "create", definition()).schedule_id
    before = store.snapshot()
    clock[0] = bad
    for call in (
        lambda: api.create(OWNER, "new", definition()),
        lambda: api.update(OWNER, "noop", sid, 1, definition()),
        lambda: api.set_enabled(OWNER, "off", sid, 1, False),
        lambda: api.remove(OWNER, "remove", sid, 1),
    ):
        with pytest.raises(ValueError):
            call()
    assert store.snapshot() == before


def test_forged_models_are_fully_revalidated(control, store):
    api, _ = control
    valid = definition()
    sid = api.create(OWNER, "create", valid).schedule_id
    before = store.snapshot()
    for bad in (
        OWNER.model_copy(update={"subject_id": ""}),
        OWNER.model_copy(update={"workspace_id": 1}),
        OwnerKey.model_construct(subject_id="with space", workspace_id="workspace"),
    ):
        for call in (
            lambda: api.list(bad), lambda: api.inspect(bad, sid),
            lambda: api.create(bad, "bad-owner", valid),
            lambda: api.update(bad, "bad-owner", sid, 1, valid),
            lambda: api.set_enabled(bad, "bad-owner", sid, 1, False),
            lambda: api.remove(bad, "bad-owner", sid, 1),
        ):
            with pytest.raises(ValueError):
                call()
    for bad in (
        valid.model_copy(update={"enabled": 1}),
        valid.model_copy(update={"title": " "}),
        valid.model_copy(update={"prompt": chr(0)}),
        valid.model_copy(update={"target": valid.target.model_copy(update={"project_id": "bad"})}),
        valid.model_copy(update={"timing": valid.timing.model_copy(update={"interval_seconds": True})}),
        ScheduleDefinition.model_construct(title="Missing prompt", target=valid.target, timing=valid.timing),
    ):
        for call in (
            lambda: api.create(OWNER, "bad-definition", bad),
            lambda: api.update(OWNER, "bad-definition", sid, 1, bad),
        ):
            with pytest.raises(ValueError):
                call()
    assert store.snapshot() == before


def test_strict_ids_revisions_booleans_and_operation_ids(control, store):
    api, _ = control
    sid = api.create(OWNER, "create", definition()).schedule_id
    before = store.snapshot()
    for bad in ("short", "A" * 32, b"0" * 32, True, None):
        for call in (
            lambda: api.inspect(OWNER, bad),
            lambda: api.update(OWNER, "bad-id", bad, 1, definition()),
            lambda: ScheduleOwner(store, now_ms=lambda: 0, new_id=lambda: bad).create(
                OWNER, "bad-factory", definition(),
            ),
        ):
            with pytest.raises(ValueError):
                call()
    for bad in (True, 0, -1, 1.0, "1", None):
        for call in (
            lambda: api.update(OWNER, "bad-revision", sid, bad, definition()),
            lambda: api.set_enabled(OWNER, "bad-revision", sid, bad, False),
            lambda: api.remove(OWNER, "bad-revision", sid, bad),
        ):
            with pytest.raises(ValueError):
                call()
    for bad in (0, 1, "true", None):
        with pytest.raises(ValueError):
            api.set_enabled(OWNER, "bad-bool", sid, 1, bad)
    for bad in ("", " ", "bad" + chr(0), "x" * 257, True, None):
        with pytest.raises(ValueError):
            api.create(OWNER, bad, definition())
    assert store.snapshot() == before


def test_schedule_capacity_is_global_exact_and_precommit(control, store, monkeypatch):
    api, _ = control
    state = store.snapshot()
    state.schedules = {f"{number:032x}": row(f"{number:032x}") for number in range(1, 128)}
    store.commit(state.generation, state)
    last = api.create(OWNER, "last", definition())
    assert len(store.snapshot().schedules) == 128
    before = store.snapshot()
    with monkeypatch.context() as patch:
        patch.setattr(store, "commit", must_not_commit)
        with pytest.raises(FrameworkError, match="schedule_capacity"):
            api.create(OWNER, "overflow", definition())
        assert api.create(OWNER, "last", definition()) == last
    assert store.snapshot() == before


def test_operation_capacity_includes_noops_and_remove_without_eviction(control, store, monkeypatch):
    api, _ = control
    state = store.snapshot()
    for number in range(2047):
        op = f"seed-{number}"
        state.operations[operation_key(OTHER, op)] = receipt(OTHER, op, "f" * 32)
    store.commit(state.generation, state)
    last = api.create(OWNER, "last", definition())
    sid = last.schedule_id
    assert len(store.snapshot().operations) == 2048
    before = store.snapshot()
    with monkeypatch.context() as patch:
        patch.setattr(store, "commit", must_not_commit)
        assert api.create(OWNER, "last", definition()) == last
        for call in (
            lambda: api.create(OWNER, "overflow", definition()),
            lambda: api.update(OWNER, "noop", sid, 1, definition()),
            lambda: api.set_enabled(OWNER, "noop-enabled", sid, 1, True),
            lambda: api.remove(OWNER, "remove", sid, 1),
        ):
            with pytest.raises(FrameworkError, match="schedule_capacity"):
                call()
    assert store.snapshot() == before


@pytest.mark.parametrize("source", ["row", "occurrence", "receipt", "removed-receipt"])
def test_ids_cannot_reuse_other_owner_current_or_retired_metadata(store, monkeypatch, source):
    sid = "a" * 32
    state = store.snapshot()
    if source == "row":
        state.schedules[sid] = row(sid)
    elif source == "occurrence":
        old = occurrence(row(sid), 0, "completed")
        state.occurrences[old.occurrence_id] = old
    else:
        state.operations[operation_key(OTHER, "old")] = receipt(
            OTHER, "old", sid, removed=source == "removed-receipt",
        )
    store.commit(state.generation, state)
    before = store.snapshot()
    api = ScheduleOwner(store, now_ms=lambda: 0, new_id=lambda: sid)
    monkeypatch.setattr(store, "commit", must_not_commit)
    with pytest.raises(FrameworkError, match="schedule_id_conflict"):
        api.create(OWNER, "new", definition())
    assert store.snapshot() == before


@pytest.mark.parametrize("independent", [False, True])
def test_concurrent_changed_mutations_have_one_winner(control, store, monkeypatch, independent):
    api, clock = control
    sid = api.create(OWNER, "create", definition()).schedule_id
    clock[0] = 1
    peers = (api, ScheduleOwner(store, now_ms=lambda: 1)) if independent else (api, api)
    barrier = Barrier(2)
    if independent:
        real_commit = store.commit

        def synchronized_commit(expected_generation, candidate):
            barrier.wait(timeout=10)
            return real_commit(expected_generation, candidate)

        monkeypatch.setattr(store, "commit", synchronized_commit)

    def attempt(index):
        if not independent:
            barrier.wait(timeout=10)
        try:
            return peers[index].update(
                OWNER, f"race-{index}", sid, 1, definition(prompt=f"race-{index}"),
            )
        except FrameworkError as error:
            return str(error)

    with ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(attempt, (0, 1)))
    winners = [result for result in results if isinstance(result, MutationResult)]
    failures = [result for result in results if isinstance(result, str)]
    assert len(winners) == len(failures) == 1
    assert winners[0].revision == 2 and winners[0].changed
    reason = "schedule_generation_conflict" if independent else "schedule_revision_conflict"
    assert reason in failures[0]
    state = store.snapshot()
    assert state.generation == 2 and len(state.operations) == 2
    assert state.schedules[sid].revision == 2


@pytest.mark.parametrize("outcome", ["claimed", "accepted", "unknown"])
def test_edits_and_remove_preserve_all_inflight_snapshots_and_receipts(control, store, outcome):
    api, clock = control
    sid = api.create(OWNER, "create", definition()).schedule_id
    other = api.create(OTHER, "create", definition()).schedule_id
    state = store.snapshot()
    snapshot = state.schedules[sid]
    for due, status in ((0, "completed"), (60000, outcome)):
        item = occurrence(snapshot, due, status)
        state.occurrences[item.occurrence_id] = item
    store.commit(state.generation, state)
    before = store.snapshot()
    clock[0] = 120000
    changed = definition(prompt="replacement", timing={"kind": "once", "at_unix_ms": 120000})
    api.update(OWNER, "update", sid, 1, changed)
    api.set_enabled(OWNER, "disable", sid, 2, False)
    clock[0] = 120001
    removed = api.remove(OWNER, "remove", sid, 3)
    assert removed.revision == 4 and removed.removed and removed.changed
    after = store.snapshot()
    assert sid not in after.schedules
    assert after.schedules[other] == before.schedules[other]
    assert after.occurrences == before.occurrences
    assert all(after.operations[key] == value for key, value in before.operations.items())
    assert len(after.operations) == len(before.operations) + 3
    assert all(item.schedule.revision == 1 for item in after.occurrences.values())
