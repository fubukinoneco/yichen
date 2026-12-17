import json
from pathlib import Path
from threading import Event
from uuid import uuid4

import pytest

from core.conversation_framework.native_host import NATIVE_CALLBACK, NATIVE_DIALOG_ROUTE, NATIVE_INVOKE, NATIVE_ROUTE, PLUGIN_BUILTIN_PREVIEW
from core.conversation_framework.wire import FRAMEWORK_OPERATIONS
from core.shared.official_cli_wire import OFFICIAL_CLI_PLUGIN_ID
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.plugins.manifest import MANIFEST_NAME

from .current_kernel_fixture import current_kernel_fixture
from .test_current_task_flow import proposal_response, response, task_state
from .test_task_prepared_docking import PreparedNativePeer, native_draft_declaration
from ..v2.test_plugin_extension_runtime import EXTENSION_ID, declaration, write_extension
from ..v2.test_sidecar_runtime import _call


def test_builtin_inspiration_uses_normal_install_and_exact_native_first_open_without_task(tmp_path, monkeypatch):
    repo = Path(__file__).resolve().parents[3]
    component = "yichen.inspiration_generator"
    surface = component + ".surface.main"
    manifest = (repo / "components/system" / component / "workbench-plugin" / MANIFEST_NAME).read_text(encoding="utf-8")
    component_version = json.loads((repo / "components/system" / component / "component.json").read_text(encoding="utf-8"))["component_version"]
    version, = json.loads(manifest)["compatible_host_versions"]
    identity = {"owner_person_id": "fixture-person", "subject_id": "fixture-principal",
                "workspace_id": "fixture-workspace", "identity_epoch": "fixture-epoch"}
    instance_id = "instance-" + "b" * 32
    calls = []

    def gateway(*, parent_request_id, operation, payload, timeout_seconds):
        assert (parent_request_id, operation) == (NATIVE_ROUTE, NATIVE_CALLBACK)
        action, data = payload["action"], payload["payload"]
        calls.append(action)
        if action == "plugin.builtin-inspiration":
            assert data == {}
            return {"manifest": manifest}
        if action == "plugin.component-catalog":
            return {"components": {component: {"version": component_version, "surfaces": [surface], "available": True, "generation": 1}}}
        if action == "plugin.component-open":
            if data["requested_instance"] is None:
                raise SidecarHostGatewayError("inspiration.instance_unavailable")
            assert data["requested_instance"] == instance_id
            return {"projection_id": "a" * 48}
        raise AssertionError(action)

    def no_provider(_):
        raise AssertionError("installing or opening the builtin page does not start a Task")

    with current_kernel_fixture(tmp_path, monkeypatch, no_provider, sidecar_facade=True) as fixture:
        runtime = fixture.sidecar
        monkeypatch.setattr(runtime._host_gateway, "request", gateway)

        def native(operation, payload):
            return _call(runtime, NATIVE_INVOKE, {**identity, "host_version": version, "operation": operation, "payload": payload})

        def plugin(suffix, **payload):
            return native("conversation.framework.plugin." + suffix, payload)

        assert PLUGIN_BUILTIN_PREVIEW not in FRAMEWORK_OPERATIONS
        assert _call(runtime, PLUGIN_BUILTIN_PREVIEW, {"request_id": uuid4().hex}).failure is not None
        assert native(PLUGIN_BUILTIN_PREVIEW, {"request_id": uuid4().hex, "path": "arbitrary"}).failure is not None
        assert not calls
        catalog_before = plugin("list").completed
        [default_plugin] = catalog_before["plugins"]
        assert default_plugin["plugin_id"] == OFFICIAL_CLI_PLUGIN_ID and default_plugin["enabled"]
        preview = native(PLUGIN_BUILTIN_PREVIEW, {"request_id": uuid4().hex}).completed
        assert preview["plugin"]["install_source"] == "built_in" and not preview["plugin"]["enabled"]
        assert plugin("list").completed == catalog_before, "preview cannot install"
        installed = plugin("import.commit", mutation_id=uuid4().hex, preview_id=preview["preview_id"],
                           expected_revision=preview["revision"]).completed
        assert installed["plugin"]["install_source"] == "built_in" and not installed["plugin"]["enabled"]
        owner = runtime._interactive_framework._plugins._catalog
        catalog_type, catalog_root = type(owner), owner.root
        stored = owner.state.entries[installed["plugin"]["plugin_id"]]
        page = dict(plugin_id=stored.plugin_id, expected_digest=stored.package_digest, page_id="inspiration")
        assert plugin("component.open", **page, component_instance_id=None).failure is not None
        activated = plugin("enable", plugin_id=stored.plugin_id, enabled=True, mutation_id=uuid4().hex,
                           expected_revision=installed["revision"]).completed["plugin"]
        assert activated["pages"][0]["component_id"] == component
        missing = plugin("component.open", **page, component_instance_id=None)
        assert missing.failure[0] == "conversation.framework.plugin_component_instance_unavailable"
        assert plugin("component.open", **page, component_instance_id=instance_id).completed == {"projection_id": "a" * 48}
        assert not fixture.kernel.coordinator.sessions()
    reloaded = catalog_type(catalog_root)
    try:
        current = reloaded.state.entries[stored.plugin_id]
        assert current.install_source == "built_in" and current.enabled and current.installation_id == stored.installation_id
    finally:
        reloaded.close()


