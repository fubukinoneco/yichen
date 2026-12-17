import json
from dataclasses import replace
from datetime import timedelta
from threading import RLock
from time import monotonic
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator

from core.llm_core import ChatOutput, ToolCall, ToolCallOutputItem
from core.beichen_hub.capabilities.execution_evidence import ToolExecutionOriginKind
from core.beichen_hub.capabilities.packages import (
    BECHEN_CAPABILITY_PACKAGES, D0_CAPABILITY_IDS, metadata_for_capability, package_operation_guide,
)
from core.beichen_hub.capabilities.workbench_control import WorkbenchControlCapabilityProvider
from core.beichen_hub.capabilities.yichen_gateway import WORKBENCH_TASK_SUBMIT_TOOL_ID
from core.beichen_hub.connectors.native import NativeInteractionConnector
from core.beichen_hub.contracts import (
    CapabilityPolicyOutcome, CapabilitySideEffect, ConfirmationGrant, ControlMode, InteractionDecision, InteractionKind,
    HubRunStatus, ToolExecutionStatus, canonical_json_hash, new_invocation_id, new_run_id, utc_now,
)
from core.beichen_hub.contracts.common import new_tool_call_id, new_wait_id
from core.beichen_hub.errors import HUB_AGENT_PROTOCOL_INVALID, HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess
from core.beichen_hub.sidecar_application import _SidecarYichenHostBridge, _public_conversation_run_failure
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder
from core.conversation_framework.beichen_control import workbench_agents
from core.conversation_framework.native_host import NATIVE_CALLBACK, NATIVE_DIALOG_ROUTE, NATIVE_ROUTE
from core.yichen_llm_workbench.v2.sidecar_runtime import SIDECAR_BEICHEN_TASK_PORT_REF
from core.shared.workbench_control_wire import (
    BEICHEN_CONTROL_CURRENT, BEICHEN_CONTROL_GATEWAY, BEICHEN_CONTROL_INVOKE,
    WORKBENCH_CONTROL_GROUP, WORKBENCH_HEADLESS_TASK_GROUP, WORKBENCH_SCHEDULE_GROUP, action_schema,
)
from tests.beichen_hub.test_agent_runner import build_runtime, final_output, wait_until
from tests.beichen_hub.test_conversation_diagnostics import _Responder, _TraceCapture, _record, _request, _sidecar
from tests.yichen_llm_workbench.v2.test_native_schedule_dispatch import (
    _SCOPE, _START, clock, directory, production, result, uid,
)


_PARENT = "native-local-beichen-request"
_RUN = "local-beichen-run"
_SESSION = "native-local-beichen-session"
_TARGET_FIELDS = ("project_id", "conversation_id", "owner_epoch")
_CONVERSATION = "conversation.framework."


class _NativeGatewayFixture:
    """Host half of the private callback; the byte stream and owner are real."""

    def __init__(self, pipe):
        self.pipe = pipe
        self.owner_access = True
        self.live = True
        self.scope = dict(_SCOPE)
        self.cleanup_requests = []

    def request(self, *, parent_request_id, operation, payload, timeout_seconds):
        assert parent_request_id == _PARENT and operation == BEICHEN_CONTROL_GATEWAY
        assert timeout_seconds == 7
        authority = payload.pop("approval", None)
        request_id = "beichen-control-" + uid()
        def respond(frame, current):
            if frame["operation"] == BEICHEN_CONTROL_CURRENT:
                return self.live and frame["parent_request_id"] == request_id and frame["payload"] == {}
            if frame["operation"] == NATIVE_CALLBACK and frame["parent_request_id"] == NATIVE_ROUTE:
                packet = frame["payload"]
                if packet["action"] == "browser.close_owned" and self.live and all(
                        packet[key] == expected for key, expected in _SCOPE.items()):
                    self.cleanup_requests.append(packet["payload"])
                    return {"closed": 0}  # This fixture owns no native browser views.
            return current

        self.pipe.callback_override = respond
        try:
            return result(self.pipe.call(BEICHEN_CONTROL_INVOKE,
                {**self.scope, "beichen_session": _SESSION, "command": payload,
                 "local_owner_access": self.owner_access, **({"delete_approval": authority} if authority else {})},
                native=False, request_id=request_id))
        finally:
            self.pipe.callback_override = None


def _fixture_tools(pipe):
    gateway = _NativeGatewayFixture(pipe)
    bridge = _SidecarYichenHostBridge(gateway)
    gateway.bridge = bridge
    bridge.begin(_PARENT)
    bridge.bind_run(_RUN, _PARENT)
    handlers = {reg.definition.llm_name: reg.handler for reg in WorkbenchControlCapabilityProvider(bridge).load()}

    def call(action, arguments=None, *, run=_RUN):
        context = SimpleNamespace(run_id=run, current_execution_id=uid(), is_cancelled=lambda: False)
        return handlers[f"workbench_{action}"].execute({} if arguments is None else arguments, context)

    return gateway, call


def _target(row):
    return {key: row[key] for key in _TARGET_FIELDS}


