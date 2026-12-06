from __future__ import annotations

from dataclasses import replace
from datetime import datetime,timezone
from pathlib import Path
from types import SimpleNamespace
import json
import threading
import time

import pytest

from core.beichen_hub import BeichenHubRuntime,HubRuntimeConfig,SameActorConfirmationPolicy
from core.beichen_hub.agent_tasks.feedback_admission import WorkbenchFeedbackAdmissionVerifier
from core.beichen_hub.agent_tasks.contracts import AgentTask,AgentTaskStatus,feedback_event_id_for_task
from core.beichen_hub.agent_tasks.workbench_delivery import build_workbench_feedback_from_task
from core.beichen_hub.connectors.framework import _NativePdiWorkbenchFeedbackAdmission
from core.beichen_hub.contracts import HubRunStatus,InboundEvent,RunDirective,RunDirectiveKind
from core.beichen_hub.framework_channel import FrameworkChannelService
from core.beichen_hub.framework_pdi import admission_ack_for
from core.beichen_hub.information_control.adapters import LegacyInboundEventAdapter
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime,_SidecarYichenHostBridge
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError,SidecarRequest
from .test_framework_pdi_ack_recovery import open_owner,frozen_event,register
from .test_logical_work_threads import _RecordingLedger
from .test_pdi_streaming_inventory import audit,bulk_history


def configure(state):
    return state.run_repository.configure_workbench_feedback_verifier(
        WorkbenchFeedbackAdmissionVerifier(state.run_repository,state.agent_task_repository))


def feedback_vector():
    original=json.loads((Path(__file__).parent/'fixtures/framework_pdi_v3_native_event.json').read_text())
    root=InboundEvent.model_validate(original['event'])
    root=root.model_copy(update={"source":root.source.model_copy(update={"metadata":{
        **root.source.metadata,"pdi_native_receiver":original['receiver']}})})
    created=datetime(2026,10,17,tzinfo=timezone.utc);finished=datetime(2026,10,18,tzinfo=timezone.utc)
    task=AgentTask(task_id="batk_fixture_feedback",owner_run_id="run_"+"0"*32,task_name="review",task_summary="Review once",
        feedback_correlation="fixture-feedback",status=AgentTaskStatus.SUCCEEDED,task_kind="workbench_task",revision=2,
        created_at=created,deadline_updated_at=created,deadline_at=finished,finished_at=finished,result_summary="Done once",
        terminal_disposition="completed",feedback_event_id=feedback_event_id_for_task("batk_fixture_feedback"))
    event=build_workbench_feedback_from_task(task,root).model_copy(update={"received_at":finished})
    return {"task":task.model_dump(mode="json"),"event":event.model_dump(mode="json")}


def test_actual_feedback_builder_is_the_shared_native_frozen_vector():
    frozen=json.loads((Path(__file__).parent/'fixtures/framework_pdi_workbench_feedback.json').read_text(encoding='utf-8'))
    assert feedback_vector()==frozen


def terminal_task(state,owner,*,waiting=False):
    task=state.agent_tasks.create_waiting_task(owner_run_id=owner.state.run_id,task_name="review",task_summary="Review once",
        feedback_correlation="feedback:"+owner.state.run_id,task_kind="workbench_task",wait_seconds=None,
        logical_work_thread_ref=state.logical_work_threads.bind_run(owner.state.run_id))
    if waiting:return task
    return state.agent_tasks.settle_workbench_terminal(task.task_id,terminal_disposition="completed",result_summary="Done once",
        failure_summary=None,business_target_ref=None,finished_at=datetime(2026,10,18,tzinfo=timezone.utc))


def register_feedback(state,event,check):
    normalized=LegacyInboundEventAdapter().adapt(event).model_copy(update={"path":check.owner_path})
    return state.run_repository.register_workbench_feedback_event(event,normalized_information=normalized,
        scheduling_key=check.owner_path.path_key,confirmation_policy=SameActorConfirmationPolicy(),check=check)


