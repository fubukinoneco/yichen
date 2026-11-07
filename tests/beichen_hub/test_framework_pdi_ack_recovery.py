from __future__ import annotations

from dataclasses import replace
import threading
import json
from pathlib import Path

import pytest

from core.beichen_hub import RuntimeStateConfig, RuntimeStateService, SameActorConfirmationPolicy
from core.beichen_hub.connectors.framework import _NativePdiAdmission
from core.beichen_hub.contracts import HubRunStatus, SubmissionResult
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.framework_pdi import admission_ack_for, native_receiver, receiver_scope_key
from core.beichen_hub.sidecar_application import _SidecarYichenHostBridge
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from .test_framework_channel import channel, pdi_receiver_fixture, wait_for
from .test_framework_pdi import complete, native_submit, pdi_message, receive, claim, settle, receipt
from .test_legacy_v2_admission_ack_store import pdi_event


def frozen_event(**overrides):
    event = pdi_event(**overrides)
    return event.model_copy(update={"source":event.source.model_copy(update={"metadata":{
        **event.source.metadata,"pdi_native_receiver":pdi_receiver_fixture(
            overrides.get("workspace_id","a"*32),overrides.get("host_device_id","1"*32))}})})


def test_actual_python_bridge_payload_is_the_shared_native_frozen_vector():
    from core.beichen_hub.connectors.framework import FrameworkConnector, FrameworkNativeServerMessageV2, FrameworkSettings
    from .test_framework_native_server_creator import creator_payload_v2
    frozen=json.loads((Path(__file__).parent/"fixtures/framework_native_message_payload_v1.json").read_text())
    message=FrameworkNativeServerMessageV2.model_validate({**creator_payload_v2(),"text":"original text"})
    connector=FrameworkConnector()
    event=connector.bridge.to_inbound_event(connector.information(message,display_name="Current",settings=FrameworkSettings()))
    assert event.payload.model_dump(mode="json")==frozen
    assert pdi_event(text="original text").payload.model_dump(mode="json")==frozen


def open_owner(path, configure=True):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(path)))
    state.start()
    if configure:
        state.run_repository.configure_admission_acknowledgements(admission_ack_for)
    return state


def register(state,event):
    return state.run_repository.register_event(event,scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy())


def recovery(service, suffix, **payload):
    if service._verify_pdi_scope is None:
        service.bind_native_pdi_scope_verifier(lambda reference: pdi_receiver_fixture())
    return service.handle("framework.pdi."+suffix,{"native_scope_ref":"f"*32,**payload})


def test_private_pdi_capture_strips_body_receiver_and_persists_only_native_issue(tmp_path):
    state = open_owner(tmp_path)
    calls=[]
    expected = pdi_receiver_fixture()
    event = frozen_event().model_copy(update={"direct_user_interaction":False})
    event = event.model_copy(update={"source":event.source.model_copy(update={"metadata":{
        **event.source.metadata,"pdi_native_receiver":{"owner":True}}})})
    class Gateway:
        def request(self, **values):
            calls.append(values)
            if values["operation"].endswith("authority_issue"):
                assert "pdi_native_receiver" not in values["payload"]["native_pdi_admission"]["event"]["source"]["metadata"]
                return {"authority_token":"6"*32,"expires_in_seconds":30,"host_scope":None,"pdi_native_receiver":expected}
            if values["operation"].endswith("authority_bind"):
                return {"bound":True}
            raise AssertionError(values)
    bridge = _SidecarYichenHostBridge(Gateway())
    bridge.install_connector_ingress("parent")
    def submit(trusted,bind):
        result = register(state,trusted)
        bind(result)
        return result
    try:
        accepted = bridge.submit_connector_event(event,submit,native_pdi_admission=_NativePdiAdmission("6"*32,pdi_message()))
        record = state.run_repository.get(accepted.run_id)
        assert record.root_event.source.metadata["pdi_native_receiver"] == expected
        assert record.admission_ack_key == admission_ack_for(record.root_event)
        assert calls[-1]["payload"]["native_pdi_event"] == record.root_event.model_dump(mode="json")
        assert calls[-1]["payload"]["run_id"] == accepted.run_id
    finally:
        state.stop()


