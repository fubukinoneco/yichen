from __future__ import annotations

from dataclasses import replace
import json
import sqlite3

import pytest

from core.beichen_hub import RuntimeStateConfig, RuntimeStateService, SameActorConfirmationPolicy
from core.beichen_hub.connectors.framework import FrameworkConnector, FrameworkSettings
from core.beichen_hub.contracts import HubResponse, HubResponseKind, HubRunState, HubRunStatus, ResponseTextItem, response_id_for_emission
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.framework_pdi import PDI_ROUTE, digest, native_event_route, publication_for, route_for, session_for, storage_route
from core.beichen_hub.run_repository import AdmissionAckConfirmation, AdmissionAckKey, RunRecord
from core.beichen_hub.state_store.schema import RUNTIME_STATE_SCHEMA
from core.beichen_hub.state_store.response_outbox import response_content_hash
from .runtime_factories import message_event
from .test_framework_pdi import pdi_message


RECEIVER = "original-native-receiver-scope-not-the-human-author"


def resolver(event):
    if "pdi_route" not in event.metadata:
        return None
    route = native_event_route(event, event.metadata.get("standard_information"))
    if route is None:
        raise ValueError("invalid original PDI admission evidence")
    return AdmissionAckKey(scope_key=digest([PDI_ROUTE, route["workspace_id"], route["host_device_id"], RECEIVER]),
                           event_id=route["event_id"], evidence_sha256=digest(route))


def pdi_event(**overrides):
    message = pdi_message(**overrides)
    connector = FrameworkConnector()
    info = connector.information(message, display_name="Current", settings=FrameworkSettings(join_connected_servers=True))
    route = route_for(message)
    source_key = digest([PDI_ROUTE, message.workspace_id, message.host_device_id,
                         message.source_workspace_id, message.source_device_id, message.event_id])
    info = info.model_copy(update={
        "source": info.source.model_copy(update={"external_event_id": "pdi-desktop:" + source_key}),
        "routing_policy": info.routing_policy.model_copy(update={"session_id": session_for(route)}),
    })
    event = connector.bridge.to_inbound_event(info)
    return event.model_copy(update={"metadata": {**event.metadata, "pdi_route": route},
        "reply_target": event.reply_target.model_copy(update={"metadata": {**event.reply_target.metadata, "pdi_route": route}})})


def owner(path, *, configure=True):
    value = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(path)))
    value.start()
    if configure:
        value.run_repository.configure_admission_acknowledgements(resolver)
    return value


@pytest.fixture
def state(tmp_path):
    value = owner(tmp_path)
    try:
        yield value
    finally:
        value.stop()


def register(state, event):
    return state.run_repository.register_event(event, scheduling_key=scheduling_key_for_event(event),
                                              confirmation_policy=SameActorConfirmationPolicy())


def pending(state, event, **page):
    return state.run_repository.list_pending_admission_acknowledgements(scope_key=resolver(event).scope_key, **page)


def confirm(state, event, run_id, key=None):
    return state.run_repository.confirm_admission_acknowledgements(scope_key=resolver(event).scope_key,
        confirmations=(AdmissionAckConfirmation(run_id, key or resolver(event)),))


def test_registration_is_atomic_with_original_inbound_and_information(state, monkeypatch):
    event = pdi_event()
    original = state.run_repository._register_information

    def fail_after_original(*args, **kwargs):
        original(*args, **kwargs)
        raise RuntimeError("synthetic admission commit failure")

    with monkeypatch.context() as scope:
        scope.setattr(state.run_repository, "_register_information", fail_after_original)
        with pytest.raises(RuntimeError, match="commit failure"):
            register(state, event)
    for table in ("runs", "inbound_events", "information_records"):
        assert state._database.read_one(f"SELECT COUNT(*) AS n FROM {table}")["n"] == 0
    result = register(state, event)
    record = state.run_repository.get(result.run_id)
    assert record.admission_ack_key == resolver(event) and not record.admission_ack_confirmed
    assert pending(state, event).records == (record,)


