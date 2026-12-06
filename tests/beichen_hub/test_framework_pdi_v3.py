from __future__ import annotations

from copy import deepcopy
import hashlib
import json
from pathlib import Path

import pytest

from core.beichen_hub.connectors.framework import FrameworkPdiMessageV2,FrameworkConnector,FrameworkSettings
from core.beichen_hub.contracts import HubRunStatus
from core.beichen_hub.framework_pdi import (PDI_ROUTE_V2,digest,route_for,native_event_route,admission_ack_for,
    receiver_scope_key,storage_route,inbound_for)
from .test_framework_channel import channel,pdi_receiver_fixture,wait_for
from .test_framework_pdi import receive,native_submit
from .test_framework_pdi_ack_recovery import recovery,open_owner,register


def relay_message(*,personal=False,creator=False,bot=False,**changes):
    person,device="8"*64,"2"*32
    proof={"person_id":person,"device_id":device,"source_workspace_id":"third-author-workspace",
        "native_principal_id":hashlib.sha256(b"yichen.native-device-principal.v1\0"+person.encode()+b"\0"+device.encode()).hexdigest()}
    origin={"version":1,"kind":"personal" if personal else "server","workspace_id":"a"*32 if personal else "0"*32,"actor_ref":"b"*32,
        **({"native_author":proof if not bot else None} if personal else {"server_id":"e"*32,"verified_native_owner":proof if creator else None}),
        "source_ref":({"person_id":person,"device_id":"3"*32,"source_workspace_id":"other-software-source","software_id":"beichen"} if bot else None)}
    if bot and not personal: origin["verified_native_owner"]=None
    account="b"*32 if bot or not (personal or creator) else person
    event={"event_id":"d"*32,"actor":{"kind":"bot" if bot else "user","account_id":account,"display_name":"Original author"},
        "conversation":{"id":"c"*32,"kind":"group" if bot else "direct"},"text":"@Current original text","timestamp_ms":1000,"origin":origin}
    target=pdi_receiver_fixture()
    delivery={"scope":{key:value for key,value in origin.items() if key in {"kind","workspace_id","server_id"}},
        "recipient_actor_ref":"f"*32,"target_source_ref":{key:target[key] for key in ("person_id","device_id","source_workspace_id")}|{"software_id":"beichen"},
        "event_id":event["event_id"],"event_sha256":digest(event),"origin_sha256":digest(origin)}
    value={"route_version":PDI_ROUTE_V2,"workspace_id":origin["workspace_id"],"host_source_ref":{"person_id":person,"device_id":"1"*32,"source_workspace_id":"a"*32},
        "account_id":account,"account_name":event["actor"]["display_name"],"actor_kind":event["actor"]["kind"],
        "conversation_id":event["conversation"]["id"],"conversation_kind":event["conversation"]["kind"],"event_id":event["event_id"],
        "text":event["text"],"timestamp_ms":event["timestamp_ms"],"origin":origin,"delivery":delivery,**changes}
    return FrameworkPdiMessageV2.model_validate(value)


def relay_event(message):
    event=inbound_for(FrameworkConnector(),message,display_name="Current",settings=FrameworkSettings(join_connected_servers=True))
    return event.model_copy(update={"source":event.source.model_copy(update={"metadata":{**event.source.metadata,
        "pdi_native_receiver":pdi_receiver_fixture()}})})


def relay_claim(service):
    if service._verify_pdi_scope is None: service.bind_native_pdi_scope_verifier(lambda _:pdi_receiver_fixture())
    return service.handle("framework.pdi.responses.claim",{"native_scope_ref":"f"*32,"route_version":PDI_ROUTE_V2})["deliveries"]


def relay_receipt(delivery):
    publication=delivery["publication"]
    return {"status":"published","receipt_id":"6"*32,"source_workspace_id":"a"*32,"source_device_id":"1"*32,
        **{key:publication[key] for key in ("publication_id","event_id","conversation_id","output_sha256","delivery")}}


def relay_settle(service,delivery,*,status="delivered",receipt=None):
    return service.handle("framework.pdi.responses.settle",{"native_scope_ref":"f"*32,"route_version":PDI_ROUTE_V2,
        "response_id":delivery["response_id"],"lease_token":delivery["lease_token"],"status":status,
        **({"receipt":receipt} if receipt is not None else {})})


def completed(service,processor,message):
    native_submit(service,message)
    wait_for(lambda:bool(processor.contexts))
    run=processor.contexts[-1].run_state.run_id
    wait_for(lambda:service.application.runtime.get_run(run).status==HubRunStatus.COMPLETED)
    return run


