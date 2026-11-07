from __future__ import annotations

import copy
import hashlib
import json

import pytest
from pydantic import JsonValue, ValidationError, model_validator

from core.yichen_llm_workbench.v2 import contracts
from core.yichen_llm_workbench.v2.store import LedgerEvent, LedgerTransaction
from core.yichen_llm_workbench.v2.store import events as event_module, records


def _event(**updates) -> LedgerEvent:
    fields = dict(
        event_id="event-prepared",
        event_type="prepared.fixture",
        task_execution_id="task-prepared",
        payload={"nested": [{"values": [None, True, False, 0, -2, 1.5]}],
                 "text": "quoted \"value\"\n\u6613\u8fb0", "empty": {}},
        occurred_at_unix_ms=1,
    )
    fields.update(updates)
    return LedgerEvent.create(**fields)


def _metadata(**updates) -> dict:
    fields = dict(
        ledger_id="task-prepared",
        ledger_kind="task",
        sequence=1,
        previous_transaction_sha256=None,
        generation=0,
        idempotency_key="prepared-command",
        committed_at_unix_ms=2,
    )
    fields.update(updates)
    return fields


def _encode(value) -> bytes:
    return json.dumps(
        value, ensure_ascii=False, sort_keys=True,
        separators=(",", ":"), allow_nan=False,
    ).encode("utf-8")


def _digest(value) -> str:
    return hashlib.sha256(_encode(value)).hexdigest()


def test_event_factory_encodes_payload_once_and_freezes_input(monkeypatch) -> None:
    calls = []
    original = contracts.canonical_json_bytes

    def tracked(value):
        calls.append(value)
        return original(value)

    payload = {"nested": [1, {"value": "original"}]}
    monkeypatch.setattr(contracts, "canonical_json_bytes", tracked)
    event = _event(payload=payload)

    assert len(calls) == 1
    assert event.payload_sha256 == _digest(payload)
    payload["nested"][1]["value"] = "changed"
    assert event.payload["nested"][1]["value"] == "original"
    with pytest.raises(TypeError):
        event.payload["nested"][1]["value"] = "changed"


@pytest.mark.parametrize("updates", [
    {"event_type": "INVALID"},
    {"occurred_at_unix_ms": -1},
    {"payload": {"non_finite": float("nan")}},
    {"payload": {"non_json": object()}},
])
def test_event_factory_still_validates_fields_and_finite_json(updates) -> None:
    with pytest.raises((ValidationError, ValueError)):
        _event(**updates)


def test_event_factory_still_rejects_duplicate_artifact_references() -> None:
    artifact = contracts.ArtifactRef(
        artifact_ref="artifact-prepared", sha256="a" * 64,
        media_type="application/json", size_bytes=2,
    )
    with pytest.raises(ValidationError, match="artifact references must be unique"):
        _event(artifact_refs=(artifact, artifact))


def test_preparation_encodes_event_body_once_and_reuses_canonical_fragments(
    monkeypatch,
) -> None:
    event = _event()
    encodings = []
    event_dumps = []
    transaction_dumps = []
    original_encode = contracts.canonical_json_bytes
    original_event_dump = LedgerEvent.model_dump
    original_transaction_dump = LedgerTransaction.model_dump

    def tracked_encode(value):
        encodings.append(value)
        return original_encode(value)

    def tracked_event_dump(self, *args, **kwargs):
        event_dumps.append(self)
        return original_event_dump(self, *args, **kwargs)

    def tracked_transaction_dump(self, *args, **kwargs):
        transaction_dumps.append(kwargs)
        return original_transaction_dump(self, *args, **kwargs)

    monkeypatch.setattr(contracts, "canonical_json_bytes", tracked_encode)
    monkeypatch.setattr(records, "canonical_json_bytes", tracked_encode)
    monkeypatch.setattr(LedgerEvent, "model_dump", tracked_event_dump)
    monkeypatch.setattr(LedgerTransaction, "model_dump", tracked_transaction_dump)

    events = records._prepare_ledger_events((event,))
    prepared = records._prepare_ledger_transaction(
        prepared_events=events, **_metadata(),
    )

    assert len(encodings) == 1
    assert isinstance(encodings[0], contracts._ReadOnlyJsonSequence)
    assert event_dumps == [event]
    assert transaction_dumps == [{"mode": "json", "exclude": {"events", "transaction_sha256"}}]
    assert prepared.transaction.events[0] is event
    assert prepared.idempotency_payload_sha256 == events.idempotency_payload_sha256
    assert prepared.transaction_sha256 == prepared.transaction.transaction_sha256
    assert events.encoded in prepared.encoded
    assert isinstance(events.encoded, bytes)


