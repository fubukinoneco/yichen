"""Original Workbench owners against the real Skill package owner; synthetic native peer/HTTP."""
from __future__ import annotations

import json
from threading import Event
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.beichen_hub.sequence_protocol.caller_access import CallerAccessTarget
from core.beichen_hub.sequence_protocol.interfaces import ProtocolInterfaceRegistry
from core.beichen_hub.sequence_protocol.monitoring_owner import SequenceProtocolMonitor, owned_monitoring_resource
from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess
from core.beichen_hub.sequence_protocol.shared_skill_materials import SharedSkillMaterials
from core.beichen_hub.capabilities.tool_package_contracts import ToolBindingKind
from core.beichen_hub.capabilities.disclosure_directory import CapabilityDisclosureDirectory
from core.conversation_framework.native_host import NativeConversationHost
from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF, create_agent_tool_bundle
from core.shared.sequence_skill_wire import (
    BEICHEN_SKILL_TASK_PORT_REF, SKILL_OPERATION, SKILL_READ_CAPABILITY, SKILL_READ_DESCRIPTOR_REF, SKILL_ROUTE,
)
from core.yichen_llm_workbench.sidecar_protocol import SIDECAR_PROTOCOL_VERSION, SidecarHostGateway, SidecarHostGatewayError
from core.yichen_llm_workbench.v2.agent_runtime.contracts import StartTurnRequest
from core.yichen_llm_workbench.v2.production_config import _merge_managed_non_web_tool_bundles
from core.yichen_llm_workbench.v2.sequence_skill_transport import (
    SkillChildMaterial, SkillUnavailable, request_material, skill_tool_bundle,
)
from core.yichen_llm_workbench.v2.task_tool_prepare import prepare_module_private_tools
from tests.beichen_hub.test_standard_skill_integration import _import, _skill_files, graph  # noqa: F401
from tests.beichen_hub.test_sequence_monitoring_owner import eventually, start as start_monitor, stop as stop_monitor
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.current_runtime.test_current_task_flow import proposal_response, response, task_state
from tests.yichen_llm_workbench.current_runtime.test_task_prepared_docking import native_draft_declaration
from tests.yichen_llm_workbench.current_runtime.test_task_runtime_attachments import payload
from tests.yichen_llm_workbench.v2.test_module_task_authorization import native_registration, register, submit_scope
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call
from tests.yichen_llm_workbench.v2.test_task_tool_prepare import declaration


_BODY = "Use the synthetic Skill marker after reading the permitted reference alpha."
_CHILD_GOAL = "Return the delegated conclusion."
_INTERACTIVE_SCOPE = {"owner_person_id": "person-a", "subject_id": "principal-a", "identity_epoch": "epoch-a",
                      "workspace_id": "workspace-a", "workbench_worker": "worker-a:1"}


@pytest.mark.parametrize("native_code", ["sidecar.host_gateway_unavailable", "sidecar.host_request_timed_out"])
def test_skill_material_transport_maps_original_workbench_gateway_errors(native_code):
    gateway = SidecarHostGateway()
    if native_code == "sidecar.host_request_timed_out":
        # Inject native's terminal timeout frame for the real correlation ID
        # instead of sleeping for the request budget.
        class NativePeer:
            def write(self, frame):
                gateway.resolve({"type": "host_failure", "protocol_version": SIDECAR_PROTOCOL_VERSION,
                                 "gateway_request_id": frame["gateway_request_id"], "code": native_code})
        gateway.bind(NativePeer())
    with pytest.raises(SkillUnavailable, match="^sequence_skill_unavailable$") as caught:
        request_material(gateway, SKILL_ROUTE, SKILL_OPERATION, {"kind": "offer"})
    assert isinstance(caught.value.__cause__, SidecarHostGatewayError)
    assert caught.value.__cause__.code == native_code
    assert not gateway._pending