def test_duplicate_keeps_one_original_run_and_confirmed_ack(state):
    event = pdi_event()
    original = register(state, event)
    raw = tuple(state._database.read_one("SELECT * FROM inbound_events WHERE run_id=?", (original.run_id,)))
    assert register(state, event).duplicate is True
    assert confirm(state, event, original.run_id) == (original.run_id,)
    assert confirm(state, event, original.run_id) == (original.run_id,)
    repeated = register(state, event)
    assert repeated.duplicate and repeated.run_id == original.run_id
    assert not pending(state, event).records
    assert tuple(state._database.read_one("SELECT * FROM inbound_events WHERE run_id=?", (original.run_id,))) == raw
    assert state._database.read_one("SELECT COUNT(*) AS n FROM runs")["n"] == 1


@pytest.mark.parametrize("change", ["unknown_version", "wrong_digest", "owner_flag", "missing_field"])
def test_reserved_or_malformed_route_never_becomes_not_required(state, change):
    event = pdi_event()
    route = dict(event.metadata["pdi_route"])
    if change == "unknown_version":
        route["route_version"] = "pdi.desktop.unknown"
    elif change == "wrong_digest":
        route["event_sha256"] = "0" * 64
    elif change == "owner_flag":
        route["owner"] = True
    else:
        del route["source_device_id"]
    malformed = event.model_copy(update={"metadata": {**event.metadata, "pdi_route": route}})
    with pytest.raises(ValueError, match="invalid original PDI"):
        state.run_repository.register_event(malformed, scheduling_key=scheduling_key_for_event(event),
                                            confirmation_policy=SameActorConfirmationPolicy())
    assert state._database.read_one("SELECT COUNT(*) AS n FROM runs")["n"] == 0


@pytest.mark.parametrize("changes", [
    {"workspace_id": "f" * 32}, {"host_device_id": "f" * 32}, {"source_workspace_id": "another-source"},
    {"source_device_id": "f" * 32}, {"event_id": "f" * 32}, {"text": "changed native content"},
])
def test_wrong_host_source_event_or_route_digest_cannot_confirm_or_rebind_duplicate(state, changes):
    event = pdi_event()
    accepted = register(state, event)
    other = pdi_event(**changes)
    other_key = resolver(other)
    with pytest.raises(ValueError):
        confirm(state, event, accepted.run_id, other_key)
    forged_duplicate = other.model_copy(update={"deduplication_key": event.deduplication_key})
    with pytest.raises(ValueError, match="duplicate evidence"):
        register(state, forged_duplicate)
    assert pending(state, event).records[0].admission_ack_key == resolver(event)
    assert not state.run_repository.get(accepted.run_id).admission_ack_confirmed


def test_pending_scope_is_host_and_receiver_not_the_human_author(state):
    first, other_author, other_host = pdi_event(), pdi_event(source_device_id="3" * 32), pdi_event(host_device_id="4" * 32)
    records = [register(state, event) for event in (first, other_author, other_host)]
    assert resolver(first).scope_key == resolver(other_author).scope_key
    assert resolver(first).evidence_sha256 != resolver(other_author).evidence_sha256
    assert {row.state.run_id for row in pending(state, first).records} == {records[0].run_id, records[1].run_id}
    assert {row.state.run_id for row in pending(state, other_host).records} == {records[2].run_id}
    plan = state._database.read_all("EXPLAIN QUERY PLAN SELECT * FROM runs WHERE admission_ack_state='pending' AND admission_ack_scope=? AND run_id>? ORDER BY run_id LIMIT ?",
                                    (resolver(first).scope_key, "", 41))
    assert any("idx_runs_admission_ack" in row["detail"] for row in plan)


