from __future__ import annotations

import copy

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.v2.contracts import (
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.store import LedgerEvent, LedgerTransaction


def _wire_transaction() -> dict:
    events = [
        LedgerEvent.create(
            event_id=f"event-validation-{index}",
            event_type="validation.fixture",
            task_execution_id="task-validation",
            payload={
                "nested": [{"values": [None, True, False, 0, -2, 1.5]}],
                "text": "quoted \"value\"\n\u6613\u8fb0",
                "empty": {},
            },
            occurred_at_unix_ms=index,
        ).model_dump(mode="json")
        for index in range(2)
    ]
    wire = {
        "schema_version": "2.0",
        "ledger_id": "ledger-validation",
        "ledger_kind": "task",
        "sequence": 1,
        "previous_transaction_sha256": None,
        "generation": 0,
        "idempotency_key": "validation-fixture",
        "idempotency_payload_sha256": canonical_sha256(events),
        "events": events,
        "committed_at_unix_ms": 2,
    }
    wire["transaction_sha256"] = canonical_sha256(wire)
    return wire


def test_validation_preserves_wire_bytes_and_immutable_input() -> None:
    wire = _wire_transaction()
    original = copy.deepcopy(wire)
    encoded = canonical_json_bytes(wire)

    transaction = LedgerTransaction.model_validate_json(encoded)

    assert wire == original
    assert transaction.encoded() == encoded
    assert LedgerTransaction.model_validate_json(encoded).encoded() == encoded
    wire["events"][0]["payload"]["nested"][0]["values"].append("changed")
    assert transaction.encoded() == encoded
    with pytest.raises(TypeError):
        transaction.events[0].payload["new"] = "changed"


def test_validation_serializes_nested_events_only_once(monkeypatch) -> None:
    wire = _wire_transaction()
    original = LedgerTransaction.model_dump
    calls = []

    def tracked_dump(self, *args, **kwargs):
        calls.append(self.ledger_id)
        return original(self, *args, **kwargs)

    def redundant_event_dump(*args, **kwargs):
        raise AssertionError("events were separately serialized a second time")

    monkeypatch.setattr(LedgerTransaction, "model_dump", tracked_dump)
    monkeypatch.setattr(LedgerEvent, "model_dump", redundant_event_dump)

    LedgerTransaction.model_validate_json(canonical_json_bytes(wire))

    assert calls == ["ledger-validation"]


@pytest.mark.parametrize(
    ("field", "message"),
    [
        ("idempotency_payload_sha256", "idempotency payload digest"),
        ("transaction_sha256", "ledger transaction digest"),
    ],
)
def test_each_transaction_digest_still_rejects_corruption(field, message) -> None:
    wire = _wire_transaction()
    wire[field] = "0" * 64
    with pytest.raises(ValidationError, match=message):
        LedgerTransaction.model_validate_json(canonical_json_bytes(wire))


def test_event_digest_still_rejects_corruption() -> None:
    wire = _wire_transaction()
    wire["events"][0]["payload"]["text"] = "corrupt"
    with pytest.raises(ValidationError, match="event payload digest"):
        LedgerTransaction.model_validate_json(canonical_json_bytes(wire))


@pytest.mark.parametrize("case", ["duplicate_event", "first_predecessor", "missing_predecessor"])
def test_transaction_shape_checks_are_preserved(case) -> None:
    wire = _wire_transaction()
    if case == "duplicate_event":
        wire["events"][1]["event_id"] = wire["events"][0]["event_id"]
        message = "event IDs must be unique"
    elif case == "first_predecessor":
        wire["previous_transaction_sha256"] = "a" * 64
        message = "first ledger transaction cannot"
    else:
        wire["sequence"] = 2
        message = "non-first ledger transaction requires"
    with pytest.raises(ValidationError, match=message):
        LedgerTransaction.model_validate_json(canonical_json_bytes(wire))
