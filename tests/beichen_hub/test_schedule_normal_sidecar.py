from __future__ import annotations

import json
from datetime import timedelta

import pytest

from core.beichen_hub import sidecar_application
from core.beichen_hub.capabilities.provider import CapabilityRegistration, StaticCapabilityProvider
from core.beichen_hub.contracts import (
    CapabilityDefinition,
    CapabilityFailurePolicy,
    CapabilitySideEffect,
    HubRunStatus,
    ScheduleKind,
    TextContentPart,
    utc_now,
)
from core.beichen_hub.contracts.run import TERMINAL_STATUSES
from core.beichen_hub.contracts.schedule import ScheduleRegisteredAuthority
from core.beichen_hub.governance.contracts import HardPermission
from core.beichen_hub.information_control.contracts import ProjectionStatus
from core.beichen_hub.information_control.host_projection import (
    BEICHEN_GOVERNANCE_AUTHORIZE_BOUND_OWNER_OPERATION,
    bound_owner_expectations,
)
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    CONNECTOR_INGRESS_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION,
    SidecarApplicationRuntime,
)
from core.llm_core.contracts import Operation
from core.llm_core.llm_manager import LLMManager
from core.llm_core.remote_call.base import ProviderEvent

from .test_scheduling import task, wait_until
from .test_sidecar_application import (
    _TrustedActivityHostGateway,
    _pin_test_primary_chat,
    resource_fixture,
)


_SERVICES_PARENT = "background-native-services"
_UNRELATED_PARENT = "unrelated-foreground"
_PROBE_ID = "test.schedule.permission_probe"
_PROBE_TOOL = "test_scheduled_permission_probe"


class _ScheduleAuthorityHost(_TrustedActivityHostGateway):
    def __init__(self, grant, *, software_allowed):
        super().__init__()
        self.grant = grant
        self.software_allowed = software_allowed
        self.registration_current = True

    def request(self, *, parent_request_id, operation, payload, timeout_seconds=30.0):
        if operation not in {
            BEICHEN_GOVERNANCE_AUTHORIZE_BOUND_OWNER_OPERATION,
            CONNECTOR_INGRESS_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION,
        }:
            return super().request(parent_request_id=parent_request_id, operation=operation,
                                   payload=payload, timeout_seconds=timeout_seconds)
        self.calls.append((parent_request_id, operation, dict(payload)))
        assert parent_request_id == _SERVICES_PARENT
        permission = payload["permission"]
        result = {
            "permission": permission,
            "group_revision": 1,
            "governance_revision": 1,
        }
        if operation == BEICHEN_GOVERNANCE_AUTHORIZE_BOUND_OWNER_OPERATION:
            assert self.grant is not None
            assert payload == bound_owner_expectations(self.grant, HardPermission.WORKSPACE_WRITE)
            return {**result, "allowed": self.registration_current, "person_id": self.grant.person_id,
                    "permission_group_id": self.grant.permission_group_id}
        return {**result,
                "allowed": self.software_allowed and permission == HardPermission.WORKSPACE_WRITE.value,
                "principal_id": "beichen", "permission_group_id": "beichen-fixture-group"}