def test_frozen_w0_golden_exact_message_route_and_three_hash_domains():
    path=Path(__file__).resolve().parents[2]/".validation/pdi-20261017/pdi-origin-appearance-v3/framework-route-v2.json"
    for case in json.loads(path.read_text(encoding="utf-8"))["cases"]:
        message=FrameworkPdiMessageV2.model_validate(case["message"])
        assert route_for(message)==case["route"]
        assert set(route_for(message))=={"route_version","workspace_id","host_source_ref","account_id","actor_kind","conversation_id",
            "conversation_kind","event_id","origin","delivery","event_sha256"}


def test_actual_bridge_v3_event_is_shared_with_native_issue_bind_tests():
    from core.beichen_hub.contracts import InboundEvent
    vector=json.loads((Path(__file__).parent/"fixtures/framework_pdi_v3_native_event.json").read_text(encoding="utf-8"))
    message=FrameworkPdiMessageV2.model_validate(vector["message"]);event=InboundEvent.model_validate(vector["event"])
    assert native_event_route(event,event.metadata["standard_information"])==route_for(message)
    assert event.payload==relay_event(message).payload
    assert "pdi_native_receiver" not in event.source.metadata


@pytest.mark.parametrize("options",[{}, {"creator":True},{"personal":True},{"bot":True},{"personal":True,"bot":True}])
def test_native_origin_roundtrip_preserves_business_namespace_and_no_fabricated_human_source(options):
    message=relay_message(**options);event=relay_event(message)
    assert native_event_route(event,event.metadata["standard_information"])==route_for(message)
    assert admission_ack_for(event).scope_key==receiver_scope_key(pdi_receiver_fixture(),PDI_ROUTE_V2)
    assert event.metadata["standard_information"]["source"]["channel"]==message.transport
    assert event.metadata["standard_information"]["source"]["device_id"] is None
    assert event.reply_target.address["account_id"]==message.account_id
    assert "source_device_id" not in route_for(message)


@pytest.mark.parametrize("path",[("origin","owner"),("delivery","owner"),("delivery","scope","owner"),("host_source_ref","software_id")])
def test_v3_unknown_nested_fields_are_rejected(path):
    value=relay_message().model_dump(mode="json");cursor=value
    for key in path[:-1]:cursor=cursor[key]
    cursor[path[-1]]=True
    with pytest.raises(ValueError):FrameworkPdiMessageV2.model_validate(value)


@pytest.mark.parametrize("change",["wrong_event_hash","wrong_origin_hash","missing_null","device_principal_account","invented_author","target_bot_loop"])
def test_v3_origin_hash_account_source_invariants_fail_closed(change):
    value=relay_message(personal=True).model_dump(mode="json")
    if change=="wrong_event_hash":value["delivery"]["event_sha256"]="0"*64
    elif change=="wrong_origin_hash":value["delivery"]["origin_sha256"]="0"*64
    elif change=="missing_null":del value["origin"]["source_ref"]
    elif change=="device_principal_account":value["account_id"]=value["origin"]["native_author"]["native_principal_id"]
    elif change=="invented_author":value["source_device_id"]="2"*32
    else:
        value=relay_message(bot=True).model_dump(mode="json");value["origin"]["source_ref"]=value["delivery"]["target_source_ref"]
    with pytest.raises(ValueError):FrameworkPdiMessageV2.model_validate(value)


def test_server_output_is_original_prepared_host_and_delivery_scoped_not_recipient_account(channel):
    service,processor,_=channel;receive(service);message=relay_message()
    run=completed(service,processor,message)
    assert service.claim_pdi(workspace_id="a"*32,host_device_id="1"*32)=={"deliveries":[]}
    delivery=relay_claim(service)[0]
    address=delivery["publication"]["output"]["target"]["address"]
    assert address["workspace_id"]==message.workspace_id!="a"*32
    assert address["transport"]=="server" and address["account_id"]==message.account_id
    assert address["account_id"]!=message.delivery.recipient_actor_ref
    assert delivery["publication"]["delivery"]==message.delivery.model_dump(mode="json")
    original=service.application.runtime.inspect_run_responses(run)[0]
    assert storage_route(original.response)[0]=="yichen_framework.pdi"
    assert relay_settle(service,delivery,receipt=relay_receipt(delivery))["status"]=="delivered"
    assert native_submit(service,message)["duplicate"] is True and len(processor.contexts)==1