@pytest.fixture
def materials(graph, tmp_path):
    candidate = _import(graph, _skill_files(body=_BODY, flow=True))
    registered = graph.call("beichen_tools_register_package", {"candidate_id": candidate["candidate_id"]}).output
    assert registered["catalog_loaded"]
    access = SequenceResourcesAccess(graph.state, graph.tools, graph.protocols, graph.registry)
    monitor = SequenceProtocolMonitor(tmp_path / "monitor.db")
    start_monitor(monitor)
    interfaces = ProtocolInterfaceRegistry()
    interfaces.start()
    owner = SharedSkillMaterials(SimpleNamespace(tool_package_author=graph.tools, sequence_resources_access=access,
        managed_skill_owner=SimpleNamespace(runtime=SimpleNamespace(monitoring=monitor)),
        persona_store=graph.persona, capability_registry=graph.registry, sequence_protocols=graph.protocols,
        sequence_interfaces=interfaces, tool_disclosure_directory=CapabilityDisclosureDirectory(graph.state.capability_directory),
        managed_mcp_owner=graph.tools.binding_resolver.mcp_owner, runtime_state=graph.state))
    target = CallerAccessTarget(kind="skill", id=candidate["package_id"])
    cancel = Event()

    def call(action, **fields):
        return owner.handle("skill_" + action, fields, cancel)

    def set_visibility(enabled):
        original = access.inspect(target)
        return access.set_flags(operation_id=uuid4().hex, actor_id="owner", caller="native_admin", target=target,
            flags={"beichen": True, "workbench": enabled}, expected_revision=original.revision,
            authorize=lambda *_: True)

    scope = {**_INTERACTIVE_SCOPE, "project_id": "b" * 32, "conversation_id": "a" * 32, "owner_epoch": 0}
    assert call("offer", scope=scope) == {"state": "available", "offers": []}
    set_visibility(True)
    [offer] = call("offer", scope=scope)["offers"]
    assert _BODY not in json.dumps(offer)
    assert "references" not in json.dumps(offer)
    def observed():
        resource = owned_monitoring_resource("skill", target.id)
        return monitor.query_resources((resource,), execution_harness="workbench")[resource].snapshots

    try:
        revision = graph.tools.read_current_owned_head(target.id, ToolBindingKind.SKILL).revision
        yield offer, call, set_visibility, observed, monitor, revision
    finally:
        owner.close()
        interfaces.stop()
        stop_monitor(monitor)


def test_exact_skill_owner_declines_forged_pins_and_does_not_reenable_old_grants(materials):
    offer, call, visibility, _, _monitor, _revision = materials
    scope = {**_INTERACTIVE_SCOPE, "project_id": "b" * 32, "conversation_id": "a" * 32, "owner_epoch": 0}
    activation = {"scope": scope, "pin": offer["pin"], "revision": offer["revision"],
                  "child_execution_id": "interactive-" + "a" * 32}
    started = call("activate", **activation)
    assert started["material"].strip() == _BODY and 'monitoring_alerts' not in started
    for path in ("SKILL.md", "flow.json", "../private.txt"):
        assert call("read", **activation, path=path, start_line=1) == {"state": "unavailable"}
    page = call("read", **activation, path="references/rule.md", start_line=1)["resource"]
    assert page["text"] == "Use the known result 42.\n"
    assert call("read", **activation, path="assets/input.bin", start_line=1)["resource"]["status"] == "binary_metadata_only"
    assert call("check", scope=scope, pin={**offer["pin"], "content_pin": "0" * 64}) == {"state": "unavailable"}
    _monitor.observe_resource_terminal('skill-workbench:' + started['observation'], outcome='failed')
    resource = owned_monitoring_resource('skill', offer['pin']['package_id'])
    eventually(lambda: any(item.outcome == 'failed' for item in _monitor.query(resource).snapshots))
    assert 'execution_failed' in call('offer', scope=scope)['monitoring_alerts']
    visibility(False)
    assert call('offer', scope=scope) == {'state': 'available', 'offers': []}
    assert call("read", **activation, path="references/rule.md", start_line=1) == {"state": "unavailable"}
    visibility(True)
    assert call("activate", **activation) == {"state": "unavailable"}


def _observed_skill_failure(offer, monitor, installed_revision):
    resource = owned_monitoring_resource("skill", offer["pin"]["package_id"])
    identity = "confirmed-previous-skill-child"
    monitor.observe_resource_admission(resource=resource, version_sha256=offer["pin"]["content_pin"],
        invocation_id=identity, execution_harness="workbench", origin_harness="workbench",
        version_revision=installed_revision)
    monitor.observe_resource_terminal(identity, outcome="failed")
    eventually(lambda: any(item.invocation_id == identity and item.outcome == "failed"
                           for item in monitor.query(resource, execution_harness="workbench").snapshots))