@pytest.mark.parametrize(("registered", "revoked"), [
    pytest.param(False, False, id="software-allowed"),
    pytest.param(False, True, id="software-denied"),
    pytest.param(True, False, id="registered-current"),
    pytest.param(True, True, id="registered-revoked-before-effect"),
])
def test_due_free_plan_reaches_model_and_effects_use_current_authority(tmp_path, monkeypatch, registered, revoked):
    grant = ScheduleRegisteredAuthority(
        owner_id="test-owner", native_principal_id="test-principal", workspace_id="test-workspace",
        person_id="PID_test", permission_group_id="test-person-group", governance_revision=1,
        permissions=("workspace.write",),
    ) if registered else None
    gateway = _ScheduleAuthorityHost(grant, software_allowed=registered or not revoked)
    effects, requests = [], []

    class ProbeHandler:
        def execute(self, arguments, context):
            assert arguments == {}
            assert context.governance_caller_binding is None and context.reply_target is None
            effects.append(context.run_id)
            return {"wrote": True}

    provider = StaticCapabilityProvider("schedule-test", (CapabilityRegistration(
        definition=CapabilityDefinition(
            capability_id=_PROBE_ID, llm_name=_PROBE_TOOL,
            description="In-memory fixture for a workspace write effect.",
            input_schema={"type": "object", "properties": {}, "additionalProperties": False},
            canonical_action_ref="workspace.write", side_effect=CapabilitySideEffect.WRITE,
            failure_policy=CapabilityFailurePolicy.CONTINUE, foundational=True,
        ),
        handler=ProbeHandler(),
    ),))
    application_factory = sidecar_application.BeichenApplication

    def with_probe(*args, additional_capability_providers=(), **kwargs):
        return application_factory(*args, additional_capability_providers=(*additional_capability_providers, provider),
                                   **kwargs)

    monkeypatch.setattr(sidecar_application, "BeichenApplication", with_probe)
    create_adapter = LLMManager._create_adapter

    def counted_adapter(manager, channel):
        adapter = create_adapter(manager, channel)
        if channel.channel_id != "local_test" or channel.adapter != "test_placeholder":
            return adapter
        execute = adapter.execute

        def respond(request, *args, **kwargs):
            if request.operation == Operation.CHAT:
                requests.append(request)
                step = len(requests)
                if step == 1:
                    name = "beichen_describe_capability"
                    arguments = {"name": _PROBE_ID, "target_kind": "tool"}
                elif step == 2:
                    if registered and revoked:
                        # Revoke after admission and disclosure, before the first write effect.
                        gateway.registration_current = False
                    name, arguments = _PROBE_TOOL, {}
                else:
                    return execute(request, *args, **kwargs)
                assert name in {tool.name for tool in request.tools}
                request = request.model_copy(update={"metadata": {**request.metadata, "placeholder_tool_call": {
                    "name": name, "arguments": arguments, "call_id": f"schedule-probe-{step}",
                }}})
            return execute(request, *args, **kwargs)

        def stream(request):
            result = respond(request)
            yield ProviderEvent(kind="completed", data=result.data, usage=result.usage)

        adapter.execute = respond
        adapter.stream = stream
        return adapter

    monkeypatch.setattr(LLMManager, "_create_adapter", counted_adapter)
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")),
    )
    _pin_test_primary_chat(roots)
    runtime = SidecarApplicationRuntime(roots)
    runtime.start(host_gateway=gateway)
    try:
        application = runtime.application
        assert application is not None
        bridge = runtime.yichen_bridge
        assert bridge is not None
        bridge.install_connector_ingress(_SERVICES_PARENT)
        if revoked:
            bridge.begin(_UNRELATED_PARENT)
        body = "Exact standalone free-plan message for the due run."
        seed = task(kind=ScheduleKind.ONCE, next_fire_at=utc_now() + timedelta(milliseconds=200))
        plan = application.runtime_state.schedules.create(seed.model_copy(update={
            "content": [TextContentPart(text=body)],
            "registered_authority": grant,
        }))
        wait_until(lambda: application.runtime_state.schedules.get(plan.schedule_id).last_run_id, timeout=8)
        run_id = application.runtime_state.schedules.get(plan.schedule_id).last_run_id
        assert run_id is not None
        wait_until(lambda: application.runtime.get_run(run_id).status in TERMINAL_STATUSES, timeout=8)
        state = application.runtime.get_run(run_id)
        assert state.status == HubRunStatus.COMPLETED, state.failure_code
        occurrence, = application.runtime_state.schedules.list_occurrences(plan.schedule_id)
        assert occurrence.run_id == run_id
        event = application.runtime.get_run_record(run_id).root_event
        assert event.reply_target is None
        assert event.session.session_id == f"automation:{plan.schedule_id}"
        assert event.actor.external_id != plan.actor.external_id
        assert "registered_authority" not in event.model_dump_json()
        information = application.information_control.final_information_for_event(event.event_id)
        assert information is not None
        assert information.identity.status == information.governance.status == ProjectionStatus.NOT_REQUESTED
        assert information.identity.canonical_subject_id is None
        assert len(requests) == 3
        messages = requests[0].input.messages
        assert any(message.role == "user" and any(part.text == body for part in message.content) for message in messages)
        operation = (BEICHEN_GOVERNANCE_AUTHORIZE_BOUND_OWNER_OPERATION if registered
                     else CONNECTOR_INGRESS_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION)
        checks = [(parent, op) for parent, op, payload in gateway.calls
                  if payload.get("permission") == "workspace.write"]
        assert len(checks) >= (2 if registered else 1) and set(checks) == {(_SERVICES_PARENT, operation)}
        assert not any(parent == _UNRELATED_PARENT or op == "xingshi.identity.resolve"
                       for parent, op, _ in gateway.calls)
        result_text, = [part.text for message in requests[-1].input.messages
                        if message.role == "tool" and message.tool_call_id == "schedule-probe-2"
                        for part in message.content]
        result = json.loads(result_text)
        if revoked:
            assert not effects
            assert result["status"] == "denied"
            reason = "cannot use Beichen's own authority" if registered else "governance authority denied"
            assert reason in result["error"]
        else:
            assert effects == [run_id] and result == {"status": "succeeded", "output": {"wrote": True}}
    finally:
        runtime.stop()