def _assert_visible_completion(pipe, target, receipt):
    # Use the same authenticated event read that the normal conversation uses;
    # do not inspect fixture storage or infer a terminal from a provider call.
    after_sequence = 0
    observed = []
    deadline = monotonic() + 10
    while monotonic() < deadline:
        page = result(pipe.call("llm.interactive.events.read", {
            "project_id": target["project_id"], "conversation_id": target["conversation_id"],
            "after_sequence": after_sequence, "wait_ms": 1000,
        }))
        assert not page["tail_incomplete"]
        after_sequence = page["next_sequence"]
        for event in page["events"]:
            info = event["payload"]
            if (event["kind"] == "turn.state" and info.get("turn_id") == receipt["turn_id"]
                    and info.get("turn_epoch") == receipt["turn_epoch"]):
                if info.get("state") == "completed":
                    return
                observed.append({key: info[key] for key in ("state", "code", "diagnostic_code") if key in info})
                assert info.get("state") not in {"failed", "interrupted", "unknown"}, observed
    pytest.fail(f"The exact turn never reached a visible terminal: {observed}")


def test_beichen_reuses_normal_session_link_create_and_send(production):
    pipe = production.pipe
    project = result(pipe.call(_CONVERSATION + "project.create", {"title": "Fixture project", "mutation_id": uid()}))
    source = directory(pipe.call, project["project"]["project_id"])
    origin_text = "Implement handoff stage A; stage B is next."
    source_receipt = result(pipe.call(_START, {**source, "text": origin_text, "request_id": uid()}))
    _assert_visible_completion(pipe, source, source_receipt)

    _, tool = _fixture_tools(pipe)
    [source_row] = tool("targets", {"project_id": source["project_id"]})["targets"]
    identity = result(pipe.call(_CONVERSATION + "agent.view", source))["self"]
    expected_link = (f"yichen://workbench/{_SCOPE['workspace_id']}/{source['project_id']}/"
                     f"{source['conversation_id']}?agent_uid={identity['agent_uid']}")
    assert source_row["link"] == expected_link
    assert tool("targets", {"agent_uid": identity["agent_uid"]})["targets"] == [source_row]
    assert tool("agents", _target(source_row))["agent"]["agent_uid"] == identity["agent_uid"]
    assert tool("projects")["projects"][0]["project_id"] == source["project_id"]
    assert "directory_display_path" not in source_row
    assert [(part["role"], part["text"]) for part in tool("history", _target(source_row))["messages"]] == [
        ("user", origin_text), ("assistant", "fixture reply"),
    ]

    destination = tool("create", {"title": "Continue stage B", "project_id": source["project_id"]})["target"]
    assert destination["project_id"] == source["project_id"]
    assert destination["conversation_id"] != source["conversation_id"]
    prompt = f"Continue stage B after the completed stage A in {source_row['link']}."
    sent = tool("send", {**_target(destination), "text": prompt})
    assert sent["receipt"]["disposition"] == "accepted"
    assert tool("receipt", {**_target(destination), "action": "send", "operation_id": sent["operation_id"]})[
        "receipt"] == sent["receipt"]
    _assert_visible_completion(pipe, destination, sent["receipt"])
    assert production.seen[-1]["messages"][-1]["content"] == prompt
    assert tool("status", _target(destination))["terminal"]["turn_id"] == sent["receipt"]["turn_id"]