def test_feedback_requires_original_task_transaction_and_is_never_a_second_host_ack(tmp_path):
    state=open_owner(tmp_path);configure(state)
    try:
        owner=bulk_history(state,1,pdi=True)[0]
        task=terminal_task(state,owner)
        event=build_workbench_feedback_from_task(task,owner.root_event)
        with pytest.raises(ValueError):register(state,event)
        assert state._database.read_one("SELECT COUNT(*) n FROM runs")["n"]==1
        event,check=state.run_repository.prepare_workbench_feedback_admission(task,event)
        result=register_feedback(state,event,check)
        record=state.run_repository.get(result.run_id)
        assert record.admission_ack_classified and record.admission_ack_key is None
        assert record.scheduling_key==owner.scheduling_key
        assert record.root_event==event and event.reply_target is None
        assert state._database.read_one("SELECT admission_ack_state FROM runs WHERE run_id=?",(result.run_id,))[0]=="not_required"
        assert state.run_repository.list_pending_admission_acknowledgements(scope_key=owner.admission_ack_key.scope_key).records==()
        assert state._database.read_one("SELECT COUNT(*) n FROM inbound_events")["n"]==2
        assert state._database.read_one("SELECT COUNT(*) n FROM information_records WHERE direction='inbound'")["n"]==2
        state.agent_tasks.acknowledge_feedback(task.task_id,feedback_event_id=event.event_id)
        current=state.agent_tasks.get_task(task.task_id)
        same,current_check=state.run_repository.prepare_workbench_feedback_admission(current,build_workbench_feedback_from_task(current,owner.root_event))
        assert same==event
        assert register_feedback(state,same,current_check).run_id==result.run_id
        assert state._database.read_one("SELECT COUNT(*) n FROM runs")["n"]==2
    finally:state.stop()


@pytest.mark.parametrize("changed",["task_revision","body","owner","source","event_id"])
def test_mismatched_feedback_rolls_back_run_inbound_information(tmp_path,changed):
    state=open_owner(tmp_path);configure(state)
    try:
        owner=bulk_history(state,1,pdi=True)[0];task=terminal_task(state,owner)
        event,check=state.run_repository.prepare_workbench_feedback_admission(task,build_workbench_feedback_from_task(task,owner.root_event))
        if changed=="task_revision":
            with state._database.transaction() as connection:connection.execute("UPDATE agent_tasks SET revision=revision+1 WHERE task_id=?",(task.task_id,))
        elif changed=="body":event=event.model_copy(update={"payload":event.payload.model_copy(update={"content":event.payload.content[:1]})})
        elif changed=="owner":check=replace(check,owner_run_id="other-original-run")
        elif changed=="source":event=event.model_copy(update={"source":event.source.model_copy(update={"instance_id":"other-host"})})
        else:event=event.model_copy(update={"event_id":"evt_"+"0"*32})
        with pytest.raises(ValueError):register_feedback(state,event,check)
        assert state._database.read_one("SELECT COUNT(*) n FROM runs")["n"]==1
        assert state._database.read_one("SELECT COUNT(*) n FROM inbound_events")["n"]==1
        assert state._database.read_one("SELECT COUNT(*) n FROM information_records WHERE direction='inbound'")["n"]==1
    finally:state.stop()


def test_pending_workbench_and_accepted_feedback_are_original_source_inventory_debt(tmp_path):
    state=open_owner(tmp_path);configure(state)
    try:
        owner=bulk_history(state,1,pdi=True)[0]
        task=terminal_task(state,owner,waiting=True)
        statements=[]
        with state._database.transaction() as connection:connection.set_trace_callback(statements.append)
        assert audit(state).unsettled_run_ids==(owner.state.run_id,)
        with state._database.transaction() as connection:connection.set_trace_callback(None)
        assert sum("SELECT t.*,r.run_id AS original_owner" in statement for statement in statements)==1
        task=state.agent_tasks.settle_workbench_terminal(task.task_id,terminal_disposition="completed",result_summary="Done once",
            failure_summary=None,business_target_ref=None,finished_at=datetime(2026,10,18,tzinfo=timezone.utc))
        assert audit(state).unsettled_run_ids==(owner.state.run_id,)
        event,check=state.run_repository.prepare_workbench_feedback_admission(task,build_workbench_feedback_from_task(task,owner.root_event))
        result=register_feedback(state,event,check)
        state.agent_tasks.acknowledge_feedback(task.task_id,feedback_event_id=event.event_id)
        assert audit(state).unsettled_run_ids==(result.run_id,)
        record=state.run_repository.get(result.run_id)
        record=replace(record,state=record.state.transition(HubRunStatus.RUNNING).transition(HubRunStatus.COMPLETED))
        with state._database.transaction() as connection:state.run_repository._update_record(connection,record)
        assert audit(state).unsettled_run_ids==()
        assert audit(state,active=frozenset({result.run_id})).unsettled_run_ids==(result.run_id,)
        with state._database.transaction() as connection:
            connection.execute("UPDATE agent_tasks SET feedback_event_id=? WHERE task_id=?",("evt_"+"0"*32,task.task_id))
        with pytest.raises(ValueError,match="accepted Run is unavailable"):audit(state)
    finally:state.stop()