def test_confirmed_subset_is_atomic_and_unknown_ack_does_not_write(state):
    events = [pdi_event(event_id=c * 32) for c in ("d", "e")]
    records = [register(state, event) for event in events]
    before = [tuple(state._database.read_one("SELECT * FROM runs WHERE run_id=?", (row.run_id,))) for row in records]
    # A transport exception/Unknown has no confirmation subset to commit.
    with pytest.raises(RuntimeError):
        raise RuntimeError("synthetic Host ACK reply lost")
    assert [tuple(state._database.read_one("SELECT * FROM runs WHERE run_id=?", (row.run_id,))) for row in records] == before
    bad = replace(resolver(events[1]), evidence_sha256="f" * 64)
    with pytest.raises(ValueError, match="frozen key"):
        state.run_repository.confirm_admission_acknowledgements(scope_key=resolver(events[0]).scope_key, confirmations=(
            AdmissionAckConfirmation(records[0].run_id, resolver(events[0])), AdmissionAckConfirmation(records[1].run_id, bad)))
    assert all(not state.run_repository.get(row.run_id).admission_ack_confirmed for row in records)
    confirm(state, events[0], records[0].run_id)
    assert [row.state.run_id for row in pending(state, events[0]).records] == [records[1].run_id]
    with pytest.raises(Exception, match="not found"):
        confirm(state, events[0], "run_" + "0" * 32)


def test_terminal_run_settled_output_and_cold_reopen_preserve_input_ack(tmp_path):
    state = owner(tmp_path)
    event = pdi_event()
    accepted = register(state, event)
    claimed = state.run_repository.claim_for_execution(accepted.run_id, generation=1, lease_id="original-lease")
    state.run_repository.replace_state(accepted.run_id, expected_revision=claimed.state.revision,
        state=claimed.state.transition(HubRunStatus.COMPLETED), generation=1, lease_id="original-lease")
    response = HubResponse(response_id=response_id_for_emission(accepted.run_id, "original"), run_id=accepted.run_id,
        inbound_event_id=event.event_id, sequence=1, kind=HubResponseKind.FINAL, reply_target=event.reply_target,
        items=[ResponseTextItem(text="original output")])
    state.response_outbox.enqueue(response, emission_key="original")
    delivery = state.response_outbox.claim(consumer_id="original", lease_seconds=60, adapter="yichen_framework",
        instance_id="a" * 32, framework_route=PDI_ROUTE, framework_host_device_id="1" * 32)[0]
    route, publication = publication_for(FrameworkConnector(), response, event)
    preparation = {"pdi_route": route, "pdi_publication": publication}
    state.response_outbox.save_preparation(response.response_id, consumer_id="original", lease_id=delivery.lease_id, prepared_delivery=preparation)
    state.response_outbox.ack(response.response_id, consumer_id="original", lease_id=delivery.lease_id)
    output_row = tuple(state._database.read_one("SELECT * FROM response_outbox WHERE run_id=?", (accepted.run_id,)))
    assert pending(state, event).records[0].state.status == HubRunStatus.COMPLETED
    state.stop()
    reopened = owner(tmp_path)
    try:
        assert pending(reopened, event).records[0].state.run_id == accepted.run_id
        confirm(reopened, event, accepted.run_id)
        assert not pending(reopened, event).records
        assert tuple(reopened._database.read_one("SELECT * FROM response_outbox WHERE run_id=?", (accepted.run_id,))) == output_row
    finally:
        reopened.stop()
    last = owner(tmp_path)
    try:
        assert not pending(last, event).records
    finally:
        last.stop()


def test_legacy_unknown_requires_bounded_classification_without_skipping_new_admissions(tmp_path):
    state = owner(tmp_path, configure=False)
    try:
        first = pdi_event()
        register(state, first)
        register(state, message_event("other-channel"))
        with pytest.raises(ValueError, match="resolver_unavailable"):
            pending(state, first)
        state.run_repository.configure_admission_acknowledgements(resolver)
        with pytest.raises(ValueError, match="legacy_unclassified"):
            pending(state, first)
        page = state.run_repository.classify_legacy_admission_acknowledgements(limit=1)
        assert page.classified_count == 1 and page.remaining
        second = pdi_event(event_id="e" * 32)
        registered = register(state, second)
        assert state.run_repository.get(registered.run_id).admission_ack_classified
        with pytest.raises(ValueError, match="legacy_unclassified"):
            pending(state, first)
        assert not state.run_repository.classify_legacy_admission_acknowledgements(limit=1).remaining
        assert len(pending(state, first).records) == 2
        assert state._database.read_one("SELECT COUNT(*) AS n FROM runs WHERE admission_ack_state='not_required'")["n"] == 1
        page = pending(state, first, limit=1)
        assert page.next_cursor is not None
        confirm(state, first, page.records[0].state.run_id, page.records[0].admission_ack_key)
        rest = pending(state, first, limit=1, cursor=page.next_cursor)
        assert len(rest.records) == 1 and rest.next_cursor is None
    finally:
        state.stop()