@pytest.mark.parametrize("case", [
    "gateway_error", "malformed_result", "explicit_unknown", "trace_failure",
    "busy", "denied", "other_tool", "model_protocol",
])
def test_workbench_send_outcome_unknown_diagnostics(production, tmp_path, case):
    target = _target({**directory(production.pipe.call), "owner_epoch": 0})
    stage_name = "agent.workbench_send_outcome_unknown"

    class Gateway(_NativeGatewayFixture):
        attempted = 0
        accepted = None

        def request(self, **request):
            self.attempted += 1
            if case in {"busy", "denied"}:
                raise SidecarHostGatewayError(_CONVERSATION + "beichen_control_" + case)
            reply = super().request(**request)
            if request["payload"]["action"] == "send":
                self.accepted = reply["receipt"]
                assert reply["status"] == "observed" and self.accepted["disposition"] == "accepted"
            if case == "gateway_error":
                raise SidecarHostGatewayError("sidecar.host_request_rejected")
            return {"status": "unrecognized" if case == "malformed_result" else "outcome_unknown"}

    transport = Gateway(production.pipe)
    bridge = _SidecarYichenHostBridge(transport)
    bridge.begin(_PARENT)
    action = "status" if case == "other_tool" else "send"
    name = f"workbench_{action}"
    entry = next(reg for reg in WorkbenchControlCapabilityProvider(bridge).load() if reg.definition.llm_name == name)
    # Preselect the real tool; this test does not exercise disclosure navigation.
    registration = replace(entry, definition=entry.definition.model_copy(update={"package_id": None}))
    arguments = target if action == "status" else {**target, "text": "PRIVATE synthetic correction"}
    output = ChatOutput(
        items=[ToolCallOutputItem(tool_call=ToolCall(call_id="fixture-call", name=name, arguments=arguments))],
        finish_reason="length" if case == "model_protocol" else None,
    )
    _, source = _record("workbench-send-diagnostics")
    runtime, llm, recorder, _, _ = build_runtime(
        tmp_path, [output, final_output()], registrations=(registration,),
        primary_route_provider=lambda: {"channel_id": "fixture", "model_id": "fixture"},
    )
    trace = _TraceCapture()
    capture = XingshiRecorder(trace)

    def record_error(**fields):
        if case == "trace_failure" and fields["name"] == stage_name:
            raise OSError("Fixture diagnostic sink failure")
        capture.record_error(**fields)

    recorder.record_error = record_error
    runtime.start()
    try:
        run = runtime.submit_event_with_acceptance(
            source.root_event, lambda accepted: bridge.bind_run(accepted.run_id, _PARENT),
        )
        rejected = case in {"busy", "denied"}
        expected = HubRunStatus.COMPLETED if rejected else HubRunStatus.FAILED
        wait_until(lambda: runtime.get_run(run.run_id).status == expected, timeout=10)
        record = runtime.get_run_record(run.run_id)
        assert len(llm.requests) == (2 if rejected else 1)
        assert transport.attempted == (0 if case == "model_protocol" else 1)

        for result_row, error in recorder.results:
            capture.record_tool_execution_result(result_row, root_event=record.root_event, internal_error=error)
        sidecar, _, _ = _sidecar(record, tuple(sorted(trace.records, key=lambda row: row.occurred_at, reverse=True)))
        response = _Responder()
        sidecar._handle_conversation_diagnostics(_request("workbench-send-diagnostics"), response)
        assert response.failure is None and response.result["lookup_status"] == "found"
        marks = [row for row in trace.records if row.name == stage_name]

        if rejected:
            assert "failure" not in response.result and not marks and not production.seen
            [(rejection, _)] = recorder.results
            assert rejection.output["status"] == "rejected"
            assert rejection.output["code"] == _CONVERSATION + "beichen_control_" + case
            return

        failure = response.result["failure"]
        assert failure["failure_code"] == HUB_AGENT_PROTOCOL_INVALID
        assert _public_conversation_run_failure(record.state) == ("beichen.agent_protocol_invalid", False)
        if case == "model_protocol":
            assert failure["stage"] == "agent.protocol_invalid"
            assert not marks and not recorder.results and not production.seen
            return

        [(tool_result, _)] = recorder.results
        assert tool_result.status == ToolExecutionStatus.UNCERTAIN
        assert tool_result.error_code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
        assert failure["incomplete"] is True
        if case in {"other_tool", "trace_failure"}:
            assert failure["stage"] is None and failure["root_cause_gap"] == "failure_stage_unavailable"
            assert not marks
        else:
            assert failure["stage"] == stage_name and failure["root_cause_gap"] == "structured_root_cause_unavailable"
            [mark] = marks
            assert (mark.run_id, mark.invocation_id, mark.tool_call_id) == (
                run.run_id, record.state.current_invocation_id, tool_result.tool_call_id,
            )
            assert mark.payload == {"execution_id": tool_result.execution_id}

        if case == "other_tool":
            assert not production.seen
            return

        operation_id = tool_result.output["operation_id"]
        assert operation_id == canonical_json_hash(["beichen.workbench.control.v1", tool_result.execution_id])[:32]
        view = json.dumps(response.result)
        assert all(secret not in view for secret in (operation_id, "PRIVATE synthetic correction", "operation_id"))
        read_gateway, read = _fixture_tools(production.pipe)
        receipt_args = {**target, "action": "send", "operation_id": operation_id}
        assert read("receipt", receipt_args)["receipt"] == transport.accepted
        assert read("receipt", {**receipt_args, "operation_id": uid()})["receipt"] is None
        read_gateway.owner_access = False
        assert read("receipt", receipt_args)["status"] == "rejected"
        _assert_visible_completion(production.pipe, target, transport.accepted)
        assert len(production.seen) == 1
    finally:
        runtime.stop()


def test_beichen_retains_native_owner_scope_inside_a_project_plugin(production, tmp_path):
    pipe = production.pipe
    folder = tmp_path / "plugin-folder"
    folder.mkdir()
    pipe.callback_override = lambda frame, current: ({"path": str(folder)}
        if frame["operation"] == NATIVE_CALLBACK and frame["parent_request_id"] == NATIVE_DIALOG_ROUTE
        and frame["payload"]["action"] == "directory.select" else current)
    try:
        selected = result(pipe.call(_CONVERSATION + "project.directory.select", {"request_id": uid()}))
    finally:
        pipe.callback_override = None
    project = result(pipe.call(_CONVERSATION + "project.create", {"title": "Plugin fixture", "mutation_id": uid(),
        "directory_selection_ref": selected["directory_selection_ref"]}))["project"]
    source = directory(pipe.call, project["project_id"])
    request = {"mutation_id": uid(), "project_id": project["project_id"], "expected_revision": project["revision"],
               "directory_access": {entry["grant_ref"]: "read" for entry in project["directories"]},
               "purpose": "Continue a local conversation"}

    def phase(kind, **data):
        return result(pipe.call(_CONVERSATION + "project.plugin.convert", request,
                                scope={**_SCOPE, "project_plugin_phase": {"kind": kind, **data}}))

    claim = phase("begin")
    registration = {"operation_id": claim["operation_id"], "registration_revision": 1,
        "registration_id": "toolreg_" + uid(), "skill": {"package_id": "user.tools.imported_agent_skill.s_yichen_project_"
            + claim["plugin_id"], "version": "a" * 64, "content_pin": "b" * 64}}
    assert phase("complete", operation_id=claim["operation_id"], registration=registration, withdrawal=None,
                 access_revision=1)["status"] == "committed"

    _, tool = _fixture_tools(pipe)
    [visible_project] = tool("projects")["projects"]
    assert visible_project["project_id"] == source["project_id"] and visible_project["kind"] == "project_plugin"
    [row] = tool("targets", {"project_id": source["project_id"]})["targets"]
    assert row["conversation_id"] == source["conversation_id"] and row["kind"] == "project_plugin"
    sent = tool("send", {**_target(row), "text": "Continue within the original project plugin"})
    assert sent["receipt"]["disposition"] == "accepted"
    _assert_visible_completion(pipe, source, sent["receipt"])


