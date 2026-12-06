from __future__ import annotations

from copy import deepcopy
import hashlib
import json
from pathlib import Path
import runpy

import pytest

from core.beichen_hub.connectors.framework import (
    FrameworkConnector, FrameworkMessage, FrameworkNativeServerMessage,
    FrameworkNativeServerMessageV2, FrameworkSettings, _NativeServerAdmission,
)
from core.beichen_hub.contracts import HubRunStatus
from core.beichen_hub.framework_channel import _internal_framework_account
from .test_framework_channel import (
    channel, configure_wait, message, response_payload, scope, wait_for,
)


def creator_payload(**overrides):
    person, device = "a" * 64, "b" * 32
    principal = hashlib.sha256(b"yichen.native-device-principal.v1\0" + person.encode()
                               + b"\0" + device.encode()).hexdigest()
    return {
        **message().model_dump(), "actor_kind": "user", "account_id": principal,
        "origin": {"version": 1, "kind": "server", "server_id": "3" * 32,
            "workspace_id": "a" * 32, "actor_ref": "b" * 32,
            "verified_native_owner": {"person_id": person, "device_id": device,
                "source_workspace_id": "1" * 32, "native_principal_id": principal},
            "source_ref": None},
        **overrides,
    }


def creator_message(**overrides):
    return FrameworkNativeServerMessage.model_validate(creator_payload(**overrides))


def creator_payload_v2(**overrides):
    payload = creator_payload()
    payload["origin"]["version"] = 2
    payload["account_id"] = payload["origin"]["verified_native_owner"]["person_id"]
    return {**payload, **overrides}


def test_native_origin_v2_is_explicit_person_data_and_retains_original_member_route():
    payload = creator_payload_v2()
    native = FrameworkNativeServerMessageV2.model_validate(payload)
    info = FrameworkConnector().information(native, display_name="Current", settings=FrameworkSettings())
    event = FrameworkConnector().bridge.to_inbound_event(info)
    assert event.actor.external_id == payload["origin"]["verified_native_owner"]["person_id"]
    assert event.source.adapter == "yichen_framework" and info.source.channel == "server"
    assert _internal_framework_account(event) == payload["origin"]["actor_ref"]
    assert event.metadata["standard_information"]["metadata"]["authenticated_server_origin"]["version"] == 2
    assert "native_proof_ref" not in json.dumps(event.model_dump(mode="json"))
    with pytest.raises(ValueError):
        FrameworkNativeServerMessage.model_validate(payload)
    with pytest.raises(ValueError):
        FrameworkNativeServerMessageV2.model_validate(creator_payload())
    with pytest.raises(ValueError):
        FrameworkMessage.model_validate(payload)


@pytest.mark.parametrize("path,value", [
    (("origin", "version"), True), (("origin", "version"), "2"), (("origin", "version"), 3),
    (("actor_kind",), "bot"), (("account_id",), creator_payload()["account_id"]),
    (("origin", "verified_native_owner", "native_principal_id"), "e" * 64),
    (("origin", "owner"), True), (("native_proof_ref",), "e" * 32),
])
def test_native_origin_v2_rejects_dual_identity_and_untrusted_body_authority(path, value):
    payload = creator_payload_v2()
    target = payload
    for key in path[:-1]:
        target = target[key]
    target[path[-1]] = value
    with pytest.raises(ValueError):
        FrameworkNativeServerMessageV2.model_validate(payload)


def test_native_v2_command_requires_private_admission_parameter_not_metadata(channel):
    service, processor, _ = channel
    original_submit, admissions = service._submit, []

    def submit(event, *, native_server_admission=None):
        assert isinstance(native_server_admission, _NativeServerAdmission)
        admissions.append(native_server_admission)
        assert native_server_admission.proof_ref not in json.dumps(event.model_dump(mode="json"))
        return original_submit(event)

    service._submit = submit
    payload = creator_payload_v2()
    with pytest.raises(ValueError, match="version_invalid"):
        service.handle("framework.server.message.submit", payload)
    with pytest.raises(ValueError, match="authority_required"):
        service.submit(FrameworkNativeServerMessageV2.model_validate(payload))
    submitted = service.handle("framework.server.message.submit", {
        "message": payload, "native_proof_ref": "6" * 32,
    })
    root = service.application.runtime.get_run_record(submitted["run_id"]).root_event
    assert root.actor.external_id == payload["account_id"]
    assert _internal_framework_account(root) == "b" * 32
    assert root.source.adapter == "yichen_framework"
    assert admissions[0].message.origin.version == 2


def test_native_v2_retry_keeps_original_v1_admitted_identity_and_run(channel):
    service, processor, _ = channel
    configure_wait(processor)
    old = service.handle("framework.server.message.submit", creator_payload())
    wait_for(lambda: service.application.runtime.get_run(old["run_id"]).pending_interaction is not None)
    frozen = service.application.runtime.get_run_record(old["run_id"]).root_event.model_dump(mode="json")
    original_submit = service._submit
    service._submit = lambda event, *, native_server_admission: original_submit(event)
    retry = service.handle("framework.server.message.submit", {
        "message": creator_payload_v2(), "native_proof_ref": "6" * 32,
    })
    assert retry["duplicate"] and retry["run_id"] == old["run_id"]
    assert service.application.runtime.get_run_record(old["run_id"]).root_event.model_dump(mode="json") == frozen
    assert frozen["actor"]["external_id"] == creator_payload()["account_id"]
    assert len(processor.contexts) == 1


