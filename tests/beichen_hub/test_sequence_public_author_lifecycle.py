"""Public author contracts; source-test workers are not installed-release evidence."""
from __future__ import annotations

import base64
import json
import sqlite3
from dataclasses import replace

import pytest

from core.beichen_hub import ToolCallItem
from core.beichen_hub.authz import BeichenAuthorizationCapabilityPolicy
from core.beichen_hub.capabilities.execution_evidence import ToolEvidenceTier
from core.beichen_hub.capabilities.provider import GovernanceCallerBinding
from core.beichen_hub.capabilities.tool_package_contracts import ToolBinding
from core.beichen_hub.contracts import (
    AttachmentContentPart, AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType,
    AttachmentReference, CapabilityProtocolInvocationProjection, ProtocolNodeType,
    ProtocolRuntimeStatus, ProtocolRuntimeStepOutcome, ToolExecutionStatus, canonical_json_hash, new_execution_id, new_invocation_id,
)
from core.beichen_hub.errors import HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID, HUB_SEQUENCE_PROTOCOL_UNKNOWN, HubRuntimeError
from core.beichen_hub.information_control import (
    BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION, HostCurrentEffectAuthorizer,
)
from core.beichen_hub.sequence_protocol.management import ProtocolCompositionAuthor
from core.beichen_hub.sequence_protocol.managed_async_contract import async_input_schema, async_output_schema
from core.beichen_hub.sequence_protocol.managed_mcp_admission import MCP_CONFIG_PATH, McpCandidateConfig
from core.beichen_hub.sequence_protocol.managed_mcp_material import prepare_configuration
from core.beichen_hub.sequence_protocol.managed_mcp_owner import MCP_BLOCKED, ManagedMcpOwner
from core.beichen_hub.sequence_protocol.managed_script_owner import ManagedScriptNodePort
from core.beichen_hub.sequence_protocol.owner_authorization import CurrentNodeActionAuthorizer
from core.beichen_hub.sequence_protocol.package_portable import directory_files
from core.beichen_hub.sequence_protocol.protocol_pin import ProtocolVersionPin
from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry

from .test_managed_script_runtime import SOURCE, VALUE_SCHEMA, make_owner
from .test_sequence_owned_async import INPUT, OUTPUT, _HoldLeaf, _body, _node, graph  # noqa: F401


def _invoke(graph, name, arguments, context=None):
    if context is None:
        context = graph.context()
        target = next(item for item in context.catalog_snapshot.capabilities if item.llm_name == name)
        if target.capability_id not in context.catalog_snapshot.provider_capability_ids:
            graph.describe(target.capability_id)
            context = graph.context()
    if name == "beichen_sequence_run_protocol":
        grant = context.invocation_grants[name]
        assert isinstance(grant.invocation_projection, CapabilityProtocolInvocationProjection)
        assert arguments["protocol_id"] in {item.protocol_id for item in grant.invocation_projection.protocol_targets}
    return graph.executor.execute_ordered([ToolCallItem(tool_name=name, arguments=arguments,
        provider_call_id=f"synthetic-public:{new_invocation_id()}")],
        catalog=context.catalog_snapshot, context=context).results[0]


def _install_script(graph, root, *, authorizer=None):
    from core.beichen_hub.sequence_protocol.material_execution import resolve_node_binding
    owner, process = make_owner(root)
    graph.tools.binding_resolver.script_owner = owner
    authorizations = []
    port = ManagedScriptNodePort(owner=owner,
        binding_resolver=lambda request: resolve_node_binding(graph.tools, request.node, request.owner_context),
        authorizer=authorizer or (lambda context, action: authorizations.append((context.current_execution_id, action))),
        invocation_journal=graph.sequence.invocation_journal, argument_resolver=graph.arguments)
    graph.sequence.stop()
    graph.sequence.install_node_owner_port(ProtocolNodeType.SCRIPT, port)
    graph.sequence.start()
    return owner, process, authorizations


def _script_definition():
    return {"package_id": "user.tools.public_script", "version": "1", "llm_name": "user_tool_public_script",
        "display_name": "Public material SCRIPT", "description": "Public exact pin and real source-test worker.",
        "input_schema": VALUE_SCHEMA, "output_schema": VALUE_SCHEMA,
        "binding": {"kind": "script", "ref_id": "public_script", "version": "1",
            "material_path": "materials/entry.py", "runtime_profile": "python_run_json_v1", "entrypoint": "run"}}


def _public_tool_binding(graph, identifier):
    return {"kind": "tool", **graph.describe(identifier)["content_pin"]}