def test_off_ack_subset_and_unknown_receipt_preserve_same_original_prepared(channel):
    service,processor,_=channel;receive(service);completed(service,processor,relay_message(creator=True))
    records=recovery(service,"acks.pending",route_version=PDI_ROUTE_V2)["records"]
    assert len(records)==1 and recovery(service,"acks.pending")["records"]==[]
    delivery=relay_claim(service)[0]
    assert relay_settle(service,delivery,status="publication_uncertain")["status"]=="publication_uncertain"
    receive(service,False)
    retried=relay_claim(service)[0]
    assert retried["publication"]==delivery["publication"] and retried["route"]==delivery["route"]
    assert relay_settle(service,retried,receipt=relay_receipt(retried))["status"]=="delivered"
    assert recovery(service,"acks.pending",route_version=PDI_ROUTE_V2)["records"]==records
    recovery(service,"acks.confirmed",route_version=PDI_ROUTE_V2,confirmations=[{"run_id":p["run_id"],"key":p["key"]} for p in records])
    assert recovery(service,"acks.pending",route_version=PDI_ROUTE_V2)["records"]==[]
    assert len(processor.contexts)==1


def test_real_v3_run_is_cold_protocol_evidence_not_legacy_v2_debt(tmp_path):
    state=open_owner(tmp_path);event=relay_event(relay_message(personal=True))
    run=register(state,event).run_id;state.stop();state=open_owner(tmp_path)
    try:
        current=state.run_repository.inspect_admitted_record(scope_key=admission_ack_for(event).scope_key,run_id=run)
        assert current.root_event==event
        assert state.run_repository.inspect_admission_inventory(scope_key=receiver_scope_key(pdi_receiver_fixture()))==()
        assert len(state.run_repository.inspect_admission_inventory(scope_key=receiver_scope_key(pdi_receiver_fixture(),PDI_ROUTE_V2)))==1
    finally:state.stop()


def test_preflight_does_not_freeze_debt_and_restore_does_not_require_finishing_v3(channel):
    service,processor,_=channel;receive(service);processor.gate.clear()
    native_submit(service,relay_message(personal=True));wait_for(lambda:bool(processor.contexts))
    assert recovery(service,"activation.restore_v3")["has_accepted_v3"] is True
    assert recovery(service,"activation.preflight")["legacy_clear"] is True
    assert service.settings.pdi_admission_frozen(("a"*32,"1"*32))
    processor.gate.set()


@pytest.mark.parametrize("operation",["activation.preflight","activation.restore_v3","activation.resume_evidence"])
def test_same_receiver_family_with_other_data_binding_is_unknown_not_an_empty_source(channel,operation):
    service,processor,_=channel;receive(service);completed(service,processor,relay_message())
    receiver=pdi_receiver_fixture();receiver["data_binding"]="6"*64
    service.bind_native_pdi_scope_verifier(lambda _:receiver)
    with pytest.raises(ValueError,match="receiver_data_mismatch"):recovery(service,operation)


def test_other_native_host_is_isolated_without_reclassifying_the_original_run(channel):
    service,processor,_=channel;receive(service);run=completed(service,processor,relay_message())
    original=service.application.runtime.get_run_record(run).root_event
    service.bind_native_pdi_scope_verifier(lambda _:pdi_receiver_fixture("5"*32,"6"*32))
    assert recovery(service,"activation.restore_v3")["has_accepted_v3"] is False
    assert service.application.runtime.get_run_record(run).root_event==original


def test_explicit_legacy_resume_cannot_clear_after_any_real_v3_admission(channel):
    service,processor,_=channel;receive(service);completed(service,processor,relay_message())
    with pytest.raises(ValueError,match="v3_already_admitted"):recovery(service,"activation.resume_evidence")
    with pytest.raises(ValueError,match="activation_blocked"):native_submit(service,relay_message())


def test_original_channel_path_keeps_legacy_bytes_and_v3_business_endpoint():
    from core.beichen_hub.information_control.adapters import LegacyInboundEventAdapter
    from .test_framework_pdi_ack_recovery import frozen_event
    adapter=LegacyInboundEventAdapter()
    legacy=adapter.channel_path(frozen_event())
    assert legacy.stable_endpoint=="yichen_framework:"+"a"*32
    assert legacy.activity_scope=="pdi.desktop.v1:"+"1"*32+":direct:"+"c"*32
    message=relay_message();event=relay_event(message);path=adapter.channel_path(event)
    delivery=message.delivery.model_dump(mode="json")
    expected=digest([message.host_source_ref.model_dump(mode="json"),delivery['scope'],delivery['recipient_actor_ref'],delivery['target_source_ref']])
    assert path.stable_endpoint=="yichen_framework:"+message.workspace_id
    assert path.activity_scope==f"pdi.desktop.v2:{expected}:direct:"+"c"*32
    forged=event.model_copy(update={"metadata":{**event.metadata,"pdi_route":{**route_for(message),"host_device_id":"1"*32}}})
    with pytest.raises(ValueError,match="scope_invalid"):adapter.channel_path(forged)
