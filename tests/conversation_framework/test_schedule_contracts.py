from hashlib import sha256
import json

import pytest
from pydantic import ValidationError

from core.conversation_framework import schedule_contracts as contracts
from core.conversation_framework import schedule_models as fields
from core.conversation_framework.schedule_contracts import (
    ControlReceipt, MutationResult, OccurrenceRecord, OwnerKey, ScheduleDefinition,
    ScheduleRecord, ScheduleState, UNRESOLVED_OUTCOMES, occurrence_id_for, operation_key,
)


def _schedule(revision=1, owner=None):
    return ScheduleRecord(
        schedule_id="a" * 32,
        owner=owner if owner is not None else OwnerKey(subject_id="alice", workspace_id="ws"),
        revision=revision,
        definition=ScheduleDefinition(
            title="Report", prompt="Make a report.",
            target={"kind": "new_conversation"},
            timing={"kind": "interval", "start_unix_ms": 60_000, "interval_seconds": 60},
        ),
        next_due_unix_ms=60_000, created_at_unix_ms=0, updated_at_unix_ms=0,
    )


def _occurrence(schedule, due=60_000, outcome="claimed", **updates):
    data = dict(
        occurrence_id=occurrence_id_for(schedule, due), schedule=schedule,
        due_unix_ms=due, claimed_at_unix_ms=due, updated_at_unix_ms=due, outcome=outcome,
    )
    data.update(updates)
    return OccurrenceRecord.model_validate(data)


def _operation(schedule, operation_id="edit"):
    return ControlReceipt(
        owner=schedule.owner, operation_id=operation_id, fingerprint="b" * 64,
        result=MutationResult(
            schedule_id=schedule.schedule_id, revision=schedule.revision,
            changed=True, removed=False, next_due_unix_ms=schedule.next_due_unix_ms,
        ),
    )


def _state_data(schedule=None, occurrences=(), operations=()):
    return dict(
        version=1, generation=0,
        schedules={} if schedule is None else {schedule.schedule_id: schedule},
        occurrences={item.occurrence_id: item for item in occurrences},
        operations={operation_key(item.owner, item.operation_id): item for item in operations},
    )


def test_shared_field_models_are_reexported():
    for name in fields.__all__:
        assert getattr(contracts, name) is getattr(fields, name)


def test_valid_roundtrip_and_stable_keys():
    schedule = _schedule()
    occurrence = _occurrence(
        schedule, outcome="accepted",
        receipt={"message": "é", "values": [None, True, 1, 1.5, {"ok": False}]},
    )
    operation = _operation(schedule)
    state = ScheduleState.model_validate(_state_data(schedule, (occurrence,), (operation,)))
    assert ScheduleState.model_validate_json(state.model_dump_json()) == state
    expected = json.dumps([schedule.schedule_id, 1, 60_000], separators=(",", ":")).encode()
    assert occurrence.occurrence_id == sha256(expected).hexdigest()[:32]
    assert operation_key(schedule.owner, "edit") == sha256(b'["alice","ws","edit"]').hexdigest()
    assert occurrence_id_for(_schedule(revision=2), 60_000) != occurrence.occurrence_id
    assert UNRESOLVED_OUTCOMES == frozenset({"claimed", "accepted", "unknown"})


def test_snapshot_is_detached_and_reference_is_frozen():
    original = _schedule()
    occurrence = _occurrence(original)
    assert occurrence.receipt == {}
    original.definition.prompt = "Changed by caller"
    assert occurrence.schedule.definition.prompt == "Make a report."
    with pytest.raises(ValidationError, match="frozen"):
        occurrence.schedule = original


@pytest.mark.parametrize("outcome", ["claimed", "accepted", "unknown"])
@pytest.mark.parametrize("keep_current", [True, False])
def test_unresolved_blocks_across_revisions_even_after_removal(outcome, keep_current):
    old, current = _schedule(), _schedule(revision=2)
    occurrences = (
        _occurrence(old, outcome=outcome),
        _occurrence(current, due=120_000, outcome="claimed"),
    )
    with pytest.raises(ValidationError, match="unresolved"):
        ScheduleState.model_validate(_state_data(current if keep_current else None, occurrences))


@pytest.mark.parametrize("outcome", ["rejected", "completed", "failed", "cancelled", "missed"])
def test_two_finished_occurrences_are_allowed(outcome):
    schedule = _schedule()
    occurrences = (
        _occurrence(schedule, outcome=outcome),
        _occurrence(schedule, due=120_000, outcome=outcome),
    )
    state = ScheduleState.model_validate(_state_data(schedule, occurrences))
    assert len(state.occurrences) == 2