def test_public_script_draft_export_attachment_import_prepare_and_standard_node(graph, tmp_path):
    owner, process, authorizations = _install_script(graph, tmp_path / "fixed-worker")
    draft = graph.call("beichen_tools_create_package", {"definition": _script_definition(), "script_text": SOURCE}).output
    inspected = graph.call("beichen_tools_inspect_package", {"candidate_id": draft["candidate_id"]}).output
    assert inspected["binding"]["definition_hash"] is None
    assert inspected["binding_preparation"]["state"] == "ready" and not process.commands
    exported = graph.call("beichen_tools_export_package", {"candidate_id": draft["candidate_id"]})
    assert len(exported.response_attachments) == 1
    attachment = exported.response_attachments[0]
    attached = graph.event.model_copy(update={"payload": graph.event.payload.model_copy(update={
        "content": [*graph.event.payload.content, AttachmentContentPart(attachment=attachment)]})})
    imported = graph.call("beichen_tools_import_package", {"attachment_id": attachment.attachment_id}, graph.context(attached)).output
    assert imported["candidate_id"] == draft["candidate_id"] and not imported["auto_registered"]
    prepared = graph.call("beichen_tools_prepare_package", {"candidate_id": imported["candidate_id"]}).output
    assert prepared["candidate_id"] != draft["candidate_id"] and not prepared["auto_registered"]
    assert prepared["binding"]["definition_hash"] == inspected["binding_preparation"]["definition_hash"]
    assert prepared["owner_binding_pin"]["program_pins_read"] is False and not process.commands
    old = graph.call("beichen_tools_inspect_package", {"candidate_id": draft["candidate_id"]}).output
    assert old["binding"]["definition_hash"] is None and old["manifest_hash"] == draft["manifest_hash"]
    registered = graph.call("beichen_tools_register_package", {"candidate_id": prepared["candidate_id"]}).output
    assert registered["catalog_loaded"] and process.execution_count() == 0
    graph.describe("user.tools.public_script")
    body = _body("synthetic.public_script_graph", [_node("script", "script", prepared["binding"],
        {"context_key": "value"}, binding_hash=registered["binding_hash"])])
    body["metadata"]["input_schema"] = body["metadata"]["output_schema"] = VALUE_SCHEMA
    body["nodes"][-1]["metadata"]["argument_bindings"] = {
        "value": {"node_output": {"node_id": "script", "path": ["value"]}}}
    candidate = graph.call("beichen_sequence_create_protocol", {"definition": body}).output["candidate_id"]
    graph.call("beichen_sequence_validate_protocol", {"candidate_id": candidate})
    graph.call("beichen_sequence_register_protocol", {"candidate_id": candidate})
    graph.describe(body["protocol_id"], "ability_protocol")
    actual = graph.call("beichen_sequence_run_protocol", {"protocol_id": body["protocol_id"], "input": {"value": 41}})
    assert actual.output["status"] == "completed" and actual.output["output"] == {"value": 42}
    assert process.execution_count() == 1 and len(authorizations) == 1
    assert authorizations[0] == (actual.execution_id, "process.control")
    record = graph.sequence.invocation_journal.read(actual.output["protocol_invocation_id"])
    receipts = json.loads(record["node_receipts_json"])
    receipt = next(item["receipt"] for item in receipts if item["status"] == "child_completed")
    assert receipt["exit_code"] == 0 and receipt["deployment"] == "source_test_only"
    assert receipt["pin"]["source_sha256"] == prepared["binding"]["definition_hash"]
    assert not (owner.workspace_root / "core").exists()


def test_public_prepare_does_not_redefine_a_published_null_pin_version(graph, tmp_path):
    _, process, _ = _install_script(graph, tmp_path / "fixed-worker")
    draft = graph.call("beichen_tools_create_package", {"definition": _script_definition(), "script_text": SOURCE}).output
    first = graph.call("beichen_tools_register_package", {"candidate_id": draft["candidate_id"]}).output
    assert first["revision"] == 1
    denied = _invoke(graph, "beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]})
    assert denied.status == ToolExecutionStatus.FAILED
    assert graph.tools.registered_candidate("user.tools.public_script") == draft["candidate_id"]
    prepared = graph.call("beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"], "version": "2"}).output
    assert prepared["definition"]["version"] == "2" and prepared["candidate_id"] != draft["candidate_id"]
    assert not prepared["auto_registered"] and process.execution_count() == 0
    old = graph.call("beichen_tools_inspect_package", {"candidate_id": draft["candidate_id"]}).output
    assert old["binding"]["definition_hash"] is None and old["registered"] and old["current_revision"] == 1
    graph.describe("user.tools.public_script")
    assert graph.call("user_tool_public_script", {"value": 4}).output == {"value": 5}
    changed = graph.call("beichen_tools_register_package", {"candidate_id": prepared["candidate_id"], "expected_revision": 1}).output
    assert changed["revision"] == 2 and changed["catalog_loaded"]
    assert graph.call("beichen_tools_inspect_package", {"candidate_id": draft["candidate_id"]}).output["binding"]["definition_hash"] is None