def test_owner_scope_requires_current_source_and_never_falls_back(production):
    pipe = production.pipe
    source = {**directory(pipe.call), "owner_epoch": 0}
    gateway, tool = _fixture_tools(pipe)
    assert tool("history", source)["status"] == "observed"
    assert tool("history", {**source, "local_owner_access": True})["status"] == "rejected"
    assert tool("history", {**source, "owner_epoch": 1})["status"] == "rejected"
    assert tool("targets", run="another-run")["code"] == "sidecar.host_gateway_context_unavailable"
    # A connector Run must stay denied even if it also has a native parent entry.
    gateway.bridge._connector_run_authorities[_RUN] = ("remote-connector", monotonic() + 30)
    assert tool("targets")["code"] == "sidecar.host_gateway_context_unavailable"
    gateway.bridge._connector_run_authorities.clear()

    gateway.owner_access = False
    assert tool("targets")["targets"] == []
    assert tool("history", source)["status"] == "rejected"
    gateway.owner_access = True
    gateway.live = False
    assert tool("targets")["code"] == _CONVERSATION + "beichen_control_denied"
    gateway.live = True
    for other in ({"workspace_id": "other-workspace"}, {"owner_person_id": "other-person"},
                  {"identity_epoch": "replaced-login"}):
        gateway.scope = {**_SCOPE, **other}
        assert tool("targets")["code"] == _CONVERSATION + "native_identity_changed"


def test_cold_disclosure_has_one_control_root_and_a_separate_headless_branch():
    definitions = [reg.definition for reg in WorkbenchControlCapabilityProvider(None).load()]
    assert {definition.package_id for definition in definitions} == {
        WORKBENCH_CONTROL_GROUP, WORKBENCH_HEADLESS_TASK_GROUP, WORKBENCH_SCHEDULE_GROUP,
    }
    [root] = [package for package in BECHEN_CAPABILITY_PACKAGES if package.package_id == WORKBENCH_CONTROL_GROUP]
    [branch] = [package for package in BECHEN_CAPABILITY_PACKAGES if package.package_id == WORKBENCH_HEADLESS_TASK_GROUP]
    assert root.parent_package_id is None
    assert branch.parent_package_id == root.package_id
    assert branch.display_name == "对话工作台无头子智能体"
    assert not SequenceResourcesAccess.supports_workbench_group(branch.package_id)
    assert SequenceResourcesAccess.workbench_group_forbidden(branch.package_id)
    assert all(definition.capability_id not in D0_CAPABILITY_IDS and not metadata_for_capability(definition)["foundational"]
               for definition in definitions)
    assert all(not definition.capability_id.endswith("task_submit") for definition in definitions)
    assert WORKBENCH_TASK_SUBMIT_TOOL_ID == "yichen.workbench.task_submit"
    headless = {definition.llm_name: definition for definition in definitions if definition.package_id == branch.package_id}
    assert set(headless) == {"workbench_task_list", "workbench_task_get", "workbench_task_logs", "workbench_task_cancel"}
    for name, definition in headless.items():
        assert metadata_for_capability(definition)["package_id"] == branch.package_id
        assert definition.side_effect == (CapabilitySideEffect.WRITE if name == "workbench_task_cancel" else CapabilitySideEffect.READ)
        assert definition.input_schema["additionalProperties"] is False
        assert name in package_operation_guide(branch.package_id)
        if name != "workbench_task_list":
            envelope = {"reason": "Exact request"} if name == "workbench_task_cancel" else {}
            by_task = {"execution_ref": "task:" + "a" * 64}
            by_receipt = {"local_task_id": "batk_" + "b" * 32}
            validator = Draft202012Validator(definition.input_schema)
            assert validator.is_valid({**envelope, **by_task})
            assert validator.is_valid({**envelope, **by_receipt})
            for invalid in ({}, {**by_task, **by_receipt}, {"local_task_id": by_task["execution_ref"]},
                            {**by_receipt, "owner_id": "forged"}):
                assert not validator.is_valid({**envelope, **invalid})
        else:
            assert set(definition.input_schema["properties"]) == {"cursor", "limit"}


def test_enhanced_beichen_controls_keep_workbench_self_control_schema_unchanged():
    read_actions = {"cards", "progress", "queue_list"}
    write_actions = {"decide", "answer", "queue_update", "queue_remove", "queue_reorder"}
    registrations = {reg.definition.llm_name: reg for reg in WorkbenchControlCapabilityProvider(None).load()}
    for action in read_actions | write_actions:
        reg = registrations[f"workbench_{action}"]
        assert reg.definition.package_id == WORKBENCH_CONTROL_GROUP
        assert reg.definition.capability_id not in D0_CAPABILITY_IDS
        assert reg.definition.side_effect == (CapabilitySideEffect.READ if action in read_actions else CapabilitySideEffect.WRITE)
        assert not reg.manual_confirmation_only
        assert reg.definition.input_schema["additionalProperties"] is False
        assert not {"card_approval", "card_write_access", "approval"} & reg.definition.input_schema["properties"].keys()
        with pytest.raises(KeyError):
            action_schema(action)

    for action, fields in {"send": {"attachment_ids"}, "queue": {"attachment_ids"},
                           "resume_queue": {"expected_turn_id", "expected_turn_epoch"}}.items():
        assert fields <= registrations[f"workbench_{action}"].definition.input_schema["properties"].keys()
        assert not fields & action_schema(action)["properties"].keys()
    new_receipts = {"answer", "queue_update", "queue_remove", "queue_reorder"}
    for action in new_receipts:
        args = {"project_id": uid(), "conversation_id": uid(), "owner_epoch": 0,
                "operation_id": uid(), "action": action}
        assert Draft202012Validator(registrations["workbench_receipt"].definition.input_schema).is_valid(args)
        assert not Draft202012Validator(action_schema("receipt")).is_valid(args)