def test_creator_public_identity_keeps_server_namespace_and_internal_member_without_privilege():
    payload = creator_message(channel_role_id="core_administrator", channel_role_label="Creator",
                              channel_role_kind="core_administrator")
    info = FrameworkConnector().information(payload, display_name="Current", settings=FrameworkSettings())
    event = FrameworkConnector().bridge.to_inbound_event(info)
    assert info.source.channel == "server"
    assert info.actor.kind.value == "user" and info.actor.external_id == payload.account_id
    assert info.target.address["account_id"] == payload.account_id
    assert info.target.address["transport"] == "server"
    assert info.target.address["workspace_id"] == "a" * 32
    assert info.actor.metadata == {"channel_role": "Creator", "channel_role_id": "core_administrator",
                                   "channel_role_kind": "core_administrator"}
    assert info.source.external_event_id == f"{'a' * 32}:{'b' * 32}:{'d' * 32}"
    assert _internal_framework_account(event) == "b" * 32
    assert "administrative_identity" not in info.actor.metadata
    assert "owner" not in info.actor.metadata
    assert len(creator_message(text="\U0001f600" * 4000).text) == 4000


@pytest.mark.parametrize("path,value", [
    (("transport",), "personal"), (("actor_kind",), "bot"), (("account_id",), "b" * 32),
    (("origin", "workspace_id"), "e" * 32), (("origin", "verified_native_owner"), None),
    (("origin", "verified_native_owner", "native_principal_id"), "a" * 64),
    (("origin", "verified_native_owner", "source_workspace_id"), "bad workspace"),
    (("origin", "source_ref"), {"software_id": "beichen"}), (("origin", "owner"), True),
    (("origin", "verified_native_owner", "owner"), True), (("channel_role_kind",), "member"),
])
def test_new_creator_dto_rejects_wrong_scope_formula_bot_and_unknown_fields(path, value):
    payload = creator_payload()
    target = payload
    for key in path[:-1]:
        target = target[key]
    target[path[-1]] = value
    with pytest.raises(ValueError):
        FrameworkNativeServerMessage.model_validate(payload)


def test_legacy_server_dto_never_accepts_64_or_origin_and_owner_role_alone_stays_32():
    payload = creator_payload()
    with pytest.raises(ValueError):
        FrameworkMessage.model_validate(payload)
    payload.pop("origin")
    with pytest.raises(ValueError, match="server_scope_invalid"):
        FrameworkMessage.model_validate(payload)
    ordinary = message(channel_role_id="owner", channel_role_label="Owner",
                       channel_role_kind="core_administrator")
    event = FrameworkConnector().bridge.to_inbound_event(FrameworkConnector().information(
        ordinary, display_name="Current", settings=FrameworkSettings()))
    assert event.actor.external_id == _internal_framework_account(event) == "b" * 32


@pytest.mark.parametrize("native_creator", [False, True])
def test_new_creator_and_old_member_runs_keep_original_member_read_control_and_receipt(channel, native_creator):
    service, processor, _ = channel
    configure_wait(processor)
    submitted = (service.handle("framework.server.message.submit", creator_payload()) if native_creator
                 else service.handle("framework.message.submit", message().model_dump()))
    run_id = submitted["run_id"]
    wait_for(lambda: service.application.runtime.get_run(run_id).pending_interaction is not None)
    initial = service.claim("a" * 32)["deliveries"]
    assert len(initial) == 1
    # Server transport must settle the question before the same run's later reply.
    question = initial[0]
    assert question["conversation_id"] == "c" * 32
    assert service.handle("framework.responses.settle", {
        "response_id": question["response_id"], "lease_token": question["lease_token"],
        "status": "delivered", "segments": [
            {"ordinal": segment["ordinal"],
             "platform_message_id": f"synthetic-question-{segment['ordinal']}"}
            for segment in question["segments"]],
    })["status"] == "delivered"
    observed = service.observe(**scope(), request_ids=["d" * 32])["framework_runs"]
    run = next(item for item in observed if item["run_id"] == run_id)
    root = service.application.runtime.get_run_record(run_id).root_event
    assert root.actor.external_id == (creator_payload()["account_id"] if native_creator else "b" * 32)
    links = service.history.framework_runs(workspace_id="a" * 32, account_id="b" * 32,
        conversation_id="c" * 32, request_ids=["d" * 32])
    assert [item["run_id"] for item in links] == [run_id]
    assert not service.history.framework_runs(workspace_id="a" * 32,
        account_id=creator_payload()["account_id"], conversation_id="c" * 32)
    payload = response_payload(run)
    for drift in ({"account_id": "e" * 32}, {"workspace_id": "e" * 32},
                  {"conversation_id": "e" * 32}, {"account_id": creator_payload()["account_id"]}):
        with pytest.raises(ValueError):
            service.handle("framework.interaction.respond", {**payload, **drift})
    assert service.handle("framework.interaction.respond", payload)["accepted"]
    wait_for(lambda: service.application.runtime.get_run(run_id).status == HubRunStatus.COMPLETED)
    assert service.handle("framework.interaction.respond", payload)["duplicate"]
    assert len([context for context in processor.contexts
                if context.trigger_event.event_type.value == "interaction_response"]) == 1
    assert processor.contexts[-1].trigger_event.actor == root.actor
    delivery = service.claim("a" * 32)["deliveries"][0]
    assert delivery["conversation_id"] == "c" * 32
    assert service.handle("framework.responses.settle", {"response_id": delivery["response_id"],
        "lease_token": delivery["lease_token"], "status": "delivered", "segments": [
            {"ordinal": segment["ordinal"], "platform_message_id": "synthetic-receipt"}
            for segment in delivery["segments"]]})["status"] == "delivered"