def test_private_feedback_verifier_missing_or_arbitrary_callable_cannot_grant_admission(tmp_path):
    state=open_owner(tmp_path)
    try:
        owner=bulk_history(state,1,pdi=True)[0];task=terminal_task(state,owner)
        event=build_workbench_feedback_from_task(task,owner.root_event)
        with pytest.raises(ValueError,match="unavailable"):state.run_repository.prepare_workbench_feedback_admission(task,event)
        with pytest.raises(ValueError,match="verifier is unavailable"):audit(state)
        with pytest.raises(ValueError):register_feedback(state,event,SimpleNamespace(owner_path=LegacyInboundEventAdapter().channel_path(owner.root_event)))
        with pytest.raises(ValueError):state.run_repository.configure_workbench_feedback_verifier(lambda *args:None)
        class Replacement(WorkbenchFeedbackAdmissionVerifier):pass
        with pytest.raises(ValueError):state.run_repository.configure_workbench_feedback_verifier(Replacement(state.run_repository,state.agent_task_repository))
        assert state._database.read_one("SELECT COUNT(*) n FROM runs")["n"]==1
    finally:state.stop()


class Gateway:
    def __init__(self):self.calls=[];self.fail_bind=True
    def request(self,**request):
        self.calls.append(request)
        operation=request["operation"]
        if operation.endswith("authority_issue"):
            private=request['payload']['native_pdi_workbench_feedback']
            assert "pdi_native_receiver" not in private['event']['source']['metadata']
            return {"authority_token":private['proof_ref'],"expires_in_seconds":600,"host_scope":None,
                "pdi_native_receiver":private['owner_event']['source']['metadata']['pdi_native_receiver']}
        if operation.endswith("authority_bind"):
            if self.fail_bind:raise SidecarHostGatewayError("sidecar.host_gateway_context_unavailable")
            return {"bound":True}
        if operation.endswith("authority_release"):return {"released":True}
        raise AssertionError(request)


class Processor:
    def __init__(self):self.events=[];self.completed=threading.Event()
    def process(self,context):
        self.events.append(context.trigger_event)
        self.completed.set()
        return RunDirective(kind=RunDirectiveKind.COMPLETE)


def runtime_for(state,bridge,processor):
    state.logical_work_threads.bind_ledger_port(_RecordingLedger())
    runtime=BeichenHubRuntime(processor=processor,repository=state.run_repository,logical_work_threads=state.logical_work_threads,
        config=HubRuntimeConfig(worker_threads=1,coordinator_interval_seconds=0.005))
    runtime.configure_admission_acknowledgements(admission_ack_for)
    runtime.configure_workbench_feedback_admission(state.agent_task_repository)
    runtime.bind_execution_readiness(bridge.pdi_execution_ready)
    runtime.start()
    return runtime


def deliver(sidecar,task,reference):
    request=SidecarRequest(request_id="terminal:"+reference,operation="beichen.workbench.terminal",trace={},
        payload={"native_feedback_ref":reference},max_output_bytes=4096)
    return sidecar._deliver_workbench_feedback_with_host_authority(request,sidecar.application,sidecar.application.runtime_state.agent_tasks,task)


