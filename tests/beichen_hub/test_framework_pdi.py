from __future__ import annotations

from datetime import timedelta
import json
from pathlib import Path
import runpy
import zlib

import pytest

from core.beichen_hub.contracts import HubRunStatus, ResponseDeliveryStatus, utc_now
from core.beichen_hub.connectors.framework import FrameworkMessage, FrameworkPdiMessage, _NativePdiAdmission
from core.beichen_hub.delivery import InMemoryResponseOutboxRepository
from core.beichen_hub.framework_channel import FrameworkChannelService
from core.beichen_hub.errors import HUB_STATE_DATABASE_FAILED, HubRuntimeError
from core.beichen_hub.framework_pdi import (
    PDI_ROUTE, PDI_DELIVERY_ADAPTER, digest, publication_for, matches_route, storage_instance,
)
from .test_framework_channel import channel, wait_for, message as legacy_message


def test_rust_public_output_golden_is_original_python_typed_v1_contract():
    repository = Path(__file__).resolve().parents[2]
    generator = repository / 'crates/yichen-server/tests/fixtures/generate_pdi_python_public_output.py'
    fixture = runpy.run_path(str(generator))['build_fixture']()
    stored = json.loads(generator.with_name('pdi_python_public_output_v1.json').read_text(encoding='utf-8'))
    assert stored == fixture
    output = fixture['publication']['output']
    assert output['schema_version'] == output['target']['schema_version'] == output['payload_parts'][0]['schema_version'] == '1.0'
    assert fixture['publication']['output_sha256'] == digest(output)


def pdi_message(**overrides):
    return FrameworkPdiMessage.model_validate({
        "route_version": PDI_ROUTE, "workspace_id": "a" * 32, "host_device_id": "1" * 32,
        "source_workspace_id": "local", "source_device_id": "2" * 32,
        "account_id": "b" * 64, "account_name": "Phone owner", "actor_kind": "user",
        "conversation_id": "c" * 32, "conversation_kind": "direct", "event_id": "d" * 32,
        "text": "native event", "timestamp_ms": 1790670000000, **overrides,
    })


def receive(service, enabled=True):
    current = service.settings.load()
    service.settings.update({"expected_revision": current.revision,
        "group_require_trigger": current.group_require_trigger,
        "group_regex_triggers": current.group_regex_triggers, "join_connected_servers": enabled})


def native_submit(service, message):
    return service.submit_pdi(message, native_pdi_admission=_NativePdiAdmission("f" * 32,message))


def complete(service, processor, **overrides):
    before = len(processor.contexts)
    message = pdi_message(**overrides)
    result = native_submit(service,message)
    assert result["accepted_event_ids"] == [message.event_id]
    wait_for(lambda: len(processor.contexts) > before)
    context = processor.contexts[-1]
    wait_for(lambda: service.application.runtime.get_run(context.run_state.run_id).status == HubRunStatus.COMPLETED)
    return context


def claim(service):
    return service.claim_pdi(workspace_id="a" * 32, host_device_id="1" * 32)["deliveries"]


def receipt(delivery, **overrides):
    publication = delivery["publication"]
    return {"status": "published", "receipt_id": "e" * 32,
        "source_workspace_id": "a" * 32, "source_device_id": "1" * 32,
        **{key: publication[key] for key in ("publication_id", "event_id", "conversation_id", "output_sha256")},
        **overrides}


def settle(service, delivery, status="delivered", **overrides):
    return service.settle_pdi(workspace_id="a" * 32, host_device_id="1" * 32,
        response_id=delivery["response_id"], lease_token=delivery["lease_token"], status=status,
        **overrides)


def test_pdi_default_off_and_legacy_personal_validation_unchanged(channel):
    service, processor, _ = channel
    with pytest.raises(ValueError, match="receiving_disabled"):
        service.submit_pdi(pdi_message())
    assert not processor.contexts and service._history is None
    with pytest.raises(ValueError, match="personal_scope_invalid"):
        FrameworkMessage.model_validate({"workspace_id": "a" * 32, "transport": "personal",
            "account_id": "b" * 64, "account_name": "Phone", "conversation_id": "c" * 32,
            "conversation_kind": "direct", "message_id": "d" * 32, "text": "hello",
            "timestamp_ms": 1790670000000})


