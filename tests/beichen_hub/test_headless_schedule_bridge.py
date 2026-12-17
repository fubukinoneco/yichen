from __future__ import annotations

import hashlib
from dataclasses import replace

import pytest

from core.beichen_hub.autonomous_tool_admission import (
    AUTONOMOUS_TOOL_EXECUTE_OPERATION,
    AutonomousToolAdmissions,
)
from core.beichen_hub.capabilities.execution_evidence import ToolExecutionCallerBinding, ToolExecutionOriginKind
from core.beichen_hub.capabilities.workbench_control import WorkbenchControlCapabilityProvider
from core.beichen_hub.confirmation_policy import SameActorConfirmationPolicy
from core.beichen_hub.contracts import (
    HubRunPhase,
    LogicalWorkThreadRef,
    ToolCallItem,
    ToolExecutionStatus,
    new_run_id,
    occurrence_key_for,
    utc_now,
)
from core.beichen_hub.contracts.schedule import (
    ScheduleKind, ScheduleOccurrence, ScheduleOccurrenceStatus, ScheduleRegisteredAuthority,
)
from core.beichen_hub.governance import CORE_ADMIN_GROUP_ID, HardPermission
from core.beichen_hub.information_control.host_projection import (
    BEICHEN_GOVERNANCE_AUTHORIZE_BOUND_OWNER_OPERATION,
    HostCurrentEffectAuthorizer,
    HostProjectionContractError,
    bound_owner_expectations,
)
from core.beichen_hub.scheduling.event_factory import event_for_occurrence, notification_event_for_occurrence
from core.beichen_hub.scheduling.service import ScheduleService
from core.beichen_hub.sidecar_application import _SidecarYichenHostBridge, _resolve_autonomous_run_authority
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from core.beichen_hub.state_store import RuntimeStateConfig, RuntimeStateService
from core.shared.workbench_control_wire import WORKBENCH_CONTROL_GROUP

from .runtime_factories import message_event
from .test_capability_executor import setup_executor
from .test_scheduling import task
from .test_sequence_workspace_write_authorization import _disclosed_invocation


class _Gateway:
    def __init__(self, response=None):
        self.calls = []
        self.response = {"accepted": True} if response is None else response

    def request(self, *, parent_request_id, operation, payload, timeout_seconds=30.0):
        self.calls.append((parent_request_id, operation, payload))
        return self.response.copy()


@pytest.fixture
def registration():
    return ScheduleRegisteredAuthority(
        owner_id="person-1", native_principal_id="native-principal-1", workspace_id="workspace-1",
        person_id="PID_01", permission_group_id=CORE_ADMIN_GROUP_ID, governance_revision=12,
        permissions=("workspace.write",),
    )


def _current_response(registration, **overrides):
    return {
        "allowed": True,
        "person_id": registration.person_id,
        "permission_group_id": registration.permission_group_id,
        "permission": "workspace.write",
        "group_revision": 3,
        "governance_revision": 13,
        **overrides,
    }


def test_registered_authority_rechecks_bound_owner_without_reusing_window(registration):
    gateway = _Gateway(_current_response(registration))
    bridge = _SidecarYichenHostBridge(gateway)
    authorizer = HostCurrentEffectAuthorizer(bridge)
    assert not authorizer.authorize_bound_owner_tool(registration, HardPermission.SYSTEM_MAINTENANCE)
    bridge.begin("unrelated-main-window")
    with pytest.raises(SidecarHostGatewayError, match="sidecar.host_gateway_context_unavailable"):
        authorizer.authorize_bound_owner_tool(registration, HardPermission.WORKSPACE_WRITE)
    assert gateway.calls == []

    bridge.end("unrelated-main-window")
    bridge.install_connector_ingress("native-worker-service")
    assert authorizer.authorize_bound_owner_tool(registration, HardPermission.WORKSPACE_WRITE)
    gateway.response["allowed"] = False
    assert not authorizer.authorize_bound_owner_tool(registration, HardPermission.WORKSPACE_WRITE)
    expected = (
        "native-worker-service",
        BEICHEN_GOVERNANCE_AUTHORIZE_BOUND_OWNER_OPERATION,
        {"owner_id": "person-1", "native_principal_id": "native-principal-1", "workspace_id": "workspace-1",
         "person_id": "PID_01", "permission_group_id": CORE_ADMIN_GROUP_ID, "minimum_governance_revision": 12,
         "permission": "workspace.write"},
    )
    assert gateway.calls == [expected, expected]