@pytest.mark.parametrize("with_task_draft", (False, True))
def test_component_task_uses_only_native_selected_material_and_original_report(tmp_path, monkeypatch, with_task_draft):
    component = "yichen.inspiration_generator"
    surface = component + ".surface.main"
    mapping = None
    instance = "instance-" + "c" * 32
    projection = "a" * 48
    sources = tmp_path / "source"
    identity = {"owner_person_id": "fixture-person", "subject_id": "fixture-principal",
                "workspace_id": "fixture-workspace", "identity_epoch": "fixture-epoch"}
    seen = []
    observer_entered, release_observer = Event(), Event()
    delivered = []
    draft_loan = draft_peer = draft_descriptor = None
    draft_target = tmp_path / "inspiration-owner-draft.txt"

    def gateway(*, parent_request_id, operation, payload, timeout_seconds):
        nonlocal mapping
        if operation == "llm.workbench.private_tools.call":
            assert draft_peer is not None
            return draft_peer.request(parent_request_id=parent_request_id, operation=operation,
                payload=payload, timeout_seconds=timeout_seconds)
        action = payload["action"]
        if action == "plugin.select-directory":
            assert (parent_request_id, operation) == (NATIVE_DIALOG_ROUTE, NATIVE_CALLBACK)
            return {"path": str(sources)}
        assert (parent_request_id, operation) == (NATIVE_ROUTE, NATIVE_CALLBACK)
        if action == "plugin.component-catalog":
            return {"components": {component: {"version": "0.1.9", "surfaces": [surface], "available": True, "generation": 1}}}
        if action == "plugin.component-open":
            mapping = payload["payload"]
            return {"projection_id": projection}
        if action == "plugin.component-task-current":
            expected = {**identity, **mapping, "projection_id": projection, "instance_id": instance}
            expected.pop("requested_instance")
            return {"current": payload["payload"] == expected}
        if action == "plugin.component-observe":
            delivered.append(payload["payload"])
            observer_entered.set()
            assert release_observer.wait(5)
            raise OSError("observational route lost")
        raise AssertionError(action)

    def respond(request):
        state = task_state(request)
        seen.append(state)
        if draft_descriptor is not None and state["context"].get("yichen.plugin_material") and not state["history"]:
            assert draft_descriptor in {tool["descriptor_ref"] for tool in state["tools"]}
            return proposal_response({"kind": "progress", "proposal": {"summary": "Write the original Task draft",
                "tool_call": {"descriptor_ref": draft_descriptor, "arguments": {"value": "original inspiration draft"}}}})
        return response("One original component result.")

    write_extension(sources, materials=True, dependencies=({"dependency_id": "component", "kind": "component",
        "ref_id": component},), pages=(declaration("component", dependencies=("component",),
        presentation={"kind": "component", "component_id": component, "surface_id": surface}),))
    manifest = json.loads((sources / MANIFEST_NAME).read_text(encoding="utf-8"))
    manifest["prompt_contributions"][0]["mode"] = "task"
    manifest["lifecycle"] = [{"hook_id": "task_finished", "phase": "after_turn", "outcome": "completed",
                               "label": "Original task settled"}]
    (sources / MANIFEST_NAME).write_text(json.dumps(manifest), encoding="utf-8")

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        runtime = fixture.sidecar
        monkeypatch.setattr(runtime._host_gateway, "request", gateway)

        def call(op, payload):
            result = _call(runtime, op, payload)
            assert result.failure is None, result.failure
            return result.completed

        def native(op, payload):
            return call(NATIVE_INVOKE, {**identity, "operation": "conversation.framework." + op, "payload": payload})

        preview = native("plugin.import.preview", {"request_id": uuid4().hex})
        installed = native("plugin.import.commit", {"mutation_id": uuid4().hex, "preview_id": preview["preview_id"],
                                                     "expected_revision": preview["revision"]})
        enabled = native("plugin.enable", {"mutation_id": uuid4().hex, "expected_revision": installed["revision"],
                                          "plugin_id": EXTENSION_ID, "enabled": True})
        native("plugin.component.open", {"plugin_id": EXTENSION_ID, "expected_digest": enabled["plugin"]["package_digest"],
                                        "page_id": "component", "component_instance_id": instance})
        link = {**identity, **mapping, "projection_id": projection, "instance_id": instance}
        link.pop("requested_instance")
        caller = {"person_id": identity["owner_person_id"], "component_id": component, "instance_id": instance,
                  "native_principal_id": identity["subject_id"], "workspace_id": identity["workspace_id"],
                  "producer_binding": {"schema_version": 1, "provider_id": component, "component_id": component,
                     "component_version": "0.1.9", "instance_id": instance, "type_id": component + ".generate",
                     "type_version": 1, "owner_adapter": "workbench.component.v2", "principal_id": identity["subject_id"],
                     "workspace_id": identity["workspace_id"], "source_id": identity["workspace_id"],
                     "catalog": {"generation": 1, "catalog_hash": "b" * 64}}}
        task = {"schema_version": "2.0", "operation": "llm.task.submit", "caller_idempotency_key": "component-flight",
                "external_task_ref": "component-flight", "task_port_ref": "port:llm-workbench-component-v2",
                "goal": "Return the original result.", "acceptance_contract": {"summary": "One sentence", "criteria": ["A sentence"]}}
        operation = "component.llm_workbench.task.submit"
        forged = _call(runtime, operation, {"caller_scope": caller, "task": {**task, "component_plugin_link": link}})
        assert forged.failure is not None
        stolen = _call(runtime, operation, {"caller_scope": caller, "task": task,
                                          "component_plugin_link": {**link, "instance_id": "other"}})
        assert stolen.failure is not None
        assert not seen
        envelope = {"caller_scope": caller, "task": task, "component_plugin_link": link}
        if with_task_draft:
            from core.yichen_llm_workbench.v2.task_tool_transport import NativeTaskToolLoan, PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION
            from ..v2.test_task_tool_prepare import declaration as legacy_private_declaration

            def prepare_draft(declaration):
                prepared = call("component.llm_workbench.private_tools.prepare",
                    {"caller_scope": caller, "declaration": declaration})
                return NativeTaskToolLoan.model_validate_json(json.dumps({"loan_id": "inspiration-draft",
                    "declaration_sha256": prepared["declaration_sha256"], "packages": prepared["packages"]}))

            legacy = prepare_draft(legacy_private_declaration()).model_dump(mode="json")
            assert _call(runtime, operation, {**envelope, "tool_loan": legacy}).failure[0] == PRIVATE_TOOL_REJECTED_BEFORE_ADOPTION
            draft_loan = prepare_draft(native_draft_declaration())
            draft_descriptor = draft_loan.packages[0].profiles[0].descriptor_ref
            draft_peer = PreparedNativePeer(draft_loan, draft_target)
            envelope["tool_loan"] = draft_loan.model_dump(mode="json")
        submitted = call(operation, envelope)
        original = fixture.kernel.coordinator.sessions()[0]
        assert submitted["admitted"] and original.done.wait(20)
        assert original.terminal_disposition.value == "completed", original.summary
        assert observer_entered.wait(5)
        report = call("component.llm_workbench.task.terminal-report.pull", {"caller_scope": caller,
            "task": {"schema_version": "2.0", "operation": "llm.task.terminal-report.pull",
                     "execution_ref": submitted["execution_ref"], "limit": 1}})["reports"][0]
        assert report["result_summary"] == "One original component result."
        assert delivered[0]["notices"][0]["label"] == "Original task settled"
        assert not release_observer.is_set(), "report pull cannot depend on a blocked observer"
        release_observer.set()
        original.future.result(timeout=5)
        if draft_peer is not None:
            assert len(draft_peer.executions) == 1
            assert draft_target.read_text(encoding="utf-8") == "original inspiration draft"
            assert any(item["payload"]["kind"] == "release" for item in draft_peer.calls)
        assert EXTENSION_ID + "-material" in seen[0]["context"]["yichen.plugin_material"]
        assert "plugin_notices" not in fixture.kernel.journal.read(original.execution_id).events[-1].payload
        assert not any(EXTENSION_ID + "-material" in json.dumps(event.payload)
                       for event in fixture.kernel.journal.read(original.execution_id).events)

        task = {**task, "caller_idempotency_key": "plain", "external_task_ref": "plain"}
        assert call(operation, {"caller_scope": caller, "task": task})["admitted"]
        plain = next(item for item in fixture.kernel.coordinator.sessions() if item is not original)
        assert plain.done.wait(20)
        assert "yichen.plugin_material" not in seen[-1]["context"]
        assert draft_descriptor not in {tool["descriptor_ref"] for tool in seen[-1]["tools"]}
        assert len(delivered) == 1