def _enroll_child(fixture):
    settings = fixture.kernel.configuration.settings_store.load()
    reply = fixture.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
        "caller_idempotency_key": "enroll-skill-child", "expected_settings_revision": settings.revision,
        "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 2}})
    assert reply.error is None


@pytest.mark.parametrize("revoke", (False, True))
def test_installed_task_skill_uses_original_allocation_not_public_json(tmp_path, monkeypatch, materials, revoke):
    offer, call, visibility, observed, monitor, revision = materials
    _observed_skill_failure(offer, monitor, revision)
    pin = offer["pin"]
    private = {**declaration(), "sequence_skill": pin}
    registration = native_registration(private_tools=private)
    calls = []

    class NativePeer:
        def request(self, *, parent_request_id, operation, payload, timeout_seconds):
            wire = dict(payload)
            kind = wire.pop("kind")
            if kind == "release":
                return {"released": True, "loan_id": wire["loan_id"]}
            assert kind.startswith("sequence_skill_"), (kind, operation)
            assert wire["pin"] == pin
            wire.pop("loan_id")
            root = wire.pop("root")
            execution = wire.pop("execution_id")
            calls.append((kind, execution))
            assert (kind == "sequence_skill_check" or execution.startswith("child-"))
            assert (root["root_execution_id"] == execution) == (not execution.startswith("child-"))
            request_scope = {**_INTERACTIVE_SCOPE, "module_id": registration["module_id"],
                             "module_scope_ref": registration["scope_ref"]}
            if revoke and kind == "sequence_skill_read":
                visibility(False)
            return call(kind.removeprefix("sequence_skill_"), scope=request_scope, **wire)

    def provider(request):
        wire = json.loads(request.content)
        state = task_state(request)
        text = json.dumps(wire)
        if state["goal"] == _CHILD_GOAL:
            assert _BODY in text and "flow.json" not in text
            assert SKILL_READ_DESCRIPTOR_REF in {row["descriptor_ref"] for row in state["tools"]}
            if not state["history"]:
                assert "Use the known result 42." not in text
                return proposal_response({"kind": "progress", "proposal": {"summary": "Read one resource",
                    "tool_call": {"descriptor_ref": SKILL_READ_DESCRIPTOR_REF, "arguments": {"path": "references/rule.md"}}}})
            assert not revoke and "Use the known result 42." in text
            return proposal_response({"kind": "terminal", "proposal": {"disposition": "completed", "summary": "Child complete."}})
        assert _BODY not in text and SKILL_READ_DESCRIPTOR_REF not in {row["descriptor_ref"] for row in state["tools"]}
        if not state["history"]:
            assert pin["content_pin"] in text and "execution_failed" in text
            guidance = state["child_guidance"]
            assert SKILL_READ_CAPABILITY in guidance["capability_options"]
            return proposal_response({"kind": "progress", "proposal": {"summary": "Select the disclosed Skill",
                "child_allocations": [{"candidate_ref": "skill-child", "objective": _CHILD_GOAL,
                    "completion_contract": {"summary": "Finish", "criteria": ["Return the conclusion"]},
                    "proposed_model_option_ref": guidance["model_options"][0], "selection_reason": "Exact offered material",
                    "capability_subset": [SKILL_READ_CAPABILITY], "skill_ref": pin["content_pin"]}]}})
        return response("Parent complete.")

    with current_kernel_fixture(tmp_path / "workbench", monkeypatch, provider, sidecar_facade=True) as fixture:
        runtime = fixture.sidecar
        runtime._host_gateway = NativePeer()
        authority = runtime._module_origin_authority
        scope = submit_scope(register(authority, private_tools=private))
        caller = authority.grant(scope, feature_slice="llm.task.submit")
        prepared = prepare_module_private_tools(caller=caller, module_id=registration["module_id"],
            module_version=registration["module_version"], declaration_ref=registration["declaration_ref"], declaration=private)
        _enroll_child(fixture)
        task = {**payload("sequence-skill"), "task_port_ref": caller.allowed_task_port_refs[0]}
        loan = {"schema_version": "1.0", "loan_id": "loan-skill", "declaration_sha256": prepared.declaration_sha256,
                "packages": [row.model_dump(mode="json") for row in prepared.packages]}
        forged = _call(runtime, "module.llm_workbench.task.submit",
                       {"caller_scope": scope, "task": {**task, "sequence_skill": pin}, "tool_loan": loan})
        assert forged.failure is not None
        result = _call(runtime, "module.llm_workbench.task.submit", {"caller_scope": scope, "task": task, "tool_loan": loan})
        assert result.failure is None, result.failure
        assert result.completed["admitted"]
        root = next(item for item in fixture.kernel.coordinator.sessions() if item.spec.parent_execution_id is None)
        assert root.done.wait(15)
        root.future.result(timeout=5)
        assert root.terminal_disposition.value == "completed", root.summary
        [child] = root.children.values()
        assert child.terminal_disposition.value == ("failed" if revoke else "completed"), child.summary
        assert child.parent_attempt is not None and child.spec.parent_execution_id == root.execution_id
        assert [kind for kind, _ in calls].count("sequence_skill_activate") == 1
        assert [kind for kind, _ in calls].count("sequence_skill_read") == 1
        outcome = "failed" if revoke else "succeeded"
        eventually(lambda: any(item.outcome == outcome and item.invocation_id.startswith('skill-workbench:')
                               for item in observed()))
        [snapshot] = [item for item in observed() if item.invocation_id.startswith('skill-workbench:')]
        assert snapshot.attribution == "composite" and snapshot.request_coverage == "partial"
        requests = snapshot.attempts[0].requests
        assert len(requests) == (1 if revoke else 2)
        assert all(item.actual_input_tokens == 100 and item.actual_output_tokens == 30 for item in requests)