@pytest.mark.parametrize("change", ["missing","principal","host","data_binding","extra"])
def test_production_resolver_rejects_incomplete_or_changed_receiver(change):
    event=frozen_event()
    receiver=dict(event.source.metadata["pdi_native_receiver"])
    if change=="missing": del receiver["data_binding"]
    elif change=="principal": receiver["native_principal_id"]="0"*64
    elif change=="host": receiver["host_device_id"]="0"*32
    elif change=="data_binding": receiver["data_binding"]="not-a-binding"
    else: receiver["owner"]=True
    changed=event.model_copy(update={"source":event.source.model_copy(update={"metadata":{"pdi_native_receiver":receiver}})})
    with pytest.raises(ValueError): admission_ack_for(changed)


def test_same_receiver_different_human_author_and_wrong_receiver_isolation():
    first,third=frozen_event(),frozen_event(source_device_id="e"*32,source_workspace_id="third-device")
    assert admission_ack_for(first).scope_key == admission_ack_for(third).scope_key
    receiver=pdi_receiver_fixture(); receiver["data_binding"]="6"*64
    other=first.model_copy(update={"source":first.source.model_copy(update={"metadata":{"pdi_native_receiver":receiver}})})
    assert admission_ack_for(other).scope_key != admission_ack_for(first).scope_key
    assert admission_ack_for(first).evidence_sha256 != admission_ack_for(third).evidence_sha256


def test_pending_ack_survives_cold_reopen_without_resubmit(tmp_path):
    event=frozen_event(); state=open_owner(tmp_path)
    run=register(state,event).run_id
    state.stop(); state=open_owner(tmp_path)
    try:
        page=state.run_repository.list_pending_admission_acknowledgements(scope_key=admission_ack_for(event).scope_key)
        assert [item.state.run_id for item in page.records] == [run]
        assert len(state.run_repository.inspect_admission_inventory(scope_key=admission_ack_for(event).scope_key))==1
        assert state._database.read_one("SELECT COUNT(*) n FROM inbound_events")["n"]==1
    finally: state.stop()


def test_unknown_old_pdi_is_preserved_not_reported_as_empty(tmp_path):
    state=open_owner(tmp_path,configure=False)
    try:
        run=register(state,pdi_event()).run_id
        state.run_repository.configure_admission_acknowledgements(admission_ack_for)
        with pytest.raises(ValueError,match="receiver_unknown"):
            state.run_repository.classify_legacy_admission_acknowledgements()
        with pytest.raises(ValueError,match="legacy_unclassified"):
            state.run_repository.inspect_admission_inventory(scope_key=receiver_scope_key(pdi_receiver_fixture()))
        assert state._database.read_one("SELECT admission_ack_state FROM runs WHERE run_id=?",(run,))[0]=="legacy"
    finally: state.stop()


def test_full_inventory_is_not_first_pending_page_and_over_budget_blocks(tmp_path):
    state=open_owner(tmp_path)
    try:
        for number in range(45): register(state,frozen_event(event_id=f"{number:032x}"))
        key=receiver_scope_key(pdi_receiver_fixture())
        assert len(state.run_repository.list_pending_admission_acknowledgements(scope_key=key).records)==40
        assert len(state.run_repository.inspect_admission_inventory(scope_key=key))==45
        with pytest.raises(ValueError,match="budget"):
            state.run_repository.inspect_admission_inventory(scope_key=key,limit=40)
    finally: state.stop()


def test_barrier_requires_ack_terminal_original_prepared_and_freezes_new_admission(channel):
    service,processor,_=channel; receive(service)
    complete(service,processor)
    pending=recovery(service,"acks.pending")["records"]
    assert len(pending)==1
    recovery(service,"activation.prepare")
    with pytest.raises(ValueError,match="settlement_required"): recovery(service,"activation.inventory")
    recovery(service,"acks.confirmed",confirmations=[{"run_id":p["run_id"],"key":p["key"]} for p in pending])
    with pytest.raises(ValueError,match="settlement_required"): recovery(service,"activation.inventory")
    delivery=claim(service)[0]; settle(service,delivery,receipt=receipt(delivery))
    assert recovery(service,"activation.inventory")["legacy_clear"] is True
    with pytest.raises(ValueError,match="activation_blocked"):
        native_submit(service,pdi_message(event_id="e"*32))
    receive(service,False)
    assert recovery(service,"acks.pending")["records"]==[]
    assert len(processor.contexts)==1


