import pytest
from pydantic import TypeAdapter, ValidationError

from core.conversation_framework.schedule_models import (
    ExistingConversationTarget, MutationResult, NewConversationTarget, ObjectId,
    OwnerKey, Revision, ScheduleDefinition, ScheduleRecord, UnixMs,
)
from core.conversation_framework.schedule_timing import IntervalRule, OnceRule

ID = "a" * 32
MAX_MS = 253402300799999


def definition(**updates):
    data = dict(title="  Morning café  ", prompt="\n  Keep this text.\n",
                target={"kind": "new_conversation"},
                timing={"kind": "once", "at_unix_ms": 0})
    return ScheduleDefinition(**(data | updates))


def record(**updates):
    data = dict(schedule_id=ID, owner={"subject_id": "s", "workspace_id": "w"},
                revision=1, definition=definition(), next_due_unix_ms=None,
                created_at_unix_ms=100, updated_at_unix_ms=100)
    return ScheduleRecord(**(data | updates))


def test_defaults_preservation_and_text_boundaries():
    item = definition()
    assert item.title == "  Morning café  "
    assert item.prompt.encode("utf-8") == b"\n  Keep this text.\n"
    assert item.enabled is True and item.missed_policy == "skip"
    assert item.model_option_ref is None and item.target.project_id is None
    boundary = definition(title="é" * 128, prompt="é" * 12288,
                          model_option_ref="x" * 256, enabled=False,
                          missed_policy="latest")
    assert len(boundary.prompt.encode("utf-8")) == 24576
    assert definition(model_option_ref=" ref ").model_option_ref == " ref "


@pytest.mark.parametrize("alias,good,bad", [
    (ObjectId, ["0" * 32, "f" * 32],
     ["a" * 31, "a" * 33, "A" * 32, "g" * 32, "a" * 31 + "\n", 1, b"a" * 32]),
    (UnixMs, [0, MAX_MS], [-1, MAX_MS + 1, True, 0.0, "0"]),
    (Revision, [1, 100], [0, -1, True, 1.0, "1"]),
])
def test_scalar_aliases(alias, good, bad):
    adapter = TypeAdapter(alias)
    for value in good:
        assert adapter.validate_python(value) == value
    for value in bad:
        with pytest.raises(ValidationError):
            adapter.validate_python(value)


@pytest.mark.parametrize("field", ["subject_id", "workspace_id"])
@pytest.mark.parametrize("value", [
    "", "x" * 129, " leading", "trailing ", "a b", "a\tb", "a\nb",
    "a\u00a0b", "a\0b", "a\x1fb", "a\x7fb", "a\x85b", 1, b"owner",
])
def test_owner_rejects_invalid_fields(field, value):
    with pytest.raises(ValidationError):
        OwnerKey(**({"subject_id": "s", "workspace_id": "w"} | {field: value}))


def test_owner_requires_exact_strings_and_accepts_length_boundary():
    class Text(str):
        pass

    with pytest.raises(ValidationError):
        OwnerKey(subject_id=Text("s"), workspace_id="w")
    assert OwnerKey(subject_id="é" * 128, workspace_id="w").subject_id == "é" * 128


@pytest.mark.parametrize("field,value", [
    ("title", "x" * 129), ("prompt", "é" * 12288 + "x"),
    ("model_option_ref", "x" * 257), ("enabled", 1), ("enabled", "true"),
    ("missed_policy", "all"),
] + [(field, value) for field in ("title", "prompt", "model_option_ref")
     for value in ("", " \n\t", "a\0b", "\ud800", 1, b"text")], ids=lambda value: repr(value)[:48])
def test_definition_rejects_invalid_fields(field, value):
    with pytest.raises(ValidationError):
        definition(**{field: value})


def test_timing_forgery_is_revalidated():
    forged = [
        OnceRule(kind="once", at_unix_ms=0).model_copy(update={"at_unix_ms": True}),
        IntervalRule(kind="interval", start_unix_ms=0, interval_seconds=60)
        .model_copy(update={"interval_seconds": 59}),
    ]
    for timing in forged:
        with pytest.raises(ValidationError):
            definition(timing=timing)


def test_record_revalidates_nested_and_record_instances():
    item = definition()
    owner = OwnerKey(subject_id="s", workspace_id="w")
    for updates in [
        {"owner": owner.model_copy(update={"subject_id": "bad owner"})},
        {"definition": item.model_copy(update={"title": ""})},
        {"definition": item.model_copy(update={"enabled": 1})},
        {"definition": item.model_copy(update={"target": item.target.model_copy(
            update={"project_id": "bad"})})},
        {"definition": item.model_copy(update={"timing": item.timing.model_copy(
            update={"at_unix_ms": -1})})},
    ]:
        with pytest.raises(ValidationError):
            record(**updates)
    with pytest.raises(ValidationError):
        ScheduleRecord.model_validate(record().model_copy(update={"revision": True}))


def test_record_timestamp_order_and_required_nullable_due():
    for due in (None, 0, MAX_MS):
        assert record(next_due_unix_ms=due).next_due_unix_ms == due
    with pytest.raises(ValidationError):
        record(updated_at_unix_ms=99)
    data = record().model_dump()
    del data["next_due_unix_ms"]
    with pytest.raises(ValidationError):
        ScheduleRecord.model_validate(data)


@pytest.mark.parametrize("field", ["changed", "removed"])
@pytest.mark.parametrize("value", [0, 1, "false"])
def test_mutation_flags_are_strict(field, value):
    data = dict(schedule_id=ID, revision=1, changed=False, removed=False,
                next_due_unix_ms=None)
    with pytest.raises(ValidationError):
        MutationResult(**(data | {field: value}))


def test_roundtrip_and_unknown_fields():
    models = [OwnerKey(subject_id="s", workspace_id="w"),
              ExistingConversationTarget(kind="existing_conversation",
                                         project_id=ID, conversation_id=ID),
              NewConversationTarget(kind="new_conversation"), definition(), record(),
              MutationResult(schedule_id=ID, revision=1, changed=True,
                             removed=False, next_due_unix_ms=None)]
    for item in models:
        assert type(item).model_validate_json(item.model_dump_json()) == item
        assert type(item).model_validate(item.model_dump()) == item
        for field in ("unexpected", "permission_mode", "approval_override"):
            with pytest.raises(ValidationError):
                type(item).model_validate(item.model_dump() | {field: None})
    assert "prompt" not in models[-1].model_dump()
    data = models[-1].model_dump()
    del data["next_due_unix_ms"]
    with pytest.raises(ValidationError):
        MutationResult.model_validate(data)