@pytest.mark.parametrize("mode", ("selected", "selected_with_task_draft", "off", "revoked", "cancelled", "duplicate"))
def test_beichen_task_port_uses_only_live_original_skill_offers(tmp_path, monkeypatch, materials, graph, mode):
    with_task_draft = mode == "selected_with_task_draft"
    if with_task_draft:
        mode = "selected"
    offer, call, visibility, observed, _monitor, _revision = materials
    first_pin = offer["pin"]
    selected_pin = first_pin
    body, evidence = _BODY, "Use the known result 42."
    if mode == "selected":
        body, evidence = "Selected second Skill body.", "Selected resource proof 73."
        second = "zz-fixture-demo"
        files = {path.replace("foreign-demo", second): data.replace(b"foreign-demo", second.encode())
                 for path, data in _skill_files(body=body).items()}
        files[second + "/references/rule.md"] = (evidence + "\n").encode()
        candidate = _import(graph, files)
        registered = graph.call("beichen_tools_register_package", {"candidate_id": candidate["candidate_id"]}).output
        assert registered["catalog_loaded"]
        access = SequenceResourcesAccess(graph.state, graph.tools, graph.protocols, graph.registry)
        target = CallerAccessTarget(kind="skill", id=candidate["package_id"])
        access.set_flags(operation_id=uuid4().hex, actor_id="owner", caller="native_admin", target=target,
            flags={"beichen": False, "workbench": True}, expected_revision=access.inspect(target).revision,
            authorize=lambda *_: True)
        scope = {**_INTERACTIVE_SCOPE, "project_id": "b" * 32, "conversation_id": "a" * 32, "owner_epoch": 0}
        selected_pin = next(row["pin"] for row in call("offer", scope=scope)["offers"]
                            if row["pin"]["package_id"] == target.id)
    if mode == "off":
        visibility(False)

    call_id = "call_" + uuid4().hex
    native_scope = {**_INTERACTIVE_SCOPE, "call_id": call_id}
    caller_scope = {"person_id": native_scope["owner_person_id"], "workspace_id": native_scope["workspace_id"],
                    "instance_id": "beichen-primary"}
    task = {**payload("beichen-submit-" + call_id), "task_port_ref": BEICHEN_SKILL_TASK_PORT_REF,
            "external_task_ref": "beichen-task:" + call_id}
    prepared = {"caller_scope": caller_scope, "task": task, "sequence_skill_scope": native_scope}
    offered, entered, release = Event(), Event(), Event()
    boundary, child_requests = [], []
    released_loans = []
    assert_no_skill = mode in {"off", "duplicate"}
    if mode == "cancelled":
        original_activate = SkillChildMaterial.activate

        def paused_activate(selection):
            entered.set()
            assert release.wait(8)
            return original_activate(selection)

        monkeypatch.setattr(SkillChildMaterial, "activate", paused_activate)

    def provider(request):
        text = json.dumps(json.loads(request.content))
        state = task_state(request)
        if state["goal"] == _CHILD_GOAL:
            child_requests.append(text)
            assert body in text and (mode != "selected" or _BODY not in text)
            assert SKILL_READ_DESCRIPTOR_REF in {row["descriptor_ref"] for row in state["tools"]}
            if not state["history"]:
                assert evidence not in text
                return proposal_response({"kind": "progress", "proposal": {"summary": "Read the selected resource",
                    "tool_call": {"descriptor_ref": SKILL_READ_DESCRIPTOR_REF, "arguments": {"path": "references/rule.md"}}}})
            assert mode == "selected" and evidence in text
            return proposal_response({"kind": "terminal", "proposal": {"disposition": "completed", "summary": "Child done."}})
        assert body not in text and evidence not in text
        assert SKILL_READ_DESCRIPTOR_REF not in {row["descriptor_ref"] for row in state["tools"]}
        if not state["history"]:
            assert (selected_pin["content_pin"] in text) is not assert_no_skill
            if mode == "selected":
                assert first_pin["content_pin"] in text
            if mode == "duplicate":
                offered.set()
                assert release.wait(8)
            guidance = state["child_guidance"]
            return proposal_response({"kind": "progress", "proposal": {"summary": "Select a Skill",
                "child_allocations": [{"candidate_ref": "skill-child", "objective": _CHILD_GOAL,
                    "completion_contract": {"summary": "Finish", "criteria": ["Return the conclusion"]},
                    "proposed_model_option_ref": guidance["model_options"][0], "selection_reason": "Exact selection",
                    "capability_subset": [SKILL_READ_CAPABILITY], "skill_ref": selected_pin["content_pin"]}]}})
        if assert_no_skill:
            assert "child allocation exceeds disclosed scope" in text
        return response("Original Beichen Task completed.")

    with current_kernel_fixture(tmp_path / "beichen-task", monkeypatch, provider, sidecar_facade=True) as fixture:
        runtime = fixture.sidecar
        gateway = runtime._host_gateway

        class NativePeer:
            def write(self, frame):
                from core.yichen_llm_workbench.v2.browser_service_transport import (
                    BROWSER_SERVICE_HOST_OPERATION, BROWSER_SERVICE_HOST_ROUTE,
                )

                if frame["parent_request_id"] == BROWSER_SERVICE_HOST_ROUTE:
                    assert frame["operation"] == BROWSER_SERVICE_HOST_OPERATION
                    assert frame["payload"] == {"kind": "sequence_visibility"}
                    gateway.resolve({"type": "host_result", "protocol_version": SIDECAR_PROTOCOL_VERSION,
                        "gateway_request_id": frame["gateway_request_id"], "payload": {"state": "unavailable"}})
                    return
                if frame["operation"] == "llm.workbench.private_tools.call":
                    wire = frame["payload"]
                    assert with_task_draft and frame["parent_request_id"] == "llm-workbench-private-tools:beichen-with-skill-draft"
                    assert wire["kind"] == "release" and wire["reason"] == "retired"
                    assert wire["root"]["external_task_ref"] == task["external_task_ref"]
                    released_loans.append(wire["loan_id"])
                    gateway.resolve({"type": "host_result", "protocol_version": SIDECAR_PROTOCOL_VERSION,
                        "gateway_request_id": frame["gateway_request_id"],
                        "payload": {"released": True, "loan_id": wire["loan_id"]}})
                    return
                assert frame["parent_request_id"] == SKILL_ROUTE and frame["operation"] == SKILL_OPERATION
                wire = dict(frame["payload"])
                kind = wire.pop("kind")
                assert wire["scope"] == native_scope
                if kind != "offer":
                    assert wire["pin"] == selected_pin
                if mode == "revoked" and kind == "read":
                    visibility(False)
                result = call(kind, **wire)
                boundary.append((kind, result["state"]))
                gateway.resolve({"type": "host_result", "protocol_version": SIDECAR_PROTOCOL_VERSION,
                    "gateway_request_id": frame["gateway_request_id"], "payload": result})

        gateway.bind(NativePeer())
        _enroll_child(fixture)
        operation = "beichen.llm_workbench.task.submit"
        if with_task_draft:
            native_draft = _call(runtime, "beichen.llm_workbench.private_tools.prepare",
                {"caller_scope": caller_scope, "declaration": native_draft_declaration()})
            assert native_draft.failure is None, native_draft.failure
            prepared["tool_loan"] = {"loan_id": "beichen-with-skill-draft", **{
                key: native_draft.completed[key] for key in ("declaration_sha256", "packages")}}
        for bad in (
            {**prepared, "task": {**task, "external_task_ref": "beichen-task:foreign"}},
            {**prepared, "task": {**task, "sequence_skill_scope": native_scope}},
            {**prepared, "caller_scope": {**caller_scope, "instance_id": "unregistered"}},
            {**prepared, "sequence_skill_scope": {**native_scope, "owner_person_id": "foreign"}},
        ):
            failed = _call(runtime, operation, bad)
            assert failed.failure is not None or failed.completed.get("admitted") is not True
        try:
            original = _call(runtime, operation, prepared if mode != "duplicate" else {
                "caller_scope": caller_scope, "task": task,
            })
            assert original.failure is None, original.failure
            assert original.completed["admitted"]
            root = next(item for item in fixture.kernel.coordinator.sessions() if item.spec.parent_execution_id is None)
            if mode == "duplicate":
                assert offered.wait(5)
                duplicate = _call(runtime, operation, prepared)
                assert duplicate.completed["execution_ref"] == original.completed["execution_ref"]
                assert root.spec.installed_sequence_skill is None
                release.set()
            if mode == "cancelled":
                assert entered.wait(5)
                cancel = _call(runtime, "beichen.llm_workbench.task.cancel", {"caller_scope": caller_scope, "task": {
                    "schema_version": "2.0", "operation": "llm.task.cancel", "caller_idempotency_key": "cancel-original",
                    "execution_ref": original.completed["execution_ref"], "reason": "Cancel before material admission",
                }})
                assert cancel.failure is None, cancel.failure
                release.set()
            assert root.done.wait(12)
            root.future.result(timeout=5)
            if with_task_draft:
                assert released_loans == ["beichen-with-skill-draft"]
            assert root.terminal_disposition.value == ("cancelled" if mode == "cancelled" else "completed"), root.summary
            if assert_no_skill:
                assert not root.children
            else:
                [child] = root.children.values()
                assert child.parent_attempt is not None and child.spec.parent_execution_id == root.execution_id
                expected_child = {"selected": "completed", "revoked": "failed", "cancelled": "cancelled"}
                assert child.terminal_disposition.value == expected_child[mode], child.summary
            if mode == "selected":
                assert ("activate", "available") in boundary and ("read", "available") in boundary
                assert len(child_requests) == 2
            elif mode == "revoked":
                assert ("activate", "available") in boundary and ("read", "unavailable") in boundary
                assert len(child_requests) == 1
                eventually(lambda: any(item.origin_harness == "beichen" and item.outcome == "failed" for item in observed()))
            else:
                assert not child_requests and all(kind == "offer" for kind, _ in boundary)
        finally:
            release.set()