def test_creator_upgrade_retries_existing_32_admission_without_new_run_or_identity_rewrite(channel):
    service, processor, _ = channel
    configure_wait(processor)
    first = service.handle("framework.message.submit", message().model_dump())
    wait_for(lambda: service.application.runtime.get_run(first["run_id"]).pending_interaction is not None)
    old_event = service.application.runtime.get_run_record(first["run_id"]).root_event.model_dump(mode="json")
    old_responses = deepcopy(service.application.runtime.inspect_run_responses(first["run_id"]))
    repeated = service.handle("framework.server.message.submit", creator_payload())
    assert repeated["run_id"] == first["run_id"]
    assert len(processor.contexts) == 1
    root = service.application.runtime.get_run_record(first["run_id"]).root_event
    assert root.actor.external_id == "b" * 32
    assert root.model_dump(mode="json") == old_event
    assert service.application.runtime.inspect_run_responses(first["run_id"]) == old_responses
    run = service.observe(**scope(), request_ids=["d" * 32])["framework_runs"][0]
    cancel = {**scope(), "run_id": run["run_id"], "run_handle": run["run_handle"], "mutation_id": "1" * 32}
    assert service.handle("framework.run.cancel", cancel)["status"] == "cancelled"
    assert service.handle("framework.run.cancel", cancel)["duplicate"]


def test_new_creator_cancel_uses_member32_handle_and_never_replays_under_public64(channel):
    service, processor, _ = channel
    configure_wait(processor)
    submitted = service.handle("framework.server.message.submit", creator_payload())
    wait_for(lambda: service.application.runtime.get_run(submitted["run_id"]).pending_interaction is not None)
    run = service.observe(**scope(), request_ids=["d" * 32])["framework_runs"][0]
    cancel = {**scope(), "run_id": run["run_id"], "run_handle": run["run_handle"], "mutation_id": "1" * 32}
    assert service.handle("framework.run.cancel", cancel)["status"] == "cancelled"
    assert service.handle("framework.run.cancel", cancel)["duplicate"]
    with pytest.raises(ValueError):
        service.handle("framework.run.cancel", {**cancel, "account_id": creator_payload()["account_id"]})
    assert len(processor.contexts) == 1


@pytest.mark.parametrize("drift", ["actor", "member_ref", "workspace", "formula", "missing", "bot", "source"])
def test_durable_creator_association_rejects_free_metadata_or_changed_scope(drift):
    event = FrameworkConnector().bridge.to_inbound_event(FrameworkConnector().information(
        creator_message(), display_name="Current", settings=FrameworkSettings()))
    changed = deepcopy(event.model_dump(mode="json"))
    standard = changed["metadata"]["standard_information"]
    origin = standard["metadata"]["authenticated_server_origin"]
    if drift == "actor":
        changed["actor"]["external_id"] = "e" * 64
    elif drift == "member_ref":
        origin["actor_ref"] = "e" * 32
    elif drift == "workspace":
        origin["workspace_id"] = "e" * 32
    elif drift == "formula":
        origin["verified_native_owner"]["native_principal_id"] = "e" * 64
    elif drift == "missing":
        standard["metadata"].pop("authenticated_server_origin")
    elif drift == "bot":
        changed["actor"]["kind"] = "service"
    else:
        changed["source"]["adapter"] = "beichen_internal"
    with pytest.raises(ValueError, match="framework.run_scope_invalid"):
        _internal_framework_account(type(event).model_validate(changed))


def test_frozen_v2_route_goldens_have_exact_keys_and_original_canonical_hashes():
    root = Path(__file__).resolve().parents[2] / ".validation/pdi-20261017/pdi-origin-appearance-v3"
    generated = runpy.run_path(str(root / "generate_contract_goldens.py"))["build_fixture"]()
    stored = json.loads((root / "framework-route-v2.json").read_text(encoding="utf-8"))
    assert stored == generated
    assert len(stored["route_required_keys"]) == 11
    assert all(set(case["route"]) == set(stored["route_required_keys"]) for case in stored["cases"])
    assert all(case["route"]["event_sha256"] != case["route"]["delivery"]["event_sha256"]
               for case in stored["cases"])