def test_frozen_tool_veto_keeps_exact_descriptor_after_source_revocation(tmp_path, monkeypatch):
    from core.yichen_llm_workbench.v2.plugins.lifecycle import BeforeTool, PluginSourceSnapshot, PluginTurnSnapshot
    from core.yichen_llm_workbench.v2.plugins.task_lifecycle import TrustedTaskPluginPlan

    descriptor_ref = "tool:yichen.workbench.child"
    found = []
    current = [None]

    def respond(request):
        state = task_state(request)
        native = next(item["descriptor_ref"] for item in state["tools"] if "child" in item["descriptor_ref"])
        if not state["history"]:
            found.append(native)
            current[0] = None
            return proposal_response({"kind": "progress", "proposal": {"summary": "Attempt a restricted child query.",
                "tool_call": {"descriptor_ref": native, "arguments": {"action": "read", "assignment_id": "missing-child"}}}})
        assert "plugin_policy_denied" in json.dumps(state["history"][-1])
        return response()

    with current_kernel_fixture(tmp_path, monkeypatch, respond) as f:
        descriptor_ref = next(item.descriptor_ref for item in f.kernel.configuration.tool_registry.management_snapshot.descriptors
                              if "child" in item.descriptor_ref)
        source = PluginSourceSnapshot("fixture.restrict", "1", "a" * 64, "b" * 64,
            (BeforeTool(hook_id="child", phase="before_tool", descriptor_ref=descriptor_ref, action="deny"),))
        original = PluginTurnSnapshot(("owner", "instance"), "general", (source,), (), ())
        current[0] = original
        task = {"schema_version": "2.0", "operation": "llm.task.submit", "caller_idempotency_key": "freeze",
                "external_task_ref": "freeze", "task_port_ref": "port:current-kernel-fixture", "goal": "Return one sentence.",
                "acceptance_contract": {"summary": "One sentence", "criteria": ["A sentence"]}}
        plan = TrustedTaskPluginPlan(f.task_grant, "freeze", original, lambda: current[0])
        result = f.host.dispatch_trusted_host_task(caller=f.task_grant, payload=task, plugin_plan=plan)
        session = f.kernel.coordinator.sessions()[0]
        assert result.admitted and session.done.wait(20)
        assert session.terminal_disposition.value == "completed", session.summary
        assert found == [descriptor_ref]
        assert not any(event.location.kind == "tool_request" for event in f.kernel.journal.read(session.execution_id).events)