def test_pdi_durable_exact_admission_duplicate_conflict_and_source_isolation(channel):
    service, processor, _ = channel
    receive(service)
    first = complete(service, processor)
    replay = native_submit(service,pdi_message())
    assert replay["duplicate"] and replay["accepted_event_ids"] == ["d" * 32]
    assert replay["run_id"] == str(first.run_state.run_id)
    with pytest.raises(ValueError, match="pdi_event_conflict"):
        native_submit(service,pdi_message(text="changed under same native event"))
    assert len(processor.contexts) == 1
    second = complete(service, processor, source_workspace_id="another-source", source_device_id="3" * 32)
    assert first.run_state.run_id != second.run_state.run_id
    record = service.application.runtime.get_run_record(first.run_state.run_id)
    assert record.root_event.metadata["pdi_route"]["source_workspace_id"] == "local"
    assert service._history is None


def test_pdi_submit_reply_lost_retries_original_durable_run(channel):
    service, processor, _ = channel
    receive(service)
    original = service._submit
    def lose_reply(event, **kwargs):
        original(event, **kwargs)
        raise RuntimeError("synthetic lost admission reply")
    service._submit = lose_reply
    with pytest.raises(RuntimeError, match="lost admission"):
        native_submit(service,pdi_message())
    service._submit = original
    assert native_submit(service,pdi_message())["duplicate"] is True
    wait_for(lambda: len(processor.contexts) == 1)
    assert service._history is None


def test_pdi_bot_is_not_user_and_no_channel_role(channel):
    service, processor, _ = channel
    receive(service)
    context = complete(service, processor, actor_kind="bot", account_id="f" * 32,
                       conversation_kind="group", text="@Current bot message")
    assert context.trigger_event.actor.kind.value == "service"
    assert context.trigger_event.actor.external_id == "f" * 32
    assert context.trigger_event.actor.metadata == {"standard_actor_kind": "bot"}
    assert claim(service)[0]["publication"]["output"]["target"]["address"]["account_id"] == "f" * 32
    with pytest.raises(ValueError):
        pdi_message(channel_role_kind="core_administrator")


def test_pdi_legacy_claim_and_settle_cannot_ack_new_route(channel):
    service, processor, _ = channel
    receive(service)
    context = complete(service, processor)
    runtime = service.application.runtime
    original = runtime.inspect_run_responses(context.run_state.run_id)[0]
    assert service.claim("a" * 32) == {"deliveries": []}
    assert service._history is None
    assert runtime.inspect_response(original.response_id).status == ResponseDeliveryStatus.PENDING
    delivery = claim(service)[0]
    with pytest.raises(ValueError, match="pdi_receipt_required"):
        service.settle(response_id=delivery["response_id"], lease_token=delivery["lease_token"], status="delivered")
    assert runtime.inspect_response(original.response_id).status == ResponseDeliveryStatus.LEASED


@pytest.mark.parametrize("codec_name", ["json", "json+zlib"])
def test_pdi_unprepared_corrupted_text_cannot_be_claimed_or_published(channel, codec_name):
    service, processor, _ = channel
    receive(service)
    context = complete(service, processor)
    state = service.application.runtime_state
    row = state._database.read_one("SELECT * FROM response_outbox WHERE run_id=?", (context.run_state.run_id,))
    raw = zlib.decompress(row["payload"]) if row["payload_codec"] == "json+zlib" else bytes(row["payload"])
    changed = raw.replace(b"reply:", b"wrong:", 1)
    assert changed != raw and len(changed) == len(raw)
    assert row["prepared_delivery"] is None
    with state._database.transaction() as connection:
        connection.execute("UPDATE response_outbox SET payload_codec=?,payload=? WHERE response_id=?",
            (codec_name, zlib.compress(changed) if codec_name == "json+zlib" else changed, row["response_id"]))

    with pytest.raises(HubRuntimeError) as captured:
        claim(service)

    assert captured.value.code == HUB_STATE_DATABASE_FAILED
    assert isinstance(captured.value.__cause__, ValueError)
    after = state._database.read_one("SELECT status,attempt_count,lease_id,prepared_delivery,publication_started_at "
        "FROM response_outbox WHERE response_id=?", (row["response_id"],))
    assert tuple(after) == ("pending", 0, None, None, None)