@pytest.mark.parametrize("override", [
    {"person_id": "PID_02"}, {"permission_group_id": "wrong-group"}, {"permission": "system.maintenance"},
    {"governance_revision": 11}, {"group_revision": "3"}, {"allowed": "true"}, {"window_session_id": "main"},
])
def test_registered_authority_rejects_mismatched_or_nonexact_receipts(registration, override):
    gateway = _Gateway(_current_response(registration, **override))
    bridge = _SidecarYichenHostBridge(gateway)
    bridge.install_connector_ingress("native-worker-service")
    with pytest.raises(HostProjectionContractError):
        HostCurrentEffectAuthorizer(bridge).authorize_bound_owner_tool(registration, HardPermission.WORKSPACE_WRITE)
    assert len(gateway.calls) == 1


@pytest.mark.parametrize("event_factory", [event_for_occurrence, notification_event_for_occurrence])
def test_background_automation_cannot_borrow_a_concurrent_native_request(event_factory):
    now = utc_now()
    plan = task(kind=ScheduleKind.ONCE, next_fire_at=now)
    key = occurrence_key_for(plan.schedule_id, now)
    event = event_factory(plan, ScheduleOccurrence(
        occurrence_key=key, schedule_id=plan.schedule_id, scheduled_for=now,
        deduplication_key=f"schedule:{key}", status=ScheduleOccurrenceStatus.CLAIMED,
    ))
    scheduled_run, foreground_run = new_run_id(), new_run_id()
    events = {scheduled_run: event, foreground_run: message_event("foreground")}
    gateway = _Gateway()
    bridge = _SidecarYichenHostBridge(gateway)
    bridge.install_connector_ingress("native-worker-service")
    bridge.bind_self_repair(events.__getitem__, None)
    bridge.begin("direct-main-window")
    bridge.bind_run(foreground_run, "direct-main-window")
    for request in (
        lambda: bridge.request(scheduled_run, "a.normal.gateway.operation", {}),
        lambda: bridge.query_generated_chart(scheduled_run, {}),
    ):
        with pytest.raises(SidecarHostGatewayError, match="sidecar.host_gateway_context_unavailable"):
            request()
    assert gateway.calls == []

    assert bridge.request(foreground_run, "a.normal.gateway.operation", {}) == {"accepted": True}
    with pytest.raises(SidecarHostGatewayError, match="sidecar.host_gateway_context_invalid"):
        bridge.request(foreground_run, BEICHEN_GOVERNANCE_AUTHORIZE_BOUND_OWNER_OPERATION, {})
    assert gateway.calls == [("direct-main-window", "a.normal.gateway.operation", {})]


