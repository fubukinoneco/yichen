"""Actual public owned-material source paths, never paid-model or sealed evidence."""
from __future__ import annotations

import base64
import json
import sys
from pathlib import Path
from dataclasses import replace

import pytest

from core.beichen_hub import AgentConfig, AgentRunner, BeichenHubRuntime, HubRuntimeConfig, PromptManager
from core.beichen_hub.contracts import (
    AttachmentContentPart, AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType,
    AttachmentReference, HubRunStatus, ProtocolNodeType, ToolExecutionStatus,
)
from core.beichen_hub.sequence_protocol.managed_async_contract import async_input_schema, async_output_schema
from core.beichen_hub.sequence_protocol.managed_mcp_admission import MCP_CONFIG_PATH
from core.beichen_hub.sequence_protocol.managed_mcp_node import ManagedMcpNodePort
from core.beichen_hub.sequence_protocol.material_execution import (
    SequenceMaterialUseHandler, read_material, resolve_node_binding,
)
from core.beichen_hub.sequence_protocol.package import ProtocolPackageStore
from core.beichen_hub.sequence_protocol.package_archive import read_archive
from core.beichen_hub.sequence_protocol.package_portable import directory_files
from core.llm_core import ChatOutput, TextOutputItem

from .test_managed_mcp_runtime import INPUT_SCHEMA, OUTPUT_SCHEMA, SERVER_PATH, assert_closed, make_owner
from .test_managed_script_declared_tree import TREE, _definition, _texts
from .test_managed_script_runtime import VALUE_SCHEMA
from .test_sequence_owned_async import (
    INPUT, OUTPUT, _GraphGateway, _body, _calls, _node, _wait_graph_terminal, _graph_runtime, graph,  # noqa: F401
)
from .test_sequence_public_author_lifecycle import _install_script, _invoke


def _material_node(prepared, source, *, identifier="material"):
    node = _node(identifier, prepared["binding"]["kind"], prepared["binding"], source,
        binding_hash=prepared["material_ref"]["binding_hash"])
    node["metadata"]["material_execution_ref"] = prepared["material_ref"]
    return node


def _value_body(identifier, nodes):
    body = _body(identifier, nodes)
    body["metadata"]["input_schema"] = body["metadata"]["output_schema"] = VALUE_SCHEMA
    body["nodes"][-1]["metadata"]["argument_bindings"] = {
        "value": {"node_output": {"node_id": nodes[-1]["node_id"], "path": ["value"]}}}
    return body