@pytest.mark.parametrize("overrides", [
    {"source_workspace_id": "f" * 32}, {"source_device_id": "f" * 32},
    {"event_id": "f" * 32}, {"conversation_id": "f" * 32},
    {"publication_id": "foreign"}, {"output_sha256": "f" * 64}, {"receipt_id": "foreign"},
])
def test_pdi_only_exact_source_publication_receipt_can_ack(channel, overrides):
    service, processor, _ = channel
    receive(service)
    complete(service, processor)
    delivery = claim(service)[0]
    with pytest.raises(ValueError, match="pdi_receipt_mismatch"):
        settle(service, delivery, receipt=receipt(delivery, **overrides))
    assert service.application.runtime.inspect_response(delivery["response_id"]).status == ResponseDeliveryStatus.LEASED
    assert settle(service, delivery, receipt=receipt(delivery))["status"] == "delivered"


def test_pdi_stop_preserves_original_outbound_and_projection_has_only_public_ids(channel):
    service, processor, _ = channel
    receive(service)
    context = complete(service, processor)
    receive(service, False)
    with pytest.raises(ValueError, match="receiving_disabled"):
        service.submit_pdi(pdi_message(event_id="e" * 32))
    delivery = claim(service)[0]
    public = delivery["publication"]["output"]
    assert public["action_id"].startswith("sout_") and public["case_id"].startswith("run_")
    assert str(context.run_state.run_id) != public["case_id"]
    assert public["metadata"] == {"response_kind": "final", "sequence": 1}
    assert public["target"]["metadata"] == {}
    assert "reply_to_external_message_id" not in public["target"]["address"]
    assert delivery["publication"]["output_sha256"] == digest(public)
    assert settle(service, delivery, receipt=receipt(delivery))["status"] == "delivered"
    assert service._history is None


@pytest.mark.parametrize("cause", ["uncertain", "expired"])
def test_pdi_sqlite_original_outbox_recovers_frozen_output_after_restart(channel, cause):
    service, processor, _ = channel
    receive(service)
    complete(service, processor)
    first = claim(service)[0]
    if cause == "uncertain":
        assert settle(service, first, status="publication_uncertain")["status"] == "publication_uncertain"
    else:
        state = service.application.runtime_state
        with state._database.transaction() as connection:
            connection.execute("UPDATE response_outbox SET lease_expires_at=? WHERE response_id=?",
                ((utc_now() - timedelta(seconds=1)).isoformat(), first["response_id"]))
    # Reopen the original SQLite owner, then reconstruct its adapter. There is
    # no new Run, model submission, message history or additional side database.
    runtime = service.application.runtime
    state = service.application.runtime_state
    runtime.stop()
    state.stop()
    state.start()
    runtime.start()
    restarted = FrameworkChannelService(service.application, data_root=service._data_root,
                                        submit_connector_event=service._submit)
    second = claim(restarted)[0]
    assert second["lease_token"] != first["lease_token"]
    assert second["publication"] == first["publication"]
    with pytest.raises(Exception):
        settle(restarted, first, receipt=receipt(first))
    assert settle(restarted, second, receipt=receipt(second))["status"] == "delivered"
    assert len(processor.contexts) == 1 and restarted._history is None