def test_enhanced_workbench_reads_preserve_the_existing_exact_owner_run_gateway():
    calls = []

    class Gateway:
        def request(self, **packet):
            calls.append(packet)
            return {"status": "observed"}

    bridge = _SidecarYichenHostBridge(Gateway())
    bridge.begin(_PARENT)
    bridge.bind_run(_RUN, _PARENT)
    registrations = {reg.definition.llm_name: reg for reg in WorkbenchControlCapabilityProvider(bridge).load()}
    target = {"project_id": uid(), "conversation_id": uid(), "owner_epoch": 0}
    context = SimpleNamespace(run_id=_RUN, current_execution_id=uid(), is_cancelled=lambda: False)
    for action in ("cards", "progress", "queue_list", "receipt"):
        reg = registrations[f"workbench_{action}"]
        args = {**target, "action": "queue_update", "operation_id": uid()} if action == "receipt" else target
        assert reg.guard is None
        observed = reg.handler.execute(args, context)
        assert calls[-1] == {"parent_request_id": _PARENT, "operation": BEICHEN_CONTROL_GATEWAY, "timeout_seconds": 7.0,
                             "payload": {"action": action, "arguments": args, "operation_id": observed["operation_id"]}}
        bridge._connector_run_authorities[_RUN] = ("remote-connector", monotonic() + 30)
        try:
            assert reg.handler.execute(args, context)["code"] == "sidecar.host_gateway_context_unavailable"
        finally:
            bridge._connector_run_authorities.clear()
    assert len(calls) == 4


def test_enhanced_workbench_writes_recheck_local_operator_and_do_not_pass_core_claims():
    connector = NativeInteractionConnector()
    scope = {"owner_id": "owner", "principal_id": "native-owner", "workspace_id": "workspace",
             "desktop_session_id": _SESSION, "desktop_worker_generation": 2, "host_command_operator": True}
    captured = []
    connector.submit_text(None, channel_id="test-channel", model_id="test-model", session_id=_SESSION,
        workspace_id="workspace", actor_id="owner", trusted_host_scope=scope, text="Manage the workbench",
        external_event_id=_PARENT, event_submitter=lambda event: captured.append(event) or SimpleNamespace(model_dump=lambda **_: {}))
    root = captured.pop()
    state = SimpleNamespace(native=True, calls=[])
    caller = SimpleNamespace(origin_kind=ToolExecutionOriginKind.MODEL, origin_operation_id=None, parent_operation_id=None)
    context = SimpleNamespace(root_event=root, trigger_event=root, actor=root.actor, session=root.session,
        source=root.source, event_id=root.event_id, run_id=new_run_id(), current_execution_id=new_invocation_id(),
        is_cancelled=lambda: False, monitoring_parent_invocation_id=None, execution_caller_binding=lambda: caller)

    def unexpected_core_check(_):
        pytest.fail("only the native transport checks the optional Beichen card elevation")

    bridge = SimpleNamespace(verify_host_command_operator=lambda _ctx: state.native,
        workbench_core_approver_facts=unexpected_core_check,
        request_workbench_control=lambda _run, packet: state.calls.append(packet) or {"status": "observed"})
    registrations = {reg.definition.llm_name: reg for reg in WorkbenchControlCapabilityProvider(bridge, unexpected_core_check).load()}
    target = {"project_id": uid(), "conversation_id": uid(), "owner_epoch": 0}
    updates = {"decide": {"card_id": uid(), "decision": "approve"}, "answer": {"card_id": uid(), "option_id": "a"},
               "queue_update": {"expected_revision": 0, "entry_id": uid(), "text": "Change"},
               "queue_remove": {"expected_revision": 0, "entry_id": uid()},
               "queue_reorder": {"expected_revision": 0, "entry_ids": [uid()]},
               "send": {"text": "Send", "attachment_ids": [uid()]}, "queue": {"text": "Queue", "attachment_ids": [uid()]},
               "resume_queue": {"expected_revision": 0, "entry_id": uid(),
                                "expected_turn_id": uid(), "expected_turn_epoch": uid()}}
    for action, fields in updates.items():
        args = {**target, **fields}
        request = SimpleNamespace(arguments=args)
        reg = registrations[f"workbench_{action}"]
        assert Draft202012Validator(reg.definition.input_schema).is_valid(args)
        state.native = True
        assert reg.guard.evaluate(request, reg.definition, context).outcome == CapabilityPolicyOutcome.ALLOW
        state.native = False
        previous_calls = len(state.calls)
        with pytest.raises(HubRuntimeError, match="current authenticated owner"):
            reg.handler.execute(args, context)
        assert reg.guard.evaluate(request, reg.definition, context).outcome == CapabilityPolicyOutcome.DENY
        assert len(state.calls) == previous_calls

        state.native = True
        caller.parent_operation_id = "nested"
        assert reg.guard.evaluate(request, reg.definition, context).outcome == CapabilityPolicyOutcome.DENY
        caller.parent_operation_id = None
        observed = reg.handler.execute(args, context)
        assert state.calls[-1] == {"action": action, "arguments": args, "operation_id": observed["operation_id"]}