def test_running_and_late_output_block_inventory_without_cancelling_work(channel):
    service,processor,_=channel; receive(service); processor.gate.clear()
    native_submit(service,pdi_message())
    wait_for(lambda:bool(processor.contexts))
    recovery(service,"activation.prepare")
    with pytest.raises(ValueError,match="producer is active"): recovery(service,"activation.inventory")
    assert service.application.runtime.get_run(processor.contexts[0].run_state.run_id).status==HubRunStatus.RUNNING
    processor.gate.set()
    wait_for(lambda:service.application.runtime.get_run(processor.contexts[0].run_state.run_id).status==HubRunStatus.COMPLETED)
    assert len(claim(service))==1


def test_ack_confirmation_failure_does_not_clear_or_reexecute(channel):
    service,processor,_=channel; receive(service); complete(service,processor)
    records=recovery(service,"acks.pending")["records"]
    wrong={**records[0]["key"],"evidence_sha256":"0"*64}
    with pytest.raises(ValueError): recovery(service,"acks.confirmed",confirmations=[{"run_id":records[0]["run_id"],"key":wrong}])
    assert recovery(service,"acks.pending")["records"]==records
    assert len(processor.contexts)==1


def test_two_phase_legacy_resume_keeps_barrier_until_exact_native_stage_is_consumed(channel):
    service,processor,_=channel;receive(service)
    result=recovery(service,"activation.resume_evidence")
    assert result["no_accepted_v3"] is True and result["admission_blocked"] is True
    with pytest.raises(ValueError,match="activation_blocked"):native_submit(service,pdi_message())
    with pytest.raises(ValueError,match="resume_evidence_mismatch"):
        recovery(service,"activation.resume_v2",resume_ref="e"*32)
    assert service.settings.pdi_admission_frozen(("a"*32,"1"*32))
    assert recovery(service,"activation.resume_v2",resume_ref="f"*32)["admission_blocked"] is False
    native_submit(service,pdi_message());wait_for(lambda:bool(processor.contexts))


def test_cold_rebind_reuses_original_run_and_missing_pdi_binding_cannot_borrow_active_parent(tmp_path):
    state=open_owner(tmp_path);event=frozen_event().model_copy(update={"direct_user_interaction":False})
    calls=[]
    class Gateway:
        def request(self,**values):
            calls.append(values)
            if values["operation"].endswith("authority_issue"):
                return {"authority_token":"6"*32,"expires_in_seconds":30,"host_scope":None,"pdi_native_receiver":pdi_receiver_fixture()}
            if values["operation"].endswith("authority_bind"):return {"bound":True}
            raise AssertionError(values)
    bridge=_SidecarYichenHostBridge(Gateway());bridge.install_connector_ingress("connector")
    bridge.bind_self_repair(lambda run:state.run_repository.get(run).root_event,None)
    try:
        run=register(state,event).run_id;record=state.run_repository.get(run)
        before=tuple(state._database.read_one("SELECT * FROM runs WHERE run_id=?",(run,)))
        bridge._active_parent="unrelated-owner-request"
        assert not bridge.pdi_execution_ready(event,run)
        with pytest.raises(SidecarHostGatewayError):bridge.request(run,"any.original.operation",{})
        assert not calls
        bridge.rebind_pdi_run(record,_NativePdiAdmission("5"*32,pdi_message()))
        assert bridge.pdi_execution_ready(event,run)
        assert calls[-1]["payload"]["run_id"]==run and calls[-1]["payload"]["native_pdi_event"]==event.model_dump(mode="json")
        assert tuple(state._database.read_one("SELECT * FROM runs WHERE run_id=?",(run,)))==before
        assert state._database.read_one("SELECT COUNT(*) n FROM inbound_events")["n"]==1
        bridge._connector_run_authorities[run]=("6"*32,0.0)
        assert not bridge.pdi_execution_ready(event,run)
    finally:state.stop()