def test_prepared_wire_matches_legacy_digest_recipe_and_public_creation() -> None:
    event = _event()
    event_wire = event.model_dump(mode="json")
    fingerprint = _digest([event_wire])
    wire = {"schema_version": "2.0", **_metadata(),
            "events": [event_wire], "idempotency_payload_sha256": fingerprint}
    wire["transaction_sha256"] = _digest(wire)
    expected = _encode(wire)

    prepared = records._prepare_ledger_transaction(
        prepared_events=records._prepare_ledger_events((event,)), **_metadata(),
    )
    public = LedgerTransaction.create(
        events=(event,), idempotency_payload_sha256=fingerprint, **_metadata(),
    )

    assert prepared.encoded == expected == public.encoded()
    assert LedgerTransaction.model_validate_json(expected).encoded() == expected
    assert not any(isinstance(value, bytes) for value in prepared.transaction.__dict__.values())


@pytest.mark.parametrize("field", ["idempotency_payload_sha256", "transaction_sha256"])
def test_prepared_wire_cold_validation_still_rejects_bad_digest(field) -> None:
    prepared = records._prepare_ledger_transaction(
        prepared_events=records._prepare_ledger_events((_event(),)), **_metadata(),
    )
    wire = json.loads(prepared.encoded)
    wire[field] = "0" * 64
    with pytest.raises(ValidationError, match="digest does not match"):
        LedgerTransaction.model_validate_json(_encode(wire))


@pytest.mark.parametrize("updates", [
    {"sequence": 1, "previous_transaction_sha256": "a" * 64},
    {"sequence": 2, "previous_transaction_sha256": None},
    {"generation": -1},
    {"committed_at_unix_ms": -1},
    {"idempotency_key": "has space"},
    {"ledger_kind": "INVALID"},
])
def test_preparation_preserves_field_and_relationship_validation(updates) -> None:
    with pytest.raises(ValidationError):
        records._prepare_ledger_transaction(
            prepared_events=records._prepare_ledger_events((_event(),)),
            **_metadata(**updates),
        )


@pytest.mark.parametrize("case", ["empty", "duplicate", "too_many", "list"])
def test_preparation_preserves_event_collection_constraints(case) -> None:
    event = _event()
    events = {"empty": (), "duplicate": (event, event),
              "too_many": (event,) * 2049, "list": [event]}[case]
    with pytest.raises(ValidationError):
        records._prepare_ledger_transaction(
            prepared_events=records._prepare_ledger_events(events), **_metadata(),
        )


def test_public_create_still_checks_supplied_fingerprint() -> None:
    with pytest.raises(ValidationError, match="idempotency payload digest"):
        LedgerTransaction.create(
            events=(_event(),), idempotency_payload_sha256="0" * 64, **_metadata(),
        )


def test_preparation_revalidates_unaccepted_constructed_event_fields() -> None:
    event = _event()
    fields = event.model_dump(mode="python")
    fields["occurred_at_unix_ms"] = -1
    unaccepted = LedgerEvent.model_construct(**fields)
    with pytest.raises(ValidationError, match="occurred_at_unix_ms"):
        records._prepare_ledger_events((unaccepted,))


def test_preparation_rejects_event_subclass_fields_outside_durable_schema() -> None:
    class ExtendedEvent(LedgerEvent):
        extension: str = "not-in-ledger-event-schema"

    extended = ExtendedEvent.model_validate_json(contracts.canonical_json_bytes(_event()))
    with pytest.raises(ValidationError, match="Extra inputs are not permitted"):
        records._prepare_ledger_events((extended,))


def test_model_copy_cannot_reuse_prepared_digest_after_changes() -> None:
    event = _event()
    prepared = records._prepare_ledger_transaction(
        prepared_events=records._prepare_ledger_events((event,)), **_metadata(),
    )
    with pytest.raises(ValidationError, match="event payload digest"):
        event.model_copy(update={"payload": {"changed": True}})
    with pytest.raises(ValidationError, match="ledger transaction digest"):
        prepared.transaction.model_copy(update={"committed_at_unix_ms": 3})
    with pytest.raises(ValidationError, match="committed_at_unix_ms"):
        prepared.transaction.model_copy(update={"committed_at_unix_ms": -1})
    assert prepared.transaction.model_copy().encoded() == prepared.encoded