def test_schedule_branch_preserves_exact_tools_and_excludes_beichen_automation():
    definitions = [reg.definition for reg in WorkbenchControlCapabilityProvider(None).load()]
    packages = {package.package_id: package for package in BECHEN_CAPABILITY_PACKAGES}
    assert WORKBENCH_SCHEDULE_GROUP == "workbench.tools.schedule"
    assert packages[WORKBENCH_SCHEDULE_GROUP].parent_package_id == WORKBENCH_CONTROL_GROUP
    assert SequenceResourcesAccess.supports_workbench_group(WORKBENCH_SCHEDULE_GROUP)
    for identifier in ("beichen.behavior.automation", "beichen.behavior.automation.create"):
        assert not SequenceResourcesAccess.supports_workbench_group(identifier)
        assert SequenceResourcesAccess.workbench_group_forbidden(identifier)
    timers = {item.llm_name: item for item in definitions if item.package_id == WORKBENCH_SCHEDULE_GROUP}
    assert set(timers) == {"workbench_schedule_" + action for action in (
        "list", "get", "create", "update", "set_enabled", "remove", "receipt")}
    for name, definition in timers.items():
        assert definition.capability_id == "beichen.workbench.control." + name.removeprefix("workbench_")
        assert metadata_for_capability(definition)["package_id"] == WORKBENCH_SCHEDULE_GROUP
        assert definition.capability_id not in D0_CAPABILITY_IDS

    validator = Draft202012Validator(timers["workbench_schedule_create"].input_schema)
    target = {"kind": "existing_conversation", "project_id": "a" * 32, "conversation_id": "b" * 32}
    draft = {"title": "A plan", "prompt": "Do this only at the due time", "target": target}
    for timing in ({"kind": "after", "delay_seconds": 60}, {"kind": "once", "at_unix_ms": 1000},
                   {"kind": "interval", "start_unix_ms": 0, "interval_seconds": 60}):
        assert validator.is_valid({"definition": {**draft, "timing": timing}})
    for invalid in (True, 0, 1.5, "60"):
        assert not validator.is_valid({"definition": {**draft, "timing": {"kind": "after", "delay_seconds": invalid}}})
    after = {"kind": "after", "delay_seconds": 60}
    assert not validator.is_valid({"definition": {**draft, "timing": {**after, "at_unix_ms": 1000}}})
    assert not validator.is_valid({"definition": {**draft, "timing": after,
        "target": {**target, "conversation_id": "yichen://workbench/conversation/" + "b" * 32}}})


@pytest.mark.parametrize("target", [{"execution_ref": "task:" + "a" * 64}, {"local_task_id": "batk_" + "b" * 32}])
def test_headless_observation_uses_only_the_exact_native_run_gateway(target):
    calls = []

    class Gateway:
        def request(self, **packet):
            calls.append(packet)
            return {"status": "observed", "disposition": "active"}

    bridge = _SidecarYichenHostBridge(Gateway())
    bridge.begin(_PARENT)
    bridge.bind_run(_RUN, _PARENT)
    handler = next(reg.handler for reg in WorkbenchControlCapabilityProvider(bridge).load()
                   if reg.definition.llm_name == "workbench_task_logs")
    args = {**target, "limit": 1}
    invocation = uid()
    context = SimpleNamespace(run_id=_RUN, current_execution_id=invocation, is_cancelled=lambda: False)
    observed = handler.execute(args, context)
    assert calls == [{"parent_request_id": _PARENT, "operation": BEICHEN_CONTROL_GATEWAY,
                      "payload": {"action": "task_logs", "arguments": args, "operation_id": observed["operation_id"]},
                      "timeout_seconds": 7.0}]
    bridge._connector_run_authorities[_RUN] = ("remote-connector", monotonic() + 30)
    assert handler.execute(args, context)["code"] == "sidecar.host_gateway_context_unavailable"
    assert len(calls) == 1