@pytest.mark.parametrize("removed", [False, True])
def test_old_snapshot_and_receipts_survive_edit_or_removal(removed):
    old = _schedule()
    data = old.model_dump()
    data["revision"] = 2
    data["definition"]["prompt"] = "Revised request."
    data["definition"]["timing"] = {"kind": "once", "at_unix_ms": 90_000}
    data["next_due_unix_ms"] = 90_000
    current = ScheduleRecord.model_validate(data)
    occurrence = _occurrence(old, outcome="accepted")
    receipt = _operation(old)
    removal_receipt = receipt.model_copy(update={
        "operation_id": "old-remove",
        "result": receipt.result.model_copy(update={"removed": True, "next_due_unix_ms": None}),
    })
    # No cross-operation lifecycle is inferred, even when a current record exists.
    state = ScheduleState.model_validate(_state_data(
        None if removed else current, (occurrence,), (receipt, removal_receipt),
    ))
    snapshot = state.occurrences[occurrence.occurrence_id].schedule
    assert snapshot.definition == old.definition
    assert snapshot.definition != current.definition


@pytest.mark.parametrize("source", ["occurrences", "operations"])
@pytest.mark.parametrize("conflict", ["owner", "revision"])
def test_present_schedule_owner_and_revision_conflicts(source, conflict):
    snapshot = _schedule(revision=2)
    current = _schedule(
        revision=1 if conflict == "revision" else 2,
        owner=OwnerKey(subject_id="other", workspace_id="ws") if conflict == "owner" else snapshot.owner,
    )
    data = _state_data(
        current,
        (_occurrence(snapshot),) if source == "occurrences" else (),
        (_operation(snapshot),) if source == "operations" else (),
    )
    with pytest.raises(ValidationError, match="owner|revision"):
        ScheduleState.model_validate(data)


@pytest.mark.parametrize("collection", ["schedules", "operations", "occurrences"])
@pytest.mark.parametrize("kind", ["uppercase", "short", "nonhex", "mismatch", "not_string"])
def test_malformed_or_mismatched_map_keys(collection, kind):
    schedule = _schedule()
    data = _state_data(schedule, (_occurrence(schedule),), (_operation(schedule),))
    original_key, record = next(iter(data[collection].items()))
    width = 64 if collection == "operations" else 32
    bad_key = {
        "uppercase": "F" * width, "short": "f" * (width - 1), "nonhex": "z" * width,
        "mismatch": ("0" if original_key[0] != "0" else "1") + original_key[1:],
        "not_string": 7,
    }[kind]
    data[collection] = {bad_key: record}
    with pytest.raises(ValidationError):
        ScheduleState.model_validate(data)


@pytest.mark.parametrize("value", ["F" * 64, "f" * 63, "f" * 65, "g" * 64, True])
def test_malformed_fingerprints(value):
    data = _operation(_schedule()).model_dump()
    data["fingerprint"] = value
    with pytest.raises(ValidationError):
        ControlReceipt.model_validate(data)


@pytest.mark.parametrize(("field", "value"), [
    ("version", True), ("version", 1.0), ("version", "1"), ("version", 2),
    ("generation", True), ("generation", -1), ("generation", 0.0),
])
def test_strict_state_header(field, value):
    data = _state_data()
    data[field] = value
    with pytest.raises(ValidationError):
        ScheduleState.model_validate(data)


@pytest.mark.parametrize("field", ["due_unix_ms", "claimed_at_unix_ms", "updated_at_unix_ms"])
@pytest.mark.parametrize("value", [True, 1.0, "1", -1, 253402300800000])
def test_occurrence_timestamps_are_strict_unix_ms(field, value):
    data = _occurrence(_schedule()).model_dump()
    data[field] = value
    with pytest.raises(ValidationError) as error:
        OccurrenceRecord.model_validate(data)
    assert any(item["loc"] == (field,) for item in error.value.errors())


@pytest.mark.parametrize("fault", ["time_order", "not_due", "id"])
def test_occurrence_consistency(fault):
    schedule = _schedule()
    data = _occurrence(schedule).model_dump()
    if fault == "time_order":
        data["updated_at_unix_ms"] = 59_999
    elif fault == "not_due":
        data["due_unix_ms"] = 60_001
        data["occurrence_id"] = occurrence_id_for(schedule, 60_001)
    else:
        key = data["occurrence_id"]
        data["occurrence_id"] = ("0" if key[0] != "0" else "1") + key[1:]
    with pytest.raises(ValidationError):
        OccurrenceRecord.model_validate(data)


