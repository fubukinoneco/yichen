"""Official SDK public author chain; declared source-test server, no release claim."""
from __future__ import annotations

import base64
import json
import sys
from pathlib import Path

from core.beichen_hub.capabilities.tool_package_contracts import ToolBinding
from core.beichen_hub.contracts import (
    AttachmentContentPart, AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType,
    AttachmentReference, ProtocolNodeType,
)
from core.beichen_hub.sequence_protocol.managed_mcp_admission import MCP_CONFIG_PATH
from core.beichen_hub.sequence_protocol.managed_mcp_node import ManagedMcpNodePort

from .test_managed_mcp_runtime import INPUT_SCHEMA, OUTPUT_SCHEMA, SERVER_PATH, assert_closed, make_owner
from .test_managed_script_runtime import VALUE_SCHEMA
from .test_sequence_owned_async import graph  # noqa: F401


def test_public_draft_program_pin_prepare_import_register_call_and_standard_mcp_node(graph, tmp_path):
    authorizations = []
    def authorize(context, action):
        assert action == "process.control" and context.current_execution_id is not None
        authorizations.append((context.current_execution_id, action))
    owner, client = make_owner(tmp_path, authorizer=authorize)
    graph.tools.binding_resolver.mcp_owner = owner
    graph.sequence.stop()
    graph.sequence.install_node_owner_port(ProtocolNodeType.MCP, ManagedMcpNodePort(owner=owner,
        binding_resolver=lambda request: graph.tools.resolve_owned_binding(
            ToolBinding.model_validate(request.node.metadata["owner_binding"]), request.owner_context,
            binding_hash=request.node.metadata["owner_binding_hash"]),
        authorizer=authorize, invocation_journal=graph.sequence.invocation_journal,
        argument_resolver=graph.arguments))
    graph.sequence.start()
    config = {"configuration_version": 1, "transport": "stdio", "connection_id": "synthetic_connection",
        "connection_version": "1", "server_name": "Beichen synthetic MCP", "server_version": "1",
        "tool_name": "bounded_tool", "program": {"path": str(Path(sys.executable).resolve())},
        "arguments": ["-I", {"material_path": "materials/server.py"}],
        "server_output_schema": OUTPUT_SCHEMA, "timeout_seconds": 15}
    materials = {MCP_CONFIG_PATH: json.dumps(config).encode(), "materials/server.py": SERVER_PATH.read_bytes()}
    attachments, declarations = [], []
    for destination, content in materials.items():
        attachment = AttachmentReference(media_type=AttachmentMediaType.FILE, filename=Path(destination).name,
            locators=[AttachmentLocator(kind=AttachmentLocatorKind.BASE64, value=base64.b64encode(content).decode("ascii"))])
        attachments.append(AttachmentContentPart(attachment=attachment))
        declarations.append({"attachment_id": attachment.attachment_id, "destination": destination, "format": "file"})
    attached = graph.event.model_copy(update={"payload": graph.event.payload.model_copy(update={"content": attachments})})
    envelope = {"type": "object", "properties": {"content": {"type": "array", "maxItems": 256, "items": {"type": "object"}},
        "structuredContent": OUTPUT_SCHEMA, "isError": {"type": "boolean"}, "_meta": {"type": "object"}},
        "required": ["content", "isError", "structuredContent"], "additionalProperties": False}
    definition = {"package_id": "user.tools.public_mcp", "version": "1", "llm_name": "user_tool_public_mcp",
        "display_name": "Public standard MCP", "description": "Actual SDK and public immutable material preparation.",
        "input_schema": INPUT_SCHEMA, "output_schema": envelope,
        "binding": {"kind": "mcp", "ref_id": "public_mcp", "version": "1"}}
    draft = graph.call("beichen_tools_create_package", {"definition": definition, "materials": declarations,
        "required_paths": sorted(materials)}, graph.context(attached)).output
    inspected = graph.call("beichen_tools_inspect_package", {"candidate_id": draft["candidate_id"]}).output
    assert inspected["binding_preparation"]["state"] == "requires_program_pins"
    assert not authorizations and client.outcomes == [] and not owner.workspace_root.exists()
    prepared = graph.call("beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]}).output
    assert prepared["binding"]["definition_hash"] and prepared["candidate_id"] != draft["candidate_id"]
    assert prepared["owner_binding_pin"]["program_pins_read"] and not prepared["auto_registered"]
    assert authorizations == [(graph.recorder.results[-1].execution_id, "process.control")]
    assert client.outcomes == [] and not owner.workspace_root.exists()
    old = graph.call("beichen_tools_inspect_package", {"candidate_id": draft["candidate_id"]}).output
    assert old["binding"]["definition_hash"] is None and old["binding_preparation"]["state"] == "requires_program_pins"
    ready = graph.call("beichen_tools_inspect_package", {"candidate_id": prepared["candidate_id"]}).output
    assert ready["binding_preparation"]["state"] == "ready" and ready["binding_preparation"]["matches_declared_pin"]
    exported = graph.call("beichen_tools_export_package", {"candidate_id": prepared["candidate_id"]})
    attachment = exported.response_attachments[0]
    imported_event = graph.event.model_copy(update={"payload": graph.event.payload.model_copy(update={
        "content": [AttachmentContentPart(attachment=attachment)]})})
    imported = graph.call("beichen_tools_import_package", {"attachment_id": attachment.attachment_id}, graph.context(imported_event)).output
    assert imported["candidate_id"] == prepared["candidate_id"] and not imported["auto_registered"]
    assert client.outcomes == []
    registered = graph.call("beichen_tools_register_package", {"candidate_id": imported["candidate_id"]})
    assert registered.output["catalog_loaded"] and len(client.outcomes) == 1
    assert registered.output["mcp_admission_receipt"]["binding_hash"] == prepared["binding"]["definition_hash"]
    assert not client.outcomes[0].call_started and client.outcomes[0].receipt["call_count"] == 0
    assert_closed(client.outcomes[0].receipt)
    graph.describe(definition["package_id"])
    called = graph.call(definition["llm_name"], {"value": 41})
    assert called.output["structuredContent"]["value"] == 42 and called.protocol_continuation is None
    assert len(client.outcomes) == 2
    assert_closed(client.outcomes[-1].receipt)
    node = {"node_id": "mcp", "node_type": "mcp", "title": "Actual MCP",
        "interface_ref": {"kind": "mcp", "ref_id": "public_mcp"},
        "metadata": {"owner_binding": prepared["binding"], "owner_binding_hash": registered.output["binding_hash"],
                     "argument_bindings": {"value": {"context_key": "value"}}}}
    body = {"protocol_id": "synthetic.public_mcp_graph", "protocol_name": "Public standard MCP", "version": "1",
        "description": "Standard public construction, not a direct dispatch fixture.", "entry_node": "mcp",
        "nodes": [node, {"node_id": "done", "node_type": "output", "title": "Result", "metadata": {
            "argument_bindings": {key: {"node_output": {"node_id": "mcp", "path": [key]}} for key in envelope["required"]}}}],
        "bindings": [{"from_node": "mcp", "to_node": "done"}],
        "metadata": {"input_schema": VALUE_SCHEMA, "output_schema": envelope}}
    candidate = graph.call("beichen_sequence_create_protocol", {"definition": body}).output["candidate_id"]
    graph.call("beichen_sequence_validate_protocol", {"candidate_id": candidate})
    graph.call("beichen_sequence_register_protocol", {"candidate_id": candidate})
    graph.describe(body["protocol_id"], "ability_protocol")
    actual = graph.call("beichen_sequence_run_protocol", {"protocol_id": body["protocol_id"], "input": {"value": 51}})
    assert actual.output["status"] == "completed" and actual.output["output"]["structuredContent"]["value"] == 52
    assert len(client.outcomes) == 3 and client.outcomes[-1].call_started
    assert_closed(client.outcomes[-1].receipt)
    assert not (owner.workspace_root / "core").exists()