def test_headless_ports_observe_and_cancel_the_actual_original_beichen_execution(production):
    def hold(_wire):
        production.started.set()
        assert production.release.wait(10)
        return {"content": "fixture reply after cancellation"}, "stop"

    def call(operation, **payload):
        return result(production.pipe.call(operation, {"schema_version": "2.0", "operation": operation, **payload},
                                           native=False))

    def scoped(action, scope, **payload):
        return result(production.pipe.call(f"beichen.llm_workbench.task.{action}", {
            "caller_scope": scope, "task": {"schema_version": "2.0", "operation": f"llm.task.{action}", **payload},
        }, native=False))

    production.scripted.append(hold)
    scope = {"person_id": _SCOPE["owner_person_id"], "workspace_id": _SCOPE["workspace_id"],
             "instance_id": "beichen-primary"}
    call_id = "call_" + uid()
    submission = scoped("submit", scope, caller_idempotency_key=call_id,
        task_port_ref=SIDECAR_BEICHEN_TASK_PORT_REF, external_task_ref=f"beichen-task:{call_id}",
        goal="Run a bounded fixture task", acceptance_contract={"summary": "Return one status", "criteria": ["Status"]})
    assert submission["admitted"] is True, submission
    execution_ref = submission["execution_ref"]
    try:
        assert production.started.wait(5)
        detail = call("llm.observation.task.get", execution_ref=execution_ref)
        assert (detail["execution_ref"], detail["task"]["origin_kind"], detail["disposition"]) == (
            execution_ref, "beichen", "active")
        logs = call("llm.observation.task.transcript", execution_ref=execution_ref, limit=2)
        assert logs["execution_ref"] == execution_ref
        assert logs["history_state"] == "live" and 1 <= len(logs["events"]) <= 2

        args = {"execution_ref": execution_ref, "caller_idempotency_key": f"beichen-cancel-{call_id}",
                "reason": "Stop the original bounded task"}
        assert call("llm.control.task.cancel", **args)["disposition"] == "not_found"
        assert scoped("cancel", {**scope, "instance_id": "other-instance"}, **args)["disposition"] == "not_found"
        cancelled = scoped("cancel", scope, **args)
        assert cancelled["execution_ref"] == execution_ref
        assert cancelled["disposition"] == "cancelling"
        assert scoped("cancel", scope, **args) == cancelled
    finally:
        production.release.set()


@pytest.mark.parametrize("has_next_child", [False, True])
def test_agent_page_does_not_return_a_cursor_that_exposes_only_other_conversations(has_next_child):
    caller = object()
    root, child, peer = ({"agent_uid": uid()} for _ in range(3))
    cursor = uid()
    target = SimpleNamespace(project_id=uid(), conversation_id=uid(), after=None, limit=1)

    def next_child(actor, project, conversation, **options):
        assert (actor, project, conversation) == (caller, target.project_id, target.conversation_id)
        assert options == {"cursor": cursor, "limit": 1, "issue_cursor": False}
        return SimpleNamespace(children=[{"agent_uid": uid()}] if has_next_child else [], peers=[peer])

    host = SimpleNamespace(_guard=RLock(), _actor=lambda: caller, _agent_page=next_child,
        agent_view=lambda *_, **__: {"self": root, "children": [child], "active_peers": [peer], "next_cursor": cursor})
    assert workbench_agents(host, target) == {"agent": root, "children": [child],
                                           "next_after": cursor if has_next_child else None}


def test_delete_pins_owner_epoch_and_revision_and_replays_exact_owner_result(production):
    pipe = production.pipe
    source = directory(pipe.call)
    gateway, tool = _fixture_tools(pipe)
    [row] = tool("targets")["targets"]
    arguments = {**_target(row), "expected_revision": row["revision"]}
    operation_id = uid()

    def delete(approval=None, **changes):
        packet = {"action": "delete", "arguments": {**arguments, **changes}, "operation_id": operation_id}
        if approval is not None:
            packet["approval"] = approval
        return gateway.request(parent_request_id=_PARENT, operation=BEICHEN_CONTROL_GATEWAY,
                               payload=packet, timeout_seconds=7)

    assert delete()["code"] == _CONVERSATION + "beichen_control_core_approval_required"
    gateway.owner_access = False
    assert delete("human_core")["status"] == "rejected"
    gateway.owner_access = True
    assert delete("human_core", owner_epoch=row["owner_epoch"] + 1)["status"] == "rejected"
    assert delete("human_core", expected_revision=row["revision"] + 1)["code"] == _CONVERSATION + "revision_conflict"
    assert tool("targets")["targets"] == [row]
    assert not gateway.cleanup_requests
    first = delete("human_core")
    assert first["status"] == "observed" and first["deleted"] == source, first
    assert delete("human_core") == first
    assert delete("human_core", expected_revision=row["revision"] + 1)["code"] == _CONVERSATION + "mutation_conflict"
    assert gateway.cleanup_requests == [_target(row)]
    assert tool("targets")["targets"] == []
    assert tool("history", _target(row))["status"] == "rejected"


def test_draft_send_only_clears_after_the_original_accepted_turn(production):
    pipe = production.pipe
    gateway, tool = _fixture_tools(pipe)
    target = _target(tool("create", {"title": "Draft acceptance"})["target"])
    draft = tool("draft_edit", {**target, "expected_revision": 0, "text": "Original chunk and tail"})["draft"]
    assert draft["revision"] == 1 and "text" not in draft
    gateway.owner_access = False
    assert tool("status", target)["status"] == "observed"
    assert tool("draft_read", {**target, "include_text": True})["code"] == _CONVERSATION + "beichen_control_denied"
    assert tool("draft_clear", {**target, "expected_revision": 1})["status"] == "rejected"
    gateway.owner_access = True
    assert tool("draft_patch", {**target, "expected_revision": 0, "find": "chunk", "replace": "section"})[
        "status"] == "rejected"
    patched = tool("draft_patch", {**target, "expected_revision": 1, "find": "chunk", "replace": "section"})["draft"]
    assert patched["revision"] == 2
    assert tool("draft_read", {**target, "include_text": True, "offset": 9, "limit": 7})["draft"]["text"] == "section"
    assert not production.seen

    sent = tool("draft_send", {**target, "expected_revision": 2})
    assert sent["receipt"]["disposition"] == "accepted"
    assert tool("draft_read", target)["draft"] == {"revision": 3, "byte_count": 0, "has_text": False, "send_pending": False}
    assert tool("receipt", {**target, "action": "draft_send", "operation_id": sent["operation_id"]})[
        "receipt"] == sent["receipt"]
    _assert_visible_completion(pipe, target, sent["receipt"])
    assert production.seen[-1]["messages"][-1]["content"] == "Original section and tail"