@pytest.mark.parametrize("registered,cancel_before_effect", [(False, False), (True, False), (True, True)])
def test_autonomous_model_tool_checks_durable_run_and_consumed_grant(
    tmp_path, registration, registered, cancel_before_effect,
):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    state.start()
    authority = registration if registered else None
    claimed_at = utc_now()
    plan = state.schedules.create(task(kind=ScheduleKind.ONCE, next_fire_at=claimed_at).model_copy(
        update={"registered_authority": authority},
    ))
    occurrence = state.schedules.claim_due(plan.schedule_id, claimed_at)
    assert occurrence is not None
    event = event_for_occurrence(plan, occurrence)
    assert event.execution is not None and event.deduplication_key is not None
    submission = state.run_repository.register_event(
        event, scheduling_key=event.session.session_id, confirmation_policy=SameActorConfirmationPolicy(),
    )
    run_id = submission.run_id
    state.schedules.mark_submitted(occurrence, trigger_event_id=event.event_id, run_id=run_id)
    state.run_repository.claim_for_execution(run_id, generation=1, lease_id="run-lease")
    schedules = ScheduleService(state.schedules, find_run=state.run_repository.get)
    admissions = AutonomousToolAdmissions(
        lambda context: _resolve_autonomous_run_authority(schedules, context),
        state.tool_executions.owns_active_granted_execution,
    )
    calls = []
    delivered = []

    def check(token, phase):
        return admissions.check({"invocation_ref": token, "phase": phase}, cancelled=lambda: False)

    class NativeGateway:
        def request(self, *, parent_request_id, operation, payload, timeout_seconds):
            calls.append((parent_request_id, operation, payload))
            assert parent_request_id == "native-worker-service" and operation == AUTONOMOUS_TOOL_EXECUTE_OPERATION
            assert set(payload) == {"invocation_ref"}
            token = payload["invocation_ref"]
            with pytest.raises(SidecarHostGatewayError):
                check(token, "current")
            proof = check(token, "take")
            with pytest.raises(SidecarHostGatewayError):
                check(token, "take")
            expected = (bound_owner_expectations(authority, HardPermission.WORKSPACE_WRITE)
                        if authority is not None else None)
            expected_session = hashlib.sha256(("beichen.autonomous.session\0" + event.session.session_id).encode()).hexdigest()[:32]
            assert proof == {"current": True, "tool_group": WORKBENCH_CONTROL_GROUP, "session_id": expected_session,
                             "command": {"action": "decide", "arguments": arguments,
                                         "operation_id": proof["command"]["operation_id"]},
                             "registered_owner": expected}
            if cancel_before_effect:
                state.schedules.cancel(plan.schedule_id)
            assert check(token, "current") == {"current": True}
            delivered.append(proof["command"])
            return {"status": "observed"}

    bridge = _SidecarYichenHostBridge(NativeGateway())
    bridge.autonomous_tools = admissions
    bridge.install_connector_ingress("native-worker-service")
    bridge.bind_self_repair(lambda rid: state.run_repository.get(rid).root_event, None)
    bridge.begin("unrelated-main-window")
    entry = next(entry for entry in WorkbenchControlCapabilityProvider(bridge).load()
                 if entry.definition.llm_name == "workbench_decide")
    registry, executor, _, catalog, context = setup_executor(tmp_path, [entry], repository=state.tool_executions)
    arguments = {"project_id": "a" * 32, "conversation_id": "b" * 32, "owner_epoch": 3,
                 "card_id": "c" * 32, "decision": "approve"}
    try:
        invocation = _disclosed_invocation(state, replace(
            context, run_id=run_id, event_id=event.event_id, source=event.source, actor=event.actor,
            session=event.session, reply_target=event.reply_target, execution_context=event.execution,
            root_event=event, trigger_event=event, runtime_generation=1, model_configuration_revision=1,
            logical_work_thread=LogicalWorkThreadRef(),
        ), entry.definition)
        thread = invocation.logical_work_thread
        assert thread is not None
        invocation = replace(invocation, caller_binding=ToolExecutionCallerBinding(
            origin_kind=ToolExecutionOriginKind.MODEL, run_id=run_id, invocation_id=invocation.invocation_id,
            source_adapter=event.source.adapter, source_instance_id=event.source.instance_id,
            logical_thread_id=thread.thread_id, logical_thread_generation=thread.generation, thread_bound=True,
        ))
        state.run_repository.advance_phase(run_id, HubRunPhase.EXECUTING_TOOL,
                                           current_invocation_id=invocation.invocation_id,
                                           generation=1, lease_id="run-lease")
        call = ToolCallItem(tool_name=entry.definition.llm_name, arguments=arguments, provider_call_id="provider_decide")
        result = executor.execute_ordered([call], catalog=catalog, context=invocation).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED, result
        assert isinstance(result.output, dict)
        assert result.output["status"] == ("rejected" if cancel_before_effect else "observed")
        assert len(calls) == 1 and len(delivered) == (0 if cancel_before_effect else 1)
        with pytest.raises(SidecarHostGatewayError):
            check(calls[0][2]["invocation_ref"], "current")
        replay = executor.execute_ordered([call], catalog=catalog, context=invocation).results[0]
        assert replay.execution_id == result.execution_id and len(calls) == 1
    finally:
        executor.stop()
        registry.stop()
        state.stop()