@pytest.mark.parametrize("graph", [{"material_capture": True}], indirect=True)
def test_public_unpromoted_script_capture_full_binary_tree_shared_nested_history_and_inert_import(graph, tmp_path):
    _, process, _ = _install_script(graph, tmp_path / "worker")
    binary = b"\x00\xff\x80owned compiled sample\r\n"
    asset = AttachmentReference(media_type=AttachmentMediaType.FILE, filename="fixture.bin", locators=[
        AttachmentLocator(kind=AttachmentLocatorKind.BASE64, value=base64.b64encode(binary).decode("ascii"))])
    attached = graph.event.model_copy(update={"payload": graph.event.payload.model_copy(update={
        "content": [AttachmentContentPart(attachment=asset)]})})
    draft = graph.call("beichen_tools_create_package", {"definition": _definition(), "text_materials": _texts(TREE),
        "materials": [{"attachment_id": asset.attachment_id, "destination": "materials/assets/nested/fixture.bin", "format": "file"}]},
        graph.context(attached)).output
    prepared = graph.call("beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]}).output
    assert not process.commands and graph.tools.registered_candidate("user.tools.declared_tree") is None
    ref = prepared["material_ref"]
    assert graph.call("beichen_sequence_use_material", {"material_ref": ref, "arguments": {"value": 41}}).output == {"value": 42}
    assert process.execution_count() == 1
    for forged in ({**ref, "material_path": "materials/other.py"}, {**ref, "entrypoint": "run"}):
        failed = _invoke(graph, "beichen_sequence_use_material", {"material_ref": forged, "arguments": {"value": 1}})
        assert failed.status == ToolExecutionStatus.FAILED
    bad_input = _invoke(graph, "beichen_sequence_use_material", {"material_ref": ref, "arguments": {"value": "not integer"}})
    assert bad_input.status == ToolExecutionStatus.FAILED and process.execution_count() == 1
    body = _value_body("synthetic.captured_child", [_material_node(prepared, {"context_key": "value"})])
    created = graph.call("beichen_sequence_create_protocol", {"definition": body}).output
    assert created["carried_materials_complete"] and created["owned_material_mapping_count"] == 1
    assert process.execution_count() == 1
    graph.call("beichen_sequence_register_protocol", {"candidate_id": created["candidate_id"]})
    pin = graph.describe(body["protocol_id"], "ability_protocol")["definition"]["content_pin"]
    assert graph.call("beichen_sequence_run_protocol", {"protocol_id": body["protocol_id"], "input": {"value": 51}}).output["output"] == {"value": 52}
    parent = _value_body("synthetic.captured_parent", [
        _node("first", "protocol", {"kind": "protocol", **pin}, {"context_key": "value"}),
        _node("second", "protocol", {"kind": "protocol", **pin}, {"node_output": {"node_id": "first", "path": ["value"]}}),
        _material_node(prepared, {"node_output": {"node_id": "second", "path": ["value"]}}, identifier="third"),
    ])
    parent_created = graph.call("beichen_sequence_create_protocol", {"definition": parent}).output
    graph.call("beichen_sequence_register_protocol", {"candidate_id": parent_created["candidate_id"]})
    manifest = graph.author.store.inspect_portable_candidate(parent_created["candidate_id"])
    assert manifest.carried_materials_complete and manifest.manifest_version == 3
    assert len(manifest.nested_protocols) == 2 and len({item.definition_path for item in manifest.nested_protocols}) == 1
    assert len(manifest.owned_materials) == 2 and len({item.material_root for item in manifest.owned_materials}) == 1
    original_files = directory_files(graph.author.store.root / parent_created["candidate_id"])
    root = manifest.owned_materials[0].material_root
    assert original_files[f"{root}/materials/assets/nested/fixture.bin"] == binary
    pinned_tree = read_material(graph.tools, ref)[2]
    assert {name[len(root) + 1:]: data for name, data in original_files.items() if name.startswith(root + "/")} == pinned_tree
    graph.describe(parent["protocol_id"], "ability_protocol")
    actual = graph.call("beichen_sequence_run_protocol", {"protocol_id": parent["protocol_id"], "input": {"value": 10}})
    assert actual.output["output"] == {"value": 13} and graph.tools.registered_candidate("user.tools.declared_tree") is None
    changed = {**TREE, "materials/local/helpers.py": "def bump(value): return value + 100\n"}
    v2 = graph.call("beichen_tools_create_package", {"definition": _definition("2"), "text_materials": _texts(changed)}).output
    v2 = graph.call("beichen_tools_prepare_package", {"candidate_id": v2["candidate_id"]}).output
    graph.call("beichen_tools_register_package", {"candidate_id": v2["candidate_id"]})
    ordinary_pin = graph.describe("user.tools.declared_tree")["content_pin"]
    mature_body = _value_body("synthetic.captured_mature_tool", [
        _node("mature", "tool", {"kind": "tool", **ordinary_pin}, {"context_key": "value"})])
    mature = graph.call("beichen_sequence_create_protocol", {"definition": mature_body}).output
    mature_manifest = graph.author.store.inspect_portable_candidate(mature["candidate_id"])
    assert len(mature_manifest.owned_materials) == 1
    assert mature_manifest.owned_materials[0].candidate_id == v2["candidate_id"]
    assert mature_manifest.owned_materials[0].accepted_tool_definition_hash == ordinary_pin["definition_hash"]
    before_export = process.execution_count()
    exported = graph.call("beichen_sequence_export_package", {"kind": "protocol", "id": parent["protocol_id"], "version": "1"})
    attachment = exported.response_attachments[0]
    archive = Path(attachment.locators[0].value).read_bytes()
    assert read_archive(archive) == original_files
    destination = ProtocolPackageStore(tmp_path / "passive-import")
    imported, path = destination.import_portable_zip(archive)
    assert imported.manifest_hash == manifest.manifest_hash and directory_files(path) == original_files
    from core.beichen_hub.capabilities.tool_package_storage import load_tool_candidate
    assert load_tool_candidate(destination, ref["candidate_id"])[2] == pinned_tree
    imported_event = graph.event.model_copy(update={"payload": graph.event.payload.model_copy(update={
        "content": [AttachmentContentPart(attachment=attachment)]})})
    receipt = graph.call("beichen_sequence_import_package", {"attachment_id": attachment.attachment_id}, graph.context(imported_event)).output
    assert receipt["candidate_id"] == parent_created["candidate_id"] and not receipt["execution_allowed"]
    assert process.execution_count() == before_export
    target_runtime = _graph_runtime(tmp_path / "fresh-public-workspace", {"material_capture": True})
    target = next(target_runtime)
    try:
        _, target_process, _ = _install_script(target, tmp_path / "fresh-public-workspace/worker")
        assert not target.protocols.list_protocols() and target.tools.registered_candidate("user.tools.declared_tree") is None
        assert not (target.author.store.root / ref["candidate_id"]).exists()
        fresh_attachment = AttachmentReference(media_type=AttachmentMediaType.FILE, filename="owned-ability.zip", locators=[
            AttachmentLocator(kind=AttachmentLocatorKind.BASE64, value=base64.b64encode(archive).decode("ascii"))])
        fresh_event = target.event.model_copy(update={"payload": target.event.payload.model_copy(update={
            "content": [AttachmentContentPart(attachment=fresh_attachment)]})})
        target_import = target.call("beichen_sequence_import_package", {"attachment_id": fresh_attachment.attachment_id},
                                   target.context(fresh_event)).output
        assert not target_process.commands and not target_import["execution_allowed"]
        assert read_material(target.tools, ref)[2] == pinned_tree
        imported_files = directory_files(target.author.store.root / target_import["candidate_id"])
        child_body = json.loads(imported_files[manifest.nested_protocols[0].definition_path])
        child_candidate = target.call("beichen_sequence_create_protocol", {"definition": child_body}).output
        target.call("beichen_sequence_register_protocol", {"candidate_id": child_candidate["candidate_id"]})
        target.describe(child_body["protocol_id"], "ability_protocol")
        target.call("beichen_sequence_register_protocol", {"candidate_id": target_import["candidate_id"]})
        target.describe(parent["protocol_id"], "ability_protocol")
        imported_result = target.call("beichen_sequence_run_protocol", {"protocol_id": parent["protocol_id"], "input": {"value": 71}})
        assert imported_result.output["output"] == {"value": 74} and target_process.execution_count() == 3
        assert target.tools.registered_candidate("user.tools.declared_tree") is None
        assert process.execution_count() == before_export
    finally:
        with pytest.raises(StopIteration):
            next(target_runtime)


@pytest.mark.parametrize("graph", [{"material_capture": True}], indirect=True)
def test_public_unpromoted_mcp_discovery_call_current_authority_and_captured_node(graph, tmp_path):
    authorizations = []
    def authorize(context, action):
        authorizations.append((context.current_execution_id, action))
        return None
    owner, client = make_owner(tmp_path / "mcp", authorizer=authorize)
    graph.tools.binding_resolver.mcp_owner = owner
    graph.sequence.stop()
    graph.sequence.install_node_owner_port(ProtocolNodeType.MCP, ManagedMcpNodePort(owner,
        binding_resolver=lambda request: resolve_node_binding(graph.tools, request.node, request.owner_context),
        authorizer=authorize, invocation_journal=graph.sequence.invocation_journal, argument_resolver=graph.arguments))
    graph.sequence.start()
    config = {"configuration_version": 1, "transport": "stdio", "connection_id": "source_material_mcp",
        "connection_version": "1", "server_name": "Beichen synthetic MCP", "server_version": "1",
        "tool_name": "bounded_tool", "program": {"path": str(Path(sys.executable).resolve())},
        "arguments": ["-I", {"material_path": "materials/server.py"}], "server_output_schema": OUTPUT_SCHEMA,
        "timeout_seconds": 15}
    envelope = {"type": "object", "properties": {"content": {"type": "array", "maxItems": 256, "items": {"type": "object"}},
        "structuredContent": OUTPUT_SCHEMA, "isError": {"type": "boolean"}, "_meta": {"type": "object"}},
        "required": ["content", "isError", "structuredContent"], "additionalProperties": False}
    definition = {"package_id": "user.tools.material_mcp", "version": "1", "llm_name": "user_tool_material_mcp",
        "display_name": "Source material MCP", "description": "Real local SDK server, no remote network.",
        "input_schema": INPUT_SCHEMA, "output_schema": envelope,
        "binding": {"kind": "mcp", "ref_id": "source_material_mcp", "version": "1"}}
    texts = {MCP_CONFIG_PATH: json.dumps(config), "materials/server.py": SERVER_PATH.read_text(encoding="utf-8")}
    draft = graph.call("beichen_tools_create_package", {"definition": definition, "text_materials": _texts(texts),
        "required_paths": sorted(texts)}).output
    prepared = graph.call("beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]}).output
    ref = prepared["material_ref"]
    body = _body("synthetic.material_mcp_ability", [_material_node(prepared, {"context_key": "value"})])
    body["metadata"]["input_schema"], body["metadata"]["output_schema"] = VALUE_SCHEMA, envelope
    body["nodes"][-1]["metadata"]["argument_bindings"] = {
        key: {"node_output": {"node_id": "material", "path": [key]}} for key in envelope["required"]}
    created = graph.call("beichen_sequence_create_protocol", {"definition": body}).output
    graph.call("beichen_sequence_register_protocol", {"candidate_id": created["candidate_id"]})
    graph.describe(body["protocol_id"], "ability_protocol")
    assert not client.outcomes and not owner.workspace_root.exists()
    denied = SequenceMaterialUseHandler(graph.tools, lambda context, action: "synthetic_social_policy_denied")
    with pytest.raises(Exception, match="authority denied"):
        denied.execute({"material_ref": ref, "arguments": {"value": 1}},
            replace(graph.context(), current_execution_id="exec_synthetic_denied"))
    assert not client.outcomes and not owner.workspace_root.exists()
    first_node = graph.call("beichen_sequence_run_protocol", {"protocol_id": body["protocol_id"], "input": {"value": 51}})
    assert first_node.output["output"]["structuredContent"]["value"] == 52
    assert len(client.outcomes) == 2 and client.outcomes[0].receipt["call_count"] == 0
    assert client.outcomes[1].receipt["call_count"] == 1
    assert all(assert_closed(item.receipt) is None for item in client.outcomes)
    assert graph.tools.registered_candidate(definition["package_id"]) is None
    result = graph.call("beichen_sequence_use_material", {"material_ref": ref, "arguments": {"value": 41}})
    assert result.output["structuredContent"]["value"] == 42
    assert len(client.outcomes) == 3 and authorizations and all(action == "process.control" for _, action in authorizations)
    manifest = graph.author.store.inspect_portable_candidate(created["candidate_id"])
    assert manifest.carried_materials_complete and len(manifest.owned_materials) == 1


class _MaterialGateway(_GraphGateway):
    def __init__(self, graph, ref, ability_id):
        super().__init__(graph)
        self.ref, self.ability_id = ref, ability_id

    def invoke(self, request, *, run_id, invocation_id, cancellation_check):
        parent = self.parent_run_id is None or run_id == self.parent_run_id
        if not parent:
            return super().invoke(request, run_id=run_id, invocation_id=invocation_id, cancellation_check=cancellation_check)
        self.parent_run_id = self.parent_run_id or run_id
        # Reuse the deterministic first-party event factory; only its parent
        # command selection differs from the registered-tool regression.
        self.counts[run_id] += 1
        index = self.counts[run_id]
        if index == 1:
            output = _calls(("beichen_describe_capability", {"name": "beichen.sequence.use_material"}))
        elif index == 2:
            output = _calls(("beichen_sequence_use_material", {"material_ref": self.ref, "arguments": {"input": {"value": 1}}}))
        elif index == 3:
            last = next(item for item in reversed(self.graph.recorder.results) if item.run_id == run_id and item.capability_id == "beichen.sequence.use_material")
            assert last.protocol_continuation is not None and last.output["status"] == "awaiting_child"
            output = _calls(("beichen_sequence_use_material", {"material_ref": self.ref,
                "arguments": {"resume_invocation_id": last.output["protocol_invocation_id"]}}))
        elif index == 4:
            last = next(item for item in reversed(self.graph.recorder.results) if item.run_id == run_id and item.capability_id == "beichen.sequence.use_material")
            assert last.output["output"] == {"sum": 8} and last.protocol_continuation is None
            output = _calls(("beichen_describe_capability", {"name": self.ability_id, "target_kind": "ability_protocol"}))
        elif index == 5:
            output = _calls(("beichen_sequence_run_protocol", {"protocol_id": self.ability_id, "input": {"value": 1}}))
        elif index == 6:
            last = next(item for item in reversed(self.graph.recorder.results) if item.run_id == run_id and item.capability_id == "beichen.sequence.run_protocol")
            assert last.protocol_continuation is not None
            output = _calls(("beichen_sequence_run_protocol", {"protocol_id": self.ability_id,
                "resume_invocation_id": last.output["protocol_invocation_id"]}))
        else:
            output = ChatOutput(items=[TextOutputItem(text="done")])
        from core.beichen_hub.contracts import LLMInvocationOutcome, LLMInvocationResult, utc_now
        from core.llm_core import EventType, LLMEvent, Operation, TimingInfo, UsageInfo
        now = utc_now()
        event = LLMEvent(event_type=EventType.TASK_COMPLETED, task_id=f"synthetic:{run_id}:{index}", request_id=request.request_id,
            trace_id=run_id, route=request.route, operation=Operation.CHAT, sequence=1, attempt=1, data=output.to_event_data(),
            usage=UsageInfo(input_tokens=40, output_tokens=10, total_tokens=50),
            timing=TimingInfo(submitted_at=now, started_at=now, completed_at=now))
        return LLMInvocationResult(run_id=run_id, invocation_id=invocation_id, llm_task_id=event.task_id,
            request_id=event.request_id, outcome=LLMInvocationOutcome.COMPLETED, terminal_event=event, events=[event])


@pytest.mark.parametrize("graph", [{"material_capture": True}], indirect=True)
def test_public_unpromoted_skill_real_children_direct_use_node_and_owned_resume(graph, tmp_path):
    definition = {"package_id": "user.tools.material_skill", "version": "1", "llm_name": "user_tool_material_skill",
        "display_name": "Owned on-demand Skill", "description": "Real deterministic AgentRunner children, no mature promotion.",
        "input_schema": async_input_schema(INPUT), "output_schema": async_output_schema(OUTPUT),
        "binding": {"kind": "skill", "ref_id": "material_skill", "version": "1", "material_path": "materials/skill/SKILL.md"}}
    tree = {"materials/skill/SKILL.md": "Read fixture.left and fixture.right with ordinary D2/D3 and return actual sum as JSON.",
        "materials/skill/references/nested/value.txt": "Fixture values are 3 and 5.",
        "materials/skill/scripts/helper.py": "def helper(): return 8\n"}
    draft = graph.call("beichen_tools_create_package", {"definition": definition, "text_materials": _texts(tree), "required_paths": sorted(tree)}).output
    prepared = graph.call("beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]}).output
    body = _body("synthetic.unpromoted_skill", [_material_node(prepared, {"context_key": "value"})])
    created = graph.call("beichen_sequence_create_protocol", {"definition": body}).output
    graph.call("beichen_sequence_register_protocol", {"candidate_id": created["candidate_id"]})
    gateway = _MaterialGateway(graph, prepared["material_ref"], body["protocol_id"])
    runner = AgentRunner(prompt_manager=PromptManager(persona_store=graph.persona, tool_navigation_provider=graph.registry,
        sequence_protocol_provider=graph.protocols, disclosure_repository=graph.state.capability_disclosures),
        gateway=gateway, capability_executor=graph.executor, recorder=graph.recorder,
        session_repository=graph.state.agent_sessions, budget_controller=graph.budget,
        config=AgentConfig(max_model_invocations=25, max_active_seconds=30), model_invocation_timeout_seconds=2,
        default_tool_timeout_seconds=5, allow_legacy_unprojected_input=True, allow_legacy_event_model_route=True)
    runtime = BeichenHubRuntime(processor=runner, repository=graph.state.run_repository,
        config=HubRuntimeConfig(worker_threads=1, coordinator_interval_seconds=0.005), recorder=graph.recorder,
        logical_work_threads=graph.state.logical_work_threads,
        terminal_run_observer=graph.state.logical_work_threads.settle_managed_child_run_if_terminal)
    graph.box["runtime"] = runtime
    runtime.start()
    submitted = runtime.submit_event(graph.event)
    assert _wait_graph_terminal(graph.state, submitted.run_id) == HubRunStatus.COMPLETED, graph.recorder.errors
    assert len(graph.state.run_repository.get(submitted.run_id).managed_child_run_ids) == 2
    assert graph.left.values == [3, 3] and graph.right.values == [5, 5]
    assert graph.tools.registered_candidate(definition["package_id"]) is None
    results = [item for item in graph.recorder.results if item.run_id == submitted.run_id
        and item.capability_id in {"beichen.sequence.use_material", "beichen.sequence.run_protocol"}]
    assert len(results) == 4 and all(item.status == ToolExecutionStatus.SUCCEEDED for item in results)
    assert [item.output["status"] for item in results] == ["awaiting_child", "completed", "awaiting_child", "completed"]
    assert results[-1].output["output"] == {"sum": 8}
    assert all(context.budget_owner_run_id == submitted.run_id for context in (*graph.left.contexts, *graph.right.contexts))