def test_interactive_skill_uses_real_spawn_and_parent_budget(tmp_path, monkeypatch, materials):
    import hashlib

    offer, call, _visibility, observed, monitor, revision = materials
    _observed_skill_failure(offer, monitor, revision)
    seen = []
    native = []
    visit = {"main": 0, "child": 0}
    name_for = lambda ref: "wb_" + hashlib.sha256(ref.encode()).hexdigest()[:32]

    class Peer:
        def request(self, *, parent_request_id, operation, payload, timeout_seconds):
            assert operation == SKILL_OPERATION, operation
            scope = {**payload["scope"], "workbench_worker": _INTERACTIVE_SCOPE["workbench_worker"]}
            kind = payload["kind"]
            seen.append(kind)
            return call(kind, scope=scope, **{key: value for key, value in payload.items() if key not in {"scope", "kind"}})

    def provider(request):
        wire = json.loads(request.content)
        text = json.dumps(wire)
        child = _BODY in text
        role = "child" if child else "main"
        visit[role] += 1
        names = {item["function"]["name"] for item in wire.get("tools", [])}
        call_name = args = None
        if not child and visit["main"] == 1:
            assert offer["pin"]["content_pin"] in text and name_for(SKILL_READ_DESCRIPTOR_REF) not in names
            assert "execution_failed" in text
            call_name, args = name_for(AGENT_DESCRIPTOR_REF), {"action": "spawn", "text": _CHILD_GOAL,
                "skill_ref": offer["pin"]["content_pin"], "tool_refs": [SKILL_READ_DESCRIPTOR_REF]}
        if child and visit["child"] == 1:
            assert "Use the known result 42." not in text and "execution_failed" in text
            call_name, args = name_for(SKILL_READ_DESCRIPTOR_REF), {"path": "references/rule.md"}
        if child and visit["child"] == 2:
            assert "Use the known result 42." in text
        if call_name is not None:
            assert call_name in names
            message, reason = {"content": "", "tool_calls": [{"id": uuid4().hex, "type": "function",
                "function": {"name": call_name, "arguments": json.dumps(args)}}]}, "tool_calls"
        else:
            message, reason = {"content": "Child complete." if child else "Parent complete."}, "stop"
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": reason}],
                                         "usage": {"prompt_tokens": 100, "completion_tokens": 5, "total_tokens": 105}})

    gateway = Peer()
    bundle = _merge_managed_non_web_tool_bundles(skill_tool_bundle(checked_at_unix_ms=1),
        create_agent_tool_bundle(checked_at_unix_ms=1, execute_effect=lambda *a, **k: native[0].execute_agent_effect(*a, **k)))
    with current_kernel_fixture(tmp_path / "wb", monkeypatch, provider, managed_non_web_tools=bundle) as fixture:
        _enroll_child(fixture)
        model = fixture.kernel.configuration.settings_store.load().default_main_model_ref
        framework = NativeConversationHost(roots=SimpleNamespace(data_root=fixture.data_root, resource_root=fixture.resources),
            model_options=lambda: (model,), tool_options=lambda: (AGENT_DESCRIPTOR_REF, SKILL_READ_DESCRIPTOR_REF),
            gateway=gateway, enable_plugin_mcp=False)
        native.append(framework)
        fixture.host.install_interactive_authority(framework.validate_binding)
        def invoke(operation, **payload):
            invocation = {key: value for key, value in _INTERACTIVE_SCOPE.items() if key != "workbench_worker"}
            with framework.invocation({**invocation, "operation": operation, "payload": payload}):
                if operation == "llm.interactive.model_options":
                    return framework.issue_binding(**payload)
                if operation == "llm.interactive.events.read":
                    return framework.read_events(**payload)
                return framework.dispatch(operation, payload)
        try:
            row = invoke("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=None,
                         title="Skill test", permission_mode="full")["session"]
            ids = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
            binding = invoke("llm.interactive.model_options", **ids)
            start = StartTurnRequest.model_validate({**ids, "request_id": uuid4().hex, "text": "Use the available Skill"})
            fixture.host.dispatch_interactive(binding=binding, operation="llm.interactive.turn.start", request=start)
            turn = fixture.kernel._interactive_runtime._active(binding)
            assert turn is not None
            turn.future.result(timeout=15)
            assert turn.state == "completed"
            assert visit == {"main": 2, "child": 2}
            assert seen.count("activate") == seen.count("read") == 1
            eventually(lambda: any(item.outcome == 'succeeded' and item.invocation_id.startswith('skill-workbench:')
                                   for item in observed()))
            [snapshot] = [item for item in observed() if item.invocation_id.startswith('skill-workbench:')]
            assert snapshot.execution_harness == snapshot.origin_harness == "workbench"
            assert snapshot.attribution == "composite" and len(snapshot.attempts[0].requests) == 2
        finally:
            framework.close()