def test_pdi_in_memory_selector_and_uncertain_recovery_require_preparation(channel):
    service, processor, _ = channel
    receive(service)
    context = complete(service, processor)
    response = service.application.runtime.inspect_run_responses(context.run_state.run_id)[0].response
    repo = InMemoryResponseOutboxRepository()
    repo.enqueue(response, emission_key="one")
    args = dict(adapter="yichen_framework", instance_id="a" * 32, consumer_id="test", lease_seconds=30)
    assert not repo.claim(**args, framework_route="legacy")
    first = repo.claim(**args, framework_route=PDI_ROUTE, framework_host_device_id="1" * 32)[0]
    repo.mark_publication_started(response.response_id, consumer_id="test", lease_id=first.lease_id)
    repo.mark_publication_uncertain(response.response_id, consumer_id="test", lease_id=first.lease_id,
                                    error_code="synthetic")
    assert not repo.claim(**args, framework_route=PDI_ROUTE, framework_host_device_id="1" * 32)
    # Even a malformed or future-version marker cannot fall through to the old
    # transport=personal local-history/delivered shortcut.
    for marker in (None, {"route_version": "pdi.desktop.v2"}, {"route_version": PDI_ROUTE, "actor_kind": []}):
        malformed = response.model_copy(update={"reply_target": response.reply_target.model_copy(
            update={"metadata": {"pdi_route": marker}})})
        assert not matches_route(malformed, "legacy")
        assert not matches_route(malformed, PDI_ROUTE)


def test_pdi_public_sequence_is_exact_android_signed_integer_domain(channel):
    service, processor, _ = channel
    receive(service)
    context = complete(service, processor)
    response = service.application.runtime.inspect_run_responses(context.run_state.run_id)[0].response
    _, publication = publication_for(service.connector,
        response.model_copy(update={"sequence": (1 << 63) - 1}), context.root_event)
    assert publication["output"]["metadata"]["sequence"] == (1 << 63) - 1
    for sequence in (1 << 63, -1, 1.0, True):
        with pytest.raises(ValueError, match="pdi_sequence_invalid"):
            publication_for(service.connector, response.model_copy(update={"sequence": sequence}), context.root_event)


def test_pdi_host_device_selector_never_leases_or_fails_other_source_run(channel):
    service, processor, _ = channel
    receive(service)
    older = complete(service, processor, host_device_id="9" * 32)
    current = complete(service, processor, event_id="e" * 32)
    assert older.trigger_event.session.session_id != current.trigger_event.session.session_id
    older_response = service.application.runtime.inspect_run_responses(older.run_state.run_id)[0]
    current_deliveries = claim(service)
    assert len(current_deliveries) == 1 and current_deliveries[0]["route"]["host_device_id"] == "1" * 32
    assert service.application.runtime.inspect_response(older_response.response_id).status == ResponseDeliveryStatus.PENDING
    older_deliveries = service.claim_pdi(workspace_id="a" * 32, host_device_id="9" * 32)["deliveries"]
    assert len(older_deliveries) == 1 and older_deliveries[0]["route"]["host_device_id"] == "9" * 32


@pytest.mark.parametrize("actor_kind", ["user", "bot"])
@pytest.mark.parametrize("trigger", [False, True])
def test_pdi_group_keeps_original_silent_memory_and_explicit_trigger(channel, actor_kind, trigger):
    service, processor, journal = channel
    receive(service)
    context = complete(service, processor, actor_kind=actor_kind,
        account_id="b" * (64 if actor_kind == "user" else 32), conversation_kind="group",
        text="@Current explicit trigger" if trigger else "silent group memory")
    assert (context.model_visible_information is not None) is trigger
    snapshot = journal.page(limit=10).items[0].envelope.content.inline_snapshot
    assert snapshot["extensions"][0]["value"]["main_prompt_eligible"] is trigger
    assert snapshot["path"]["stable_endpoint"] == "yichen_framework:" + "a" * 32
    assert snapshot["path"]["activity_scope"].startswith(PDI_ROUTE + ":" + "1" * 32 + ":group:")
    assert bool(claim(service)) is trigger
    assert service._history is None


