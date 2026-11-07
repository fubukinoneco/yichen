from __future__ import annotations

import hashlib
import json

import pytest
from pydantic import JsonValue

from core.yichen_llm_workbench.v2 import contracts
from core.yichen_llm_workbench.v2.store.events import LedgerEvent


class PayloadOwner(contracts.WorkbenchV2Contract):
    payload: dict[str, JsonValue]


def test_owned_encoding_does_not_thaw_or_revalidate(monkeypatch):
    source = {"nested": [{"text": "\u6613\u8fb0", "values": [True, None, -1, 1.25]}]}
    owner = PayloadOwner(payload=source)
    expected = json.dumps(source, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode()
    source["nested"][0]["values"].append("changed")

    def unexpected(*args, **kwargs):
        pytest.fail("accepted JSON was expanded or revalidated")

    monkeypatch.setattr(contracts, "_thaw_json_containers", unexpected)
    monkeypatch.setattr(contracts._JSON_ADAPTER, "validate_python", unexpected)
    assert contracts.canonical_json_bytes(owner.payload) == expected
    assert contracts.canonical_sha256(owner.payload) == hashlib.sha256(expected).hexdigest()
    monkeypatch.setattr(contracts, "canonical_json_bytes", unexpected)
    assert contracts.canonical_sha256(owner.payload) == hashlib.sha256(expected).hexdigest()


def test_event_reuses_exact_payload_owner_digest(monkeypatch):
    owner = PayloadOwner(payload={"rows": [{"value": 1}]})
    digest = contracts.canonical_sha256(owner.payload)

    def unexpected(*args, **kwargs):
        pytest.fail("event recomputed an already owned payload digest")

    monkeypatch.setattr(contracts, "canonical_json_bytes", unexpected)
    event = LedgerEvent.create(
        event_type="owned.fixture", payload=owner.payload,
        _payload_owner=owner, occurred_at_unix_ms=1,
    )
    assert event.payload is owner.payload
    assert event.payload_sha256 == digest


@pytest.mark.parametrize("invalid", [
    {1: "non-string-key"}, {"invalid": float("nan")},
    {"invalid": float("inf")}, {"invalid": b"bytes"},
    {"invalid": (1, 2)}, {"invalid": object()},
])
def test_freezing_does_not_accept_non_json_values(invalid):
    frozen = contracts._freeze_json_containers(invalid)
    assert not frozen._json_compatible
    with pytest.raises((ValueError, TypeError)):
        contracts.canonical_json_bytes(frozen)


def test_frozen_constructors_own_their_children():
    child = {"values": [1]}
    mapping = contracts._ReadOnlyJsonMapping((("child", child),))
    sequence = contracts._ReadOnlyJsonSequence((child,))
    child["values"].append(2)
    assert contracts.canonical_json_bytes(mapping) == b'{"child":{"values":[1]}}'
    assert contracts.canonical_json_bytes(sequence) == b'[{"values":[1]}]'