def test_native_bind_failure_holds_same_queued_run_and_duplicate_retries_only_bind(tmp_path):
    state=open_owner(tmp_path);configure(state)
    gateway=Gateway();bridge=_SidecarYichenHostBridge(gateway);bridge.install_connector_ingress("original-native-ingress")
    processor=Processor();runtime=None
    try:
        owner=bulk_history(state,1,pdi=True)[0];task=terminal_task(state,owner)
        runtime=runtime_for(state,bridge,processor)
        sidecar=object.__new__(SidecarApplicationRuntime);sidecar.yichen_bridge=bridge
        sidecar.application=SimpleNamespace(runtime=runtime,runtime_state=state)
        with pytest.raises(SidecarHostGatewayError):deliver(sidecar,task,"6"*32)
        record=state.run_repository.find_by_deduplication_key("beichen-agent-task-feedback:"+task.task_id)
        assert record is not None and record.state.status==HubRunStatus.QUEUED and record.execution_lease_id is None
        assert state.agent_tasks.get_task(task.task_id).feedback_accepted_at is None
        assert not processor.completed.wait(0.05)
        gateway.fail_bind=False
        delivered=deliver(sidecar,state.agent_tasks.get_task(task.task_id),"7"*32)
        assert delivered.submission.duplicate and delivered.submission.run_id==record.state.run_id
        assert processor.completed.wait(3)
        assert len(processor.events)==1 and processor.events[0]==record.root_event
        assert state._database.read_one("SELECT COUNT(*) n FROM runs")["n"]==2
        assert sum(c['operation'].endswith('authority_issue') for c in gateway.calls)==2
        assert sum(c['operation'].endswith('authority_bind') for c in gateway.calls)==2
        assert state.run_repository.list_pending_admission_acknowledgements(scope_key=owner.admission_ack_key.scope_key).records==()
    finally:
        if runtime is not None:runtime.stop()
        state.stop()


def test_cold_feedback_reproof_uses_known_mapping_without_submit_or_second_ack(tmp_path):
    state=open_owner(tmp_path);configure(state)
    owner=bulk_history(state,1,pdi=True)[0];task=terminal_task(state,owner)
    event,check=state.run_repository.prepare_workbench_feedback_admission(task,build_workbench_feedback_from_task(task,owner.root_event))
    feedback=register_feedback(state,event,check).run_id
    original=state._database.read_one("SELECT payload FROM inbound_events WHERE event_id=?",(event.event_id,))[0]
    state.stop();state=open_owner(tmp_path);configure(state)
    gateway=Gateway();gateway.fail_bind=False
    bridge=_SidecarYichenHostBridge(gateway);bridge.install_connector_ingress("cold-native-ingress")
    processor=Processor();runtime=None
    try:
        runtime=runtime_for(state,bridge,processor)
        app=SimpleNamespace(runtime=runtime,runtime_state=state)
        service=FrameworkChannelService(app,data_root=tmp_path,submit_connector_event=None,
            verify_pdi_scope=lambda reference:owner.root_event.source.metadata['pdi_native_receiver'])
        def rebind(record,admission):
            bridge.rebind_pdi_workbench_feedback(record,admission)
            runtime.notify_execution_readiness()
        service.bind_native_pdi_feedback_rebinder(rebind)
        assert not processor.completed.wait(0.05)
        page=service.handle("framework.pdi.workbench.accepted.read",{"native_scope_ref":"a"*32,"route_version":"pdi.desktop.v1","limit":1})
        assert [row['run_id'] for row in page['records']]==[feedback] and page['next_cursor'] is None
        from .test_framework_pdi import pdi_message
        request={"task_id":task.task_id,"owner_run_id":owner.state.run_id,"run_id":feedback,
            "native_proof_ref":"a"*32,"message":pdi_message(event_id=owner.root_event.metadata['pdi_route']['event_id']).model_dump(mode='json')}
        with pytest.raises(ValueError):service.handle("framework.pdi.workbench.run.rebind",{**request,"run_id":"wrong-feedback"})
        assert service.handle("framework.pdi.workbench.run.rebind",request)=={"rebound":True,"run_id":feedback}
        assert processor.completed.wait(3) and len(processor.events)==1
        assert processor.events[0]==event
        assert state._database.read_one("SELECT payload FROM inbound_events WHERE event_id=?",(event.event_id,))[0]==original
        assert state.agent_tasks.get_task(task.task_id).feedback_accepted_at is None
        assert state._database.read_one("SELECT COUNT(*) n FROM runs")["n"]==2
        assert len(gateway.calls)==2
        assert state.run_repository.list_pending_admission_acknowledgements(scope_key=owner.admission_ack_key.scope_key).records==()
    finally:
        if runtime is not None:runtime.stop()
        state.stop()