def test_pdi_normalizer_rejects_forged_source_marker_without_loosening_legacy(channel):
    from core.beichen_hub.information_control.adapters import LegacyInboundEventAdapter
    service, processor, _ = channel
    receive(service)
    context = complete(service, processor)
    event = context.root_event
    adapter = LegacyInboundEventAdapter()
    assert adapter.channel_path(event).activity_scope.startswith(PDI_ROUTE)
    for changed in ({"host_device_id": "f" * 32}, {"account_id": "f" * 64},
                    {"conversation_id": "f" * 32}, {"source_workspace_id": "another"}):
        forged = event.model_copy(update={"metadata": {**event.metadata,
            "pdi_route": {**event.metadata["pdi_route"], **changed}}})
        with pytest.raises(ValueError, match="pdi_scope_invalid"):
            adapter.adapt(forged)


def test_pdi_generic_compat_claim_cannot_auto_ack_new_route_or_block_legacy(channel, monkeypatch):
    service, processor, _ = channel
    receive(service)
    context = complete(service, processor)
    runtime = service.application.runtime
    pdi_response = runtime.inspect_run_responses(context.run_state.run_id)[0].response
    unknown = pdi_response.model_copy(update={"response_id": "resp_" + "f" * 32,
        "sequence": pdi_response.sequence + 1, "reply_target": pdi_response.reply_target.model_copy(update={
            "metadata": {**pdi_response.reply_target.metadata, "pdi_route": {
                **pdi_response.reply_target.metadata["pdi_route"], "route_version": "pdi.desktop.v2"}},
        })})
    state = service.application.runtime_state
    state.response_outbox.enqueue(unknown, emission_key="unknown-version")
    legacy = service.submit(legacy_message())
    wait_for(lambda: runtime.get_run(legacy["run_id"]).status == HubRunStatus.COMPLETED)
    legacy_response = runtime.inspect_run_responses(legacy["run_id"])[0].response
    repo = InMemoryResponseOutboxRepository()
    repo.enqueue(pdi_response, emission_key="pdi")
    repo.enqueue(unknown, emission_key="unknown")
    repo.enqueue(legacy_response, emission_key="legacy")
    selected = repo.claim(consumer_id="compat",lease_seconds=30)
    assert [item.response.response_id for item in selected] == [legacy_response.response_id]
    assert repo.inspect(pdi_response.response_id).status == ResponseDeliveryStatus.PENDING
    physical = state._database.read_one("SELECT adapter,instance_id FROM response_outbox WHERE response_id=?",
                                       (pdi_response.response_id,))
    assert tuple(physical) == (PDI_DELIVERY_ADAPTER, storage_instance("a" * 32,"1" * 32))
    plan = state._database.read_all("EXPLAIN QUERY PLAN SELECT response_id FROM response_outbox "
        "WHERE adapter=? AND instance_id=? AND status=? AND next_attempt_at<=? LIMIT 1",
        (PDI_DELIVERY_ADAPTER, physical["instance_id"],"pending",utc_now().isoformat()))
    assert any("idx_response_outbox_claim" in str(row["detail"]) for row in plan)
    decoded = []
    decode = state.response_outbox._decode_response
    def capture(row):
        decoded.append(row["response_id"])
        return decode(row)
    monkeypatch.setattr(state.response_outbox,"_decode_response",capture)
    selected = runtime.get_response_nowait()
    assert selected.response_id == legacy_response.response_id
    assert pdi_response.response_id not in decoded and unknown.response_id not in decoded
    assert runtime.inspect_response(pdi_response.response_id).status == ResponseDeliveryStatus.PENDING
    assert runtime.inspect_response(legacy_response.response_id).status == ResponseDeliveryStatus.DELIVERED
    assert runtime.inspect_response(unknown.response_id).status == ResponseDeliveryStatus.PENDING
    assert runtime.inspect_response(pdi_response.response_id).response.reply_target.adapter == "yichen_framework"
    assert runtime.inspect_response(pdi_response.response_id).response.reply_target.instance_id == "a" * 32
    assert len(claim(service)) == 1