def test_unrelated_context_does_not_authorize_digest_generation() -> None:
    event_wire = _event().model_dump(mode="python")
    event_wire["payload_sha256"] = "0" * 64
    with pytest.raises(ValidationError, match="event payload digest"):
        LedgerEvent.model_validate(event_wire, context={"prepare": True})
    prepared = records._prepare_ledger_transaction(
        prepared_events=records._prepare_ledger_events((_event(),)), **_metadata(),
    )
    wire = copy.deepcopy(json.loads(prepared.encoded))
    wire["transaction_sha256"] = "0" * 64
    with pytest.raises(ValidationError, match="ledger transaction digest"):
        LedgerTransaction.model_validate_json(_encode(wire), context={"prepare": True})


def test_creation_context_is_bound_to_exact_validation_target() -> None:
    event = _event()
    event_wire = event.model_dump(mode="python")
    event_wire["payload_sha256"] = "0" * 64
    with pytest.raises(ValidationError, match="event payload digest"):
        LedgerEvent.model_validate(
            event_wire, context=event_module._EventCreationContext(target=event),
        )
    prepared_events = records._prepare_ledger_events((event,))
    prepared = records._prepare_ledger_transaction(
        prepared_events=prepared_events, **_metadata(),
    )
    wire = json.loads(prepared.encoded)
    wire["transaction_sha256"] = "0" * 64
    with pytest.raises(ValidationError, match="ledger transaction digest"):
        LedgerTransaction.model_validate_json(
            _encode(wire),
            context=records._TransactionCreationContext(
                target=prepared.transaction, prepared_events=prepared_events,
            ),
        )


def test_model_copy_shares_unchanged_containers_but_validates_changes(monkeypatch):
    class Owned(contracts.WorkbenchV2Contract):
        payload: dict[str, JsonValue]
        count: int

        @model_validator(mode="after")
        def consistent(self):
            if self.count != self.payload["required"]:
                raise ValueError("count and payload disagree")
            return self

    source = Owned(payload={"required": 1, "rows": [{"values": [1, 2, 3]}]}, count=1)
    thawed = []
    original = contracts._thaw_json_containers

    def tracked(value):
        thawed.append(value)
        return original(value)

    monkeypatch.setattr(contracts, "_thaw_json_containers", tracked)
    copied = source.model_copy(update={"count": 1})
    assert copied is not source and copied.payload is source.payload
    assert thawed == []
    with pytest.raises(ValidationError, match="disagree"):
        source.model_copy(update={"count": 2})
    changed = {"required": 2, "rows": []}
    successor = source.model_copy(update={"count": 2, "payload": changed})
    changed["rows"].append("outside mutation")
    assert list(successor.payload["rows"]) == []
    assert source.payload["required"] == 1
    with pytest.raises(ValidationError):
        source.model_copy(update={"payload": {"required": object()}})
    unaccepted = Owned.model_construct(payload={"required": 1}, count=-1)
    with pytest.raises(ValidationError, match="disagree"):
        unaccepted.model_copy()


def test_domain_fact_handoff_does_not_rebuild_accepted_payload(monkeypatch):
    from core.yichen_llm_workbench.v2.lifecycle import (
        DomainMutationFact, _domain_fact_event, _domain_fact_record,
    )

    fact = DomainMutationFact(
        event_type="prepared.fixture", payload={"nested": [{"values": [1, 2, 3]}]},
    )
    rebuilt = []
    freeze = contracts._freeze_json_containers

    def tracked(value):
        if type(value) in (dict, list):
            rebuilt.append(value)
        return freeze(value)

    monkeypatch.setattr(contracts, "_freeze_json_containers", tracked)
    event = _domain_fact_event(fact, occurred_at_unix_ms=1)
    record = _domain_fact_record(
        fact, transaction_sequence=1, transaction_sha256="a" * 64,
        generation=0, event_index=0, event_id=event.event_id, occurred_at_unix_ms=1,
    )
    assert event.payload is fact.payload is record.payload
    assert event.payload_sha256 == record.payload_sha256
    assert rebuilt == []
    with pytest.raises(ValidationError):
        _domain_fact_event(fact, occurred_at_unix_ms=-1)
    invalid = DomainMutationFact.model_construct(
        event_type="prepared.fixture", payload={"invalid": object()}, artifact_refs=(),
    )
    with pytest.raises(ValidationError):
        _domain_fact_event(invalid, occurred_at_unix_ms=1)