def test_receipt_canonical_utf8_byte_boundary():
    schedule = _schedule()
    receipt = {"v": "é" * 4092}
    encoded = json.dumps(
        receipt, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False,
    ).encode("utf-8")
    assert len(encoded) == 8192
    assert _occurrence(schedule, receipt=receipt).receipt == receipt
    with pytest.raises(ValidationError, match="8192"):
        _occurrence(schedule, receipt={"v": receipt["v"] + "x"})


@pytest.mark.parametrize("receipt", [
    {"v": float("nan")}, {"v": [float("inf")]}, {"v": float("-inf")},
    {1: "bad"}, {"v": {1: "bad"}}, {"v": "\ud800"},
])
def test_receipt_rejects_nonfinite_bad_keys_and_invalid_utf8(receipt):
    with pytest.raises(ValidationError):
        _occurrence(_schedule(), receipt=receipt)


def test_receipt_rejects_cycles():
    receipt = {}
    receipt["self"] = receipt
    with pytest.raises(ValidationError):
        _occurrence(_schedule(), receipt=receipt)


@pytest.mark.parametrize("value", [True, 1, "", " \t", "\0", "x\0y", "x" * 257], ids=lambda value: repr(value)[:48])
def test_operation_key_validates_operation_id(value):
    with pytest.raises(ValueError):
        operation_key(_schedule().owner, value)


@pytest.mark.parametrize("value", [True, 60_000.0, "60000", -1, 253402300800000])
def test_occurrence_id_helper_validates_timestamp(value):
    with pytest.raises(ValueError):
        occurrence_id_for(_schedule(), value)


@pytest.mark.parametrize(("collection", "limit"), [
    ("schedules", 128), ("operations", 2048), ("occurrences", 1024),
])
def test_collection_limits(collection, limit):
    schedule = _schedule()
    record = {
        "schedules": schedule, "operations": _operation(schedule),
        "occurrences": _occurrence(schedule),
    }[collection]
    width = 64 if collection == "operations" else 32
    data = _state_data()
    data[collection] = {f"{number:0{width}x}": record for number in range(limit + 1)}
    with pytest.raises(ValidationError) as error:
        ScheduleState.model_validate(data)
    assert any(
        item["loc"] == (collection,) and item["type"] == "too_long"
        for item in error.value.errors()
    )


def test_model_copy_forgeries_are_revalidated_at_every_nested_boundary():
    schedule = _schedule()
    occurrence, operation = _occurrence(schedule), _operation(schedule)
    state = ScheduleState.model_validate(_state_data(schedule, (occurrence,), (operation,)))
    bad_owner = schedule.owner.model_copy(update={"subject_id": 7})
    definition = schedule.definition
    schedule_updates = [{"revision": value} for value in (0, True, "1")] + [
        {"owner": bad_owner},
        {"definition": definition.model_copy(update={"enabled": 1})},
        {"definition": definition.model_copy(update={
            "target": definition.target.model_copy(update={"project_id": True}),
        })},
        {"definition": definition.model_copy(update={
            "timing": definition.timing.model_copy(update={"interval_seconds": 0}),
        })},
    ]
    for update in schedule_updates:
        forged_schedule = schedule.model_copy(update=update)
        with pytest.raises(ValidationError):
            occurrence_id_for(forged_schedule, 60_000)
        replacements = (
            ("schedules", {schedule.schedule_id: forged_schedule}),
            ("occurrences", {occurrence.occurrence_id: occurrence.model_copy(update={
                "schedule": forged_schedule,
            })}),
        )
        for collection, records in replacements:
            with pytest.raises(ValidationError):
                ScheduleState.model_validate(state.model_copy(update={collection: records}))

    with pytest.raises(ValidationError):
        operation_key(bad_owner, "edit")
    key = operation_key(operation.owner, operation.operation_id)
    for update in (
        {"owner": bad_owner}, {"fingerprint": "F" * 64},
        {"result": operation.result.model_copy(update={"revision": 0})},
        {"result": operation.result.model_copy(update={"changed": 1})},
    ):
        forged = operation.model_copy(update=update)
        with pytest.raises(ValidationError):
            ScheduleState.model_validate(state.model_copy(update={"operations": {key: forged}}))

    for update in ({"receipt": {"v": float("nan")}}, {"updated_at_unix_ms": True}):
        forged = occurrence.model_copy(update=update)
        with pytest.raises(ValidationError):
            ScheduleState.model_validate(state.model_copy(update={
                "occurrences": {occurrence.occurrence_id: forged},
            }))
    with pytest.raises(ValidationError):
        ScheduleState.model_validate(state.model_copy(update={"generation": True}))