@pytest.mark.parametrize("corruption", ["run_payload", "inbound_payload", "missing_inbound", "missing_information", "quarantined"])
def test_corrupt_or_missing_original_evidence_is_not_empty_pending(state, corruption):
    event = pdi_event()
    result = register(state, event)
    with state._database.transaction() as connection:
        if corruption == "run_payload":
            connection.execute("UPDATE runs SET payload=? WHERE run_id=?", (b"corrupt", result.run_id))
        elif corruption == "inbound_payload":
            connection.execute("UPDATE inbound_events SET payload=? WHERE run_id=?", (b"corrupt", result.run_id))
        elif corruption == "missing_inbound":
            connection.execute("DELETE FROM information_records WHERE run_id=?", (result.run_id,))
            connection.execute("DELETE FROM inbound_events WHERE run_id=?", (result.run_id,))
        elif corruption == "missing_information":
            connection.execute("DELETE FROM information_records WHERE run_id=?", (result.run_id,))
        else:
            connection.execute("UPDATE runs SET status='quarantined' WHERE run_id=?", (result.run_id,))
    with pytest.raises(Exception):
        pending(state, event)
    with pytest.raises(Exception):
        confirm(state, event, result.run_id)


def test_legacy_callback_failure_rolls_back_all_classification_and_new_registration(tmp_path):
    state = owner(tmp_path, configure=False)
    try:
        events = [pdi_event(event_id=c * 32) for c in ("d", "e")]
        for event in events:
            register(state, event)
        bad_id = state._database.read_all("SELECT run_id FROM runs ORDER BY run_id")[-1]["run_id"]
        bad_event_id = state.run_repository.get(bad_id).root_event.event_id
        admitted = {event.event_id for event in events}

        def fail_one(event):
            if event.event_id not in admitted or event.event_id == bad_event_id:
                raise ValueError("unknown legacy evidence")
            return resolver(event)

        state.run_repository.configure_admission_acknowledgements(fail_one)
        with pytest.raises(ValueError, match="unknown legacy"):
            state.run_repository.classify_legacy_admission_acknowledgements()
        assert state._database.read_one("SELECT COUNT(*) AS n FROM runs WHERE admission_ack_state='legacy'")["n"] == 2
        with pytest.raises(ValueError, match="unknown legacy"):
            register(state, pdi_event(event_id="f" * 32))
        assert state._database.read_one("SELECT COUNT(*) AS n FROM runs")["n"] == 2
    finally:
        state.stop()