@pytest.mark.parametrize(("action", "task_target"), [
    ("delete", {}), ("reload", {}),
    ("task_cancel", {"execution_ref": "task:" + "a" * 64}),
    ("task_cancel", {"local_task_id": "batk_" + "b" * 32}),
])
def test_core_operation_requires_live_software_core_or_exact_native_human_confirmation(action, task_target):
    connector = NativeInteractionConnector()
    scope = {"owner_id": "owner", "principal_id": "native-owner", "workspace_id": "workspace",
             "desktop_session_id": _SESSION, "desktop_worker_generation": 2, "host_command_operator": True}
    ingress = dict(channel_id="test-channel", model_id="test-model", session_id=_SESSION,
                   workspace_id="workspace", actor_id="owner", trusted_host_scope=scope)
    captured = []

    def capture(event):
        captured.append(event)
        return SimpleNamespace(model_dump=lambda **_: {})

    connector.submit_text(None, text="Review the exact operation", external_event_id=_PARENT,
                          event_submitter=capture, **ingress)
    root = captured.pop()
    run_id, tool_call_id = new_run_id(), new_tool_call_id()
    state = SimpleNamespace(software_core=False, human_core=True, native=True, calls=[])
    facts = lambda _ctx: {"schema_version": 1, "local_core_approver": state.human_core,
                          "actor_person_id": "PID_OWNER", "write_allowed": True, "governance_revision": 2,
                          "automatic_approval_enabled": True}
    bridge = SimpleNamespace(verify_host_command_operator=lambda _ctx: state.native,
        workbench_core_approver_facts=facts,
        request_workbench_control=lambda _run, packet: state.calls.append(packet) or {"status": "observed"})
    registration = next(reg for reg in WorkbenchControlCapabilityProvider(bridge, lambda _: state.software_core).load()
                        if reg.definition.llm_name == f"workbench_{action}")
    assert registration.manual_confirmation_only
    arguments = {
        "reload": {},
        "delete": {"project_id": uid(), "conversation_id": uid(), "owner_epoch": 0, "expected_revision": 1},
        "task_cancel": {**task_target, "reason": "Stop the original task"},
    }[action]
    request = SimpleNamespace(arguments=arguments, capability_id=registration.definition.capability_id,
                              tool_call_id=tool_call_id, arguments_hash=canonical_json_hash(arguments))
    context = SimpleNamespace(root_event=root, trigger_event=root, actor=root.actor, session=root.session,
        source=root.source, event_id=root.event_id, run_id=run_id, current_execution_id=new_invocation_id(),
        current_execution_request=request, is_cancelled=lambda: False, monitoring_parent_invocation_id=None,
        execution_caller_binding=lambda: SimpleNamespace(origin_kind=ToolExecutionOriginKind.MODEL,
                                                         origin_operation_id=None, parent_operation_id=None),
        governance_caller_binding=SimpleNamespace(run_id=run_id, principal_id="PID_OWNER", governance_revision=1),
        confirmation_grant=None, automatic_confirmation_approved=True)

    decision = registration.guard.evaluate(request, registration.definition, context)
    assert decision.outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION
    if task_target:
        assert next(iter(task_target.values())) in decision.confirmation_subject
    with pytest.raises(HubRuntimeError, match="exact local core approval"):
        registration.handler.execute(arguments, context)
    assert not state.calls
    interaction_id = new_wait_id()
    connector.submit_interaction(None, run_id=run_id, interaction_id=interaction_id, interaction_kind=InteractionKind.CONFIRMATION,
        decision=InteractionDecision.ACCEPTED, text="", external_event_id="human-confirmation",
        event_submitter=capture, **ingress)
    context.trigger_event = captured.pop()
    context.confirmation_grant = ConfirmationGrant(run_id=run_id, interaction_id=interaction_id, tool_call_id=tool_call_id,
        capability_id=request.capability_id, arguments_hash=request.arguments_hash, catalog_generation=0,
        catalog_hash="a" * 64, work_mode_id=1, control_mode=ControlMode.PROJECT, session_id=_SESSION, run_revision=0,
        expires_at=utc_now() + timedelta(seconds=30))
    with pytest.raises(HubRuntimeError, match="exact local core approval"):
        registration.handler.execute({**arguments, "different_target": True}, context)
    observed = registration.handler.execute(arguments, context)
    assert observed["status"] == "observed" and state.calls[-1]["approval"] == "human_core"
    state.human_core = False
    with pytest.raises(HubRuntimeError, match="exact local core approval"):
        registration.handler.execute(arguments, context)
    context.confirmation_grant = None
    state.software_core = True
    assert registration.guard.evaluate(request, registration.definition, context).outcome == CapabilityPolicyOutcome.ALLOW
    registration.handler.execute(arguments, context)
    assert state.calls[-1]["approval"] == "beichen_core"
    state.native = False
    with pytest.raises(HubRuntimeError, match="exact local core approval"):
        registration.handler.execute(arguments, context)