def test_public_inspect_reports_unparseable_draft_material_without_execution(graph):
    draft = graph.call("beichen_tools_create_package", {"definition": _script_definition(), "script_text": "def run("}).output
    inspected = graph.call("beichen_tools_inspect_package", {"candidate_id": draft["candidate_id"]}).output
    assert inspected["binding_preparation"] == {"state": "blocked", "kind": "script", "reason_code": "owned_material_pin_unavailable"}
    assert not inspected["validation_performed"] and not inspected["registered"]


def _mcp_draft(root):
    program = root / "explicit-synthetic-program.bin"
    program.write_bytes(b"synthetic fixture bytes, never executed")
    config = {"configuration_version": 1, "transport": "stdio", "connection_id": "synthetic_connection",
        "connection_version": "1", "server_name": "Synthetic", "server_version": "1", "tool_name": "bounded_tool",
        "program": {"path": str(program)}, "arguments": [], "server_output_schema": VALUE_SCHEMA}
    return program, {MCP_CONFIG_PATH: json.dumps(config).encode()}


def test_mcp_draft_inspection_is_passive_and_explicit_prepare_rechecks_process_authority(graph, tmp_path, monkeypatch):
    from core.beichen_hub.sequence_protocol import managed_mcp_material
    program, files = _mcp_draft(tmp_path)
    allowed, authorizations, reads = [False], [], []
    def authorize(context, action):
        authorizations.append((context.current_execution_id, action, allowed[0]))
        return None if allowed[0] else "synthetic_current_process_denied"
    owner = ManagedMcpOwner(workspace_root=tmp_path / "mcp-data", authorizer=authorize)
    graph.tools.binding_resolver.mcp_owner = owner
    def forbidden_read(*args, **kwargs):
        reads.append(args[0])
        raise AssertionError("passive inspection or a denied preparation read a program")
    monkeypatch.setattr(managed_mcp_material, "read_owned_file", forbidden_read)
    config = AttachmentReference(media_type=AttachmentMediaType.FILE, filename="mcp_connection.json",
        locators=[AttachmentLocator(kind=AttachmentLocatorKind.BASE64, value=base64.b64encode(files[MCP_CONFIG_PATH]).decode())])
    attached = graph.event.model_copy(update={"payload": graph.event.payload.model_copy(update={
        "content": [AttachmentContentPart(attachment=config)]})})
    envelope = {"type": "object", "properties": {"content": {"type": "array", "maxItems": 256, "items": {"type": "object"}},
        "structuredContent": VALUE_SCHEMA, "isError": {"type": "boolean"}, "_meta": {"type": "object"}},
        "required": ["content", "isError", "structuredContent"], "additionalProperties": False}
    definition = {**_script_definition(), "package_id": "user.tools.public_mcp", "llm_name": "user_tool_public_mcp",
        "output_schema": envelope, "binding": {"kind": "mcp", "ref_id": "public_mcp", "version": "1"}}
    draft = graph.call("beichen_tools_create_package", {"definition": definition,
        "materials": [{"attachment_id": config.attachment_id, "destination": MCP_CONFIG_PATH, "format": "file"}]}, graph.context(attached)).output
    info = graph.call("beichen_tools_inspect_package", {"candidate_id": draft["candidate_id"]}).output
    assert info["binding_preparation"]["state"] == "requires_program_pins"
    assert info["binding_preparation"]["missing_program_pins"] == [{"path": str(program), "reason_code": "mcp_program_pin_required"}]
    assert not reads and not authorizations and not owner.workspace_root.exists()
    denied = _invoke(graph, "beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]})
    assert denied.status == ToolExecutionStatus.FAILED and denied.error_code == MCP_BLOCKED
    assert not reads and len(authorizations) == 1 and authorizations[0][1:] == ("process.control", False)
    monkeypatch.undo()
    allowed[0] = True
    prepared = graph.call("beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]}).output
    assert prepared["owner_binding_pin"]["program_pins_read"]
    assert prepared["binding"]["definition_hash"] == prepared["owner_binding_pin"]["definition_hash"]
    assert not owner.workspace_root.exists() and not prepared["auto_registered"]
    assert graph.call("beichen_tools_inspect_package", {"candidate_id": draft["candidate_id"]}).output["binding_preparation"]["state"] == "requires_program_pins"
    with pytest.raises(ValueError):
        McpCandidateConfig.model_validate_json(files[MCP_CONFIG_PATH])


def test_mcp_prepare_reuses_owned_reader_and_total_artifact_budget(tmp_path, monkeypatch):
    from core.beichen_hub.sequence_protocol import managed_mcp_material
    program, files = _mcp_draft(tmp_path)
    config = json.loads(files[MCP_CONFIG_PATH])
    extra = tmp_path / "explicit-other.bin"
    extra.write_bytes(b"12345")
    config["additional_program_artifacts"] = [{"path": str(extra)}]
    files[MCP_CONFIG_PATH] = json.dumps(config).encode()
    monkeypatch.setattr(managed_mcp_material, "MAX_PACKAGE_BYTES", program.stat().st_size + 4)
    boundaries = []
    with pytest.raises(ValueError):
        prepare_configuration(files, before_read=lambda: boundaries.append(True))
    assert len(boundaries) == 2 and json.loads(files[MCP_CONFIG_PATH])["program"].get("sha256") is None
    config["program"]["sha256"] = "0" * 64
    files[MCP_CONFIG_PATH] = json.dumps(config).encode()
    with pytest.raises(ValueError, match="does not silently rebind"):
        prepare_configuration(files, before_read=lambda: None)


def _register_read_protocol(graph, identifier="synthetic.withdraw_child", *, version="1"):
    binding = _public_tool_binding(graph, "fixture.left")
    body = _body(identifier, [_node("read", "tool", binding, {"context_key": "value"})])
    body["version"] = version
    body["nodes"][-1]["metadata"]["argument_bindings"]["sum"]["node_output"]["path"] = ["value"]
    candidate = graph.call("beichen_sequence_create_protocol", {"definition": body}).output["candidate_id"]
    return body, graph.call("beichen_sequence_register_protocol", {"candidate_id": candidate})


def test_protocol_public_withdraw_inspect_history_export_cas_replay_restart_and_reload_failure(graph, tmp_path, monkeypatch):
    body, registered = _register_read_protocol(graph)
    identifier = body["protocol_id"]
    info = graph.call("beichen_sequence_inspect_protocol", {"protocol_id": identifier}).output
    assert info["active"] and info["current_revision"] == 1 and not info["execution_authorized"]
    pin = ProtocolVersionPin.model_validate(info["content_pin"])
    graph.describe(identifier, "ability_protocol")
    stale = graph.context()
    service = graph.packages
    original_path = graph.author.store.root / info["candidate_id"]
    original_files = directory_files(original_path)
    assert "portable_manifest.json" not in original_files
    exported = graph.call("beichen_sequence_export_package", {"kind": "protocol", "id": identifier})
    before = exported.output
    before_bytes = service.artifact_path(before["artifact_id"]).read_bytes()
    assert len(exported.response_attachments) == 1
    durable = service.inspect_export(before["candidate_id"], before["artifact_id"])
    assert durable["definition_package_hash"] == before["definition_package_hash"]
    effect = graph.executor.project_execution_evidence(exported.execution_id, ToolEvidenceTier.T0).content["effect"]["receipt"]
    assert effect["result_ref"] == f"sequence_package:{before['candidate_id']}"
    assert effect["result_hash"] == canonical_json_hash(durable)
    assert directory_files(original_path) == original_files
    attachment = exported.response_attachments[0]
    attached = graph.event.model_copy(update={"payload": graph.event.payload.model_copy(update={
        "content": [*graph.event.payload.content, AttachmentContentPart(attachment=attachment)]})})
    imported = graph.call("beichen_sequence_import_package", {"attachment_id": attachment.attachment_id}, graph.context(attached)).output
    assert not imported["registered"] and not imported["execution_allowed"]
    portable = graph.call("beichen_sequence_export_package", {"kind": "candidate", "id": imported["candidate_id"]}).output
    assert service.artifact_path(portable["artifact_id"]).read_bytes() == before_bytes
    generation = graph.protocols.generation
    def fail_reload():
        raise ValueError("synthetic reload fault")
    monkeypatch.setattr(graph.protocols, "reload", fail_reload)
    withdrawn = graph.call("beichen_sequence_unregister_protocol", {"protocol_id": identifier, "expected_revision": 1})
    assert withdrawn.output["revision"] == 2 and not withdrawn.output["active"] and not withdrawn.output["catalog_loaded"]
    assert graph.protocols.generation == generation
    assert identifier not in {item.protocol_id for item in graph.protocols.list_protocols()}
    with pytest.raises(HubRuntimeError) as blocked:
        graph.protocols.get_exact(pin)
    assert blocked.value.code == HUB_SEQUENCE_PROTOCOL_UNKNOWN
    new_call = _invoke(graph, "beichen_sequence_run_protocol", {"protocol_id": identifier, "input": {"value": 2}}, stale)
    assert new_call.status != ToolExecutionStatus.SUCCEEDED and not graph.left.values
    info = graph.call("beichen_sequence_inspect_protocol", {"protocol_id": identifier, "version": "1"}).output
    assert not info["active"] and info["candidate_id"] == registered.output.get("candidate_id", graph.author.registered_candidate(identifier))
    after = graph.call("beichen_sequence_export_package", {"kind": "protocol", "id": identifier, "version": "1"}).output
    assert after["candidate_id"] == before["candidate_id"]
    assert service.artifact_path(after["artifact_id"]).read_bytes() == before_bytes
    assert directory_files(original_path) == original_files
    missing = _invoke(graph, "beichen_sequence_inspect_protocol", {"protocol_id": identifier, "version": "missing"})
    assert missing.status == ToolExecutionStatus.FAILED
    missing_export = _invoke(graph, "beichen_sequence_export_package", {"kind": "protocol", "id": identifier, "version": "missing"})
    assert missing_export.status == ToolExecutionStatus.FAILED
    context = replace(graph.context(), current_execution_id=withdrawn.execution_id)
    replay = graph.author.unregister(identifier, 1, context)
    assert replay["registration_id"] == withdrawn.output["registration_id"] and replay["revision"] == 2
    with pytest.raises(ValueError, match="another lifecycle action or CAS input"):
        graph.author.unregister(identifier, 2, context)
    with pytest.raises(ValueError, match="another lifecycle action or CAS input"):
        graph.author.register(before["candidate_id"], 2, context)
    replay_registration = graph.author.register(before["candidate_id"], None,
        replace(context, current_execution_id=registered.execution_id))
    assert replay_registration["registration_id"] == registered.output["registration_id"] and not graph.author.is_active(identifier)
    restarted = ProtocolCompositionAuthor(graph.author.root)
    restarted_registry = AbilityProtocolRegistry(providers=(restarted,))
    restarted_registry.start()
    try:
        assert not restarted_registry.list_protocols()
        assert restarted_registry.read_accepted(pin).version == "1"
        assert restarted.inspect(identifier)["current_revision"] == 2
    finally:
        restarted_registry.stop()
    monkeypatch.undo()
    body["version"] = "2"
    candidate = graph.call("beichen_sequence_create_protocol", {"definition": body}).output["candidate_id"]
    updated = graph.call("beichen_sequence_register_protocol", {"candidate_id": candidate, "expected_revision": 2}).output
    assert updated["revision"] == 3 and updated["catalog_loaded"]
    current = graph.call("beichen_sequence_inspect_protocol", {"protocol_id": identifier}).output
    history = graph.call("beichen_sequence_inspect_protocol", {"protocol_id": identifier, "version": "1"}).output
    assert current["active"] and current["version"] == "2" and history["version"] == "1" and not history["is_current_candidate"]
    assert graph.call("beichen_sequence_export_package", {"kind": "protocol", "id": identifier, "version": "1"}).output["candidate_id"] == before["candidate_id"]


def test_original_author_tables_migrate_without_rebinding_accepted_operations(graph, tmp_path):
    author = ProtocolCompositionAuthor(tmp_path / "original-author")
    body = {"protocol_id": "synthetic.original_tables", "protocol_name": "Original accepted record", "version": "1",
        "description": "Original author table migration fixture", "entry_node": "done",
        "nodes": [{"node_id": "done", "node_type": "output", "title": "Done"}]}
    context = replace(graph.context(), current_execution_id=new_execution_id())
    candidate = author.create(body, context)["candidate_id"]
    with sqlite3.connect(author.root / "registrations.sqlite3") as connection:
        connection.execute("CREATE TABLE heads (protocol_id TEXT PRIMARY KEY, candidate_id TEXT NOT NULL, version TEXT NOT NULL, revision INTEGER NOT NULL)")
        connection.execute("CREATE TABLE registrations (registration_id TEXT PRIMARY KEY, protocol_id TEXT NOT NULL, candidate_id TEXT NOT NULL, version TEXT NOT NULL, revision INTEGER NOT NULL, operation_id TEXT NOT NULL UNIQUE, registered_at TEXT NOT NULL)")
        connection.execute("INSERT INTO heads VALUES (?, ?, ?, ?)", (body["protocol_id"], candidate, "1", 1))
        connection.execute("INSERT INTO registrations VALUES (?, ?, ?, ?, ?, ?, ?)",
            ("seqreg_original", body["protocol_id"], candidate, "1", 1, context.current_execution_id, "2026-10-09T00:00:00+00:00"))
    replay = author.register(candidate, None, context)
    assert replay["registration_id"] == "seqreg_original" and replay["revision"] == 1
    with pytest.raises(ValueError, match="another lifecycle action or CAS input"):
        author.unregister(body["protocol_id"], 1, context)
    withdrawn = author.unregister(body["protocol_id"], 1, replace(context, current_execution_id=new_execution_id()))
    assert withdrawn["revision"] == 2 and not author.load()
    restarted = ProtocolCompositionAuthor(author.root)
    assert restarted.get_version(body["protocol_id"], "1").version == "1"
    with restarted._connect() as connection:
        assert connection.execute("SELECT action, count(*) FROM registrations GROUP BY action ORDER BY action").fetchall() == [("register", 1), ("unregister", 1)]


def _parent(graph, mode, *, gate=False):
    child, _ = _register_read_protocol(graph)
    pin = graph.describe(child["protocol_id"], "ability_protocol")["definition"]["content_pin"]
    binding, kind = {"kind": "protocol", **pin}, "protocol"
    if mode == "promoted":
        promoted = {"package_id": "user.tools.withdraw_child", "version": "1", "llm_name": "user_tool_withdraw_child",
            "display_name": "Accepted withdraw child", "description": "Original protocol resume, never re-admission.",
            "input_schema": async_input_schema(INPUT), "output_schema": async_output_schema(OUTPUT), "binding": binding}
        candidate = graph.call("beichen_tools_create_package", {"definition": promoted}).output["candidate_id"]
        graph.call("beichen_tools_register_package", {"candidate_id": candidate})
        binding, kind = _public_tool_binding(graph, promoted["package_id"]), "tool"
    nodes = [_node("child", kind, binding, {"context_key": "value"})]
    if gate:
        nodes.insert(0, _node("gate", "tool", _public_tool_binding(graph, "fixture.left"), {"context_key": "value"}))
    body = _body("synthetic.withdraw_parent", nodes)
    body["nodes"][-1]["node_id"] = "parent_done"
    body["bindings"][-1]["to_node"] = "parent_done"
    candidate = graph.call("beichen_sequence_create_protocol", {"definition": body}).output["candidate_id"]
    graph.call("beichen_sequence_register_protocol", {"candidate_id": candidate})
    graph.describe(body["protocol_id"], "ability_protocol")
    graph.sequence.stop()
    held = _HoldLeaf(graph.sequence.node_dispatcher._owner_ports[ProtocolNodeType.TOOL])
    graph.sequence.install_node_owner_port(ProtocolNodeType.TOOL, held)
    graph.sequence.start()
    return child, body, held


@pytest.mark.parametrize("mode", ["direct", "promoted"])
def test_withdrawn_protocol_allows_only_original_accepted_pending_resume(graph, mode):
    child, parent, held = _parent(graph, mode)
    first = graph.call("beichen_sequence_run_protocol", {"protocol_id": parent["protocol_id"], "input": {"value": 3}})
    assert first.output["status"] == "awaiting_child" and held.admissions == 1 and not graph.left.values
    before = graph.sequence.invocation_journal.checkpoint(first.output["protocol_invocation_id"])
    graph.call("beichen_sequence_unregister_protocol", {"protocol_id": child["protocol_id"], "expected_revision": 1})
    graph.call("beichen_sequence_unregister_protocol", {"protocol_id": parent["protocol_id"], "expected_revision": 1})
    if mode == "promoted":
        candidate = graph.tools.registered_candidate("user.tools.withdraw_child")
        assert not graph.tools.validate(candidate, graph.context())["execution_admissible"]
        denied = _invoke(graph, "user_tool_withdraw_child", {"input": {"value": 9}})
        assert denied.status == ToolExecutionStatus.FAILED and held.admissions == 1
    resumed = graph.call("beichen_sequence_run_protocol", {"protocol_id": parent["protocol_id"],
        "resume_invocation_id": first.output["protocol_invocation_id"]})
    assert resumed.output["status"] == "completed" and resumed.output["output"] == {"sum": 3}
    assert resumed.execution_id != first.execution_id and held.admissions == 1 and graph.left.values == [3]
    assert before["parent_operation_id"] == first.execution_id
    another = _invoke(graph, "beichen_sequence_run_protocol", {"protocol_id": parent["protocol_id"], "input": {"value": 4}})
    assert another.status == ToolExecutionStatus.FAILED and another.error_code == HUB_SEQUENCE_PROTOCOL_UNKNOWN
    assert graph.left.values == [3]


@pytest.mark.parametrize("mode", ["direct", "promoted"])
def test_accepted_parent_does_not_grant_a_not_yet_admitted_withdrawn_child(graph, mode):
    child, parent, held = _parent(graph, mode, gate=True)
    first = graph.call("beichen_sequence_run_protocol", {"protocol_id": parent["protocol_id"], "input": {"value": 4}})
    assert first.output["status"] == "awaiting_child" and held.admissions == 1
    graph.call("beichen_sequence_unregister_protocol", {"protocol_id": child["protocol_id"], "expected_revision": 1})
    resumed = _invoke(graph, "beichen_sequence_run_protocol", {"protocol_id": parent["protocol_id"],
        "resume_invocation_id": first.output["protocol_invocation_id"]})
    assert resumed.status == ToolExecutionStatus.FAILED and resumed.error_code == HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID
    assert resumed.output["protocol_result"]["status"] == "failed"
    assert graph.left.values == [4] and held.admissions == 1
    assert graph.sequence.invocation_journal.read(first.output["protocol_invocation_id"])["status"] == "failed"
    with graph.sequence.invocation_journal._connect() as connection:
        assert connection.execute("SELECT count(*) FROM protocol_invocations WHERE protocol_id=?", (child["protocol_id"],)).fetchone()[0] == 0


@pytest.mark.parametrize("allowed", [False, True])
def test_withdrawn_accepted_resume_keeps_current_m4_on_not_yet_executed_script(graph, tmp_path, monkeypatch, allowed):
    class ProcessBridge:
        calls = []
        revision = 7

        def request(self, run_id, operation, arguments):
            assert operation == BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION
            assert arguments == {"person_id": "PID_SYNTHETIC_CALLER", "permission": "process.control"}
            self.calls.append((run_id, self.revision, allowed))
            return {"allowed": allowed, "person_id": arguments["person_id"], "permission": arguments["permission"],
                "permission_group_id": "PGR_SYNTHETIC_CURRENT", "group_revision": self.revision,
                "governance_revision": self.revision}

    bridge = ProcessBridge()
    authorizer = CurrentNodeActionAuthorizer(BeichenAuthorizationCapabilityPolicy(
        effect_authorizer=HostCurrentEffectAuthorizer(bridge).authorize_tool))
    script_owner, process, _ = _install_script(graph, tmp_path / "fixed-worker", authorizer=authorizer)
    draft = graph.call("beichen_tools_create_package", {"definition": _script_definition(), "script_text": SOURCE}).output
    prepared = graph.call("beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]}).output
    registered = graph.call("beichen_tools_register_package", {"candidate_id": prepared["candidate_id"]}).output
    graph.describe("user.tools.public_script")
    read = _public_tool_binding(graph, "fixture.left")
    body = _body("synthetic.current_resume_authority", [
        _node("gate", "tool", read, {"context_key": "value"}),
        _node("script", "script", prepared["binding"], {"node_output": {"node_id": "gate", "path": ["value"]}}, binding_hash=registered["binding_hash"]),
    ])
    body["metadata"]["output_schema"] = VALUE_SCHEMA
    body["nodes"][-1]["metadata"]["argument_bindings"] = {"value": {"node_output": {"node_id": "script", "path": ["value"]}}}
    candidate = graph.call("beichen_sequence_create_protocol", {"definition": body}).output["candidate_id"]
    graph.call("beichen_sequence_register_protocol", {"candidate_id": candidate})
    graph.describe(body["protocol_id"], "ability_protocol")
    graph.sequence.stop()
    held = _HoldLeaf(graph.sequence.node_dispatcher._owner_ports[ProtocolNodeType.TOOL])
    graph.sequence.install_node_owner_port(ProtocolNodeType.TOOL, held)
    graph.sequence.start()
    def context():
        value = graph.context()
        return replace(value, governance_caller_binding=GovernanceCallerBinding(run_id=value.run_id,
            principal_id="PID_SYNTHETIC_CALLER", permission_group_id="PGR_SYNTHETIC_FROZEN", governance_revision=7))
    first = graph.call("beichen_sequence_run_protocol", {"protocol_id": body["protocol_id"], "input": {"value": 6}}, context())
    assert first.output["status"] == "awaiting_child" and not bridge.calls and process.execution_count() == 0
    graph.call("beichen_sequence_unregister_protocol", {"protocol_id": body["protocol_id"], "expected_revision": 1})
    bridge.revision = 8
    commands_before_resume = tuple(command for command, _ in process.commands)
    observed = []
    original_resume = graph.sequence.resume

    def record_resume(*args, **kwargs):
        result = original_resume(*args, **kwargs)
        observed.append(result)
        return result

    monkeypatch.setattr(graph.sequence, "resume", record_resume)
    public = _invoke(graph, "beichen_sequence_run_protocol", {"protocol_id": body["protocol_id"],
        "resume_invocation_id": first.output["protocol_invocation_id"]}, context())
    resumed, = observed
    assert resumed.status == (ProtocolRuntimeStatus.COMPLETED if allowed else ProtocolRuntimeStatus.BLOCKED)
    if allowed:
        assert public.status == ToolExecutionStatus.SUCCEEDED
        assert resumed.output == public.output["output"] == {"value": 7}
    else:
        assert public.status == ToolExecutionStatus.FAILED
        assert public.error_code == HUB_SEQUENCE_PROTOCOL_RUNTIME_INVALID
        assert public.output["protocol_result"]["status"] == "blocked"
        assert "output" not in public.output["protocol_result"]
        # The private result retains the earlier completed read, not an output
        # from the denied SCRIPT or the graph's unvisited terminal OUTPUT node.
        gate, = [step for step in resumed.steps if step.node_id == "gate"
                 and step.outcome == ProtocolRuntimeStepOutcome.COMPLETED]
        assert resumed.output == {"value": json.loads(gate.message)["value"]} == {"value": 6}
        assert resumed.reason_code == "beichen_governance_effect_denied"
        assert resumed.blocked_node_id == "script" and resumed.completed_node_id is None
        # The earlier fixed-runtime inventory probe is not a user-code launch.
        assert tuple(command for command, _ in process.commands) == commands_before_resume
        assert all("--inventory" in command for command in commands_before_resume)
        assert not script_owner.workspace_root.exists()
        script_steps = [step for step in resumed.steps if step.node_id == "script"]
        assert len(script_steps) == 1 and script_steps[0].reason_code == "beichen_governance_effect_denied"
        assert script_steps[0].child_receipt is None
        record = graph.sequence.invocation_journal.read(first.output["protocol_invocation_id"])
        assert record["status"] == "blocked" and record["current_node_id"] == "script" and record["output_hash"]
        assert not any(item["node_id"] == "script" and item["status"] == "child_started"
                       for item in json.loads(record["node_receipts_json"]))
    assert bridge.calls == [(first.run_id, 8, allowed)] and process.execution_count() == int(allowed)
    assert held.admissions == 1 and graph.left.values == [6]


def test_public_tool_content_pin_preserves_definition_and_exact_author_forwarding(graph):
    original = next(item for item in graph.context().catalog_snapshot.capabilities if item.capability_id == "fixture.left")
    original_body, original_hash = original.model_dump(mode="json"), original.definition_hash
    disclosed = graph.describe("fixture.left")
    assert disclosed["definition"] == original_body and "definition_hash" not in disclosed["definition"]
    assert disclosed["content_pin"] == {"ref_id": original.capability_id, "definition_hash": original_hash}
    context = graph.context()
    receipts = graph.state.capability_disclosures.list_eligible_definition_receipts(
        run_id=context.run_id, logical_work_thread=context.logical_work_thread,
        work_mode_id=context.work_mode.definition.mode_id, control_mode=context.control_mode,
        catalog_generation=context.catalog_snapshot.generation, catalog_hash=context.catalog_snapshot.catalog_hash)
    assert any(item.target_id == original.capability_id and item.definition_hash == disclosed["content_pin"]["definition_hash"] for item in receipts)
    definition = {"package_id": "user.tools.public_forward", "version": "1", "llm_name": "user_tool_public_forward",
        "display_name": "Public exact TOOL", "description": "Original public D2 definition pin and executor forwarding.",
        "input_schema": disclosed["definition"]["input_schema"], "output_schema": disclosed["definition"]["output_schema"],
        "binding": {"kind": "tool", **disclosed["content_pin"]}}
    candidate = graph.call("beichen_tools_create_package", {"definition": definition}).output["candidate_id"]
    graph.call("beichen_tools_validate_package", {"candidate_id": candidate})
    registered = graph.call("beichen_tools_register_package", {"candidate_id": candidate}).output
    outer = graph.describe(definition["package_id"])
    assert outer["content_pin"] == {"ref_id": definition["package_id"], "definition_hash": registered["accepted_definition_hash"]}
    assert graph.call(definition["llm_name"], {"value": 11}).output == {"value": 11}
    body = _body("synthetic.public_exact_tool", [_node("tool", "tool", {"kind": "tool", **outer["content_pin"]}, {"context_key": "value"})])
    body["nodes"][-1]["metadata"]["argument_bindings"]["sum"]["node_output"]["path"] = ["value"]
    protocol_candidate = graph.call("beichen_sequence_create_protocol", {"definition": body}).output["candidate_id"]
    graph.call("beichen_sequence_validate_protocol", {"candidate_id": protocol_candidate})
    graph.call("beichen_sequence_register_protocol", {"candidate_id": protocol_candidate})
    graph.describe(body["protocol_id"], "ability_protocol")
    actual = graph.call("beichen_sequence_run_protocol", {"protocol_id": body["protocol_id"], "input": {"value": 12}})
    assert actual.output["status"] == "completed" and actual.output["output"] == {"sum": 12}
    assert graph.left.values == [11, 12]