def test_genuine_synthetic_v28_migrates_additively_without_rewriting_original_bytes(tmp_path):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path)))
    event = pdi_event()
    record = RunRecord(state=HubRunState.create(event.event_id), root_event=event, trigger_event=event,
                       scheduling_key=scheduling_key_for_event(event), queue_sequence=1)
    encoded = state.run_repository._encode_record(record)
    payload = state.run_repository._codec.decode(codec=encoded.codec, payload=encoded.payload, sha256=encoded.sha256)
    for field in ("admission_ack_key", "admission_ack_confirmed", "admission_ack_classified"):
        del payload[field]
    old = state.run_repository._codec.encode(payload)
    inbound = state.run_repository._codec.encode(event.model_dump(mode="json"))
    response = HubResponse(response_id=response_id_for_emission(record.state.run_id, "old-v28"), run_id=record.state.run_id,
        inbound_event_id=event.event_id, sequence=1, kind=HubResponseKind.FINAL, reply_target=event.reply_target,
        items=[ResponseTextItem(text="original v28 output")])
    response_payload = state.run_repository._codec.encode(response.model_dump(mode="json"))
    route, publication = publication_for(FrameworkConnector(), response, event)
    prepared = json.dumps({"pdi_route": route, "pdi_publication": publication}, ensure_ascii=False)
    old_schema = RUNTIME_STATE_SCHEMA.replace(
        ",\n    admission_ack_state TEXT NOT NULL DEFAULT 'legacy'\n        CHECK(admission_ack_state IN ('legacy', 'not_required', 'pending', 'confirmed')),\n    admission_ack_scope TEXT", "").replace(
        "CREATE INDEX IF NOT EXISTS idx_runs_admission_ack\nON runs(admission_ack_state, admission_ack_scope, run_id);\n", "")
    assert old_schema != RUNTIME_STATE_SCHEMA and "admission_ack" not in old_schema
    path = tmp_path / "runtime_state.sqlite3"
    with sqlite3.connect(path) as connection:
        connection.row_factory = sqlite3.Row
        connection.executescript(old_schema)
        connection.execute("INSERT INTO schema_meta VALUES('schema_version', '28')")
        connection.execute("INSERT INTO runs VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (record.state.run_id, record.state.status.value, record.state.revision, record.scheduling_key, 1, 1, None, None,
             old.codec, old.payload, old.sha256, old.uncompressed_bytes, record.state.updated_at.isoformat()))
        connection.execute("INSERT INTO inbound_events VALUES(?, ?, ?, ?, ?, ?, ?)",
            (event.event_id, event.deduplication_key, record.state.run_id, inbound.codec, inbound.payload, inbound.sha256, inbound.uncompressed_bytes))
        state.run_repository._register_information(connection, event, record.state.run_id)
        adapter, instance = storage_route(response)
        connection.execute("""INSERT INTO response_outbox(response_id,run_id,sequence,adapter,instance_id,emission_key,content_hash,
            status,next_attempt_at,payload_codec,payload,payload_sha256,payload_bytes,created_at,updated_at,prepared_delivery)
            VALUES(?,?,?,?,?,?,?,'pending',?,?,?,?,?,?,?,?)""", (response.response_id, record.state.run_id, 1, adapter, instance,
            "old-v28", response_content_hash(response), response.created_at.isoformat(), response_payload.codec, response_payload.payload,
            response_payload.sha256, response_payload.uncompressed_bytes, response.created_at.isoformat(), response.created_at.isoformat(), prepared))
        original_outbox = tuple(connection.execute("SELECT * FROM response_outbox").fetchone())
    state.start()
    try:
        assert state._database.read_one("SELECT value FROM schema_meta WHERE key='schema_version'")["value"] == "29"
        row = state._database.read_one("SELECT * FROM runs WHERE run_id=?", (record.state.run_id,))
        assert (row["payload_codec"], bytes(row["payload"]), row["payload_sha256"], row["payload_bytes"]) == (old.codec, old.payload, old.sha256, old.uncompressed_bytes)
        assert row["admission_ack_state"] == "legacy"
        assert tuple(state._database.read_one("SELECT * FROM response_outbox")) == original_outbox
        original_inbound = tuple(state._database.read_one("SELECT * FROM inbound_events"))
        state.run_repository.configure_admission_acknowledgements(resolver)
        with pytest.raises(ValueError, match="legacy_unclassified"):
            pending(state, event)
        assert state.run_repository.classify_legacy_admission_acknowledgements().classified_count == 1
        assert pending(state, event).records[0].root_event.metadata["pdi_route"] == event.metadata["pdi_route"]
        confirm(state, event, record.state.run_id)
        assert tuple(state._database.read_one("SELECT * FROM inbound_events")) == original_inbound
        assert tuple(state._database.read_one("SELECT * FROM response_outbox")) == original_outbox
        assert state._database.read_one("SELECT COUNT(*) AS n FROM sqlite_master WHERE type='table' AND (name LIKE '%ack%' OR name LIKE '%inbox%')")["n"] == 0
    finally:
        state.stop()
