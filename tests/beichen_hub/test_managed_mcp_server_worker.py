"""Real source SDK/fixed-worker evidence and inert frozen packaging declarations."""
from __future__ import annotations

import json
import runpy
import sqlite3
import sys
import types
from dataclasses import replace
from pathlib import Path

import pytest

from core.beichen_hub.capabilities.engineering.config import EngineeringConfig
from core.beichen_hub.capabilities.engineering.process import ControlledProcessRunner
from core.beichen_hub.capabilities.tool_package_contracts import ToolPackageDefinition
from core.beichen_hub.sequence_protocol.managed_mcp_admission import MCP_CONFIG_PATH, candidate_target
from core.beichen_hub.sequence_protocol.managed_mcp_client import McpSessionBlocked
from core.beichen_hub.sequence_protocol.managed_mcp_node import ManagedMcpNodePort
from core.beichen_hub.sequence_protocol.managed_mcp_owner import MCP_FAILED, mcp_operation_id
from core.beichen_hub.sequence_protocol.managed_mcp_server_runtime import ManagedMcpServerRuntime
from core.beichen_hub.sequence_protocol.managed_mcp_server_worker import (
    MCP_RUNTIME_DISTRIBUTIONS, MCP_SERVER_IMPORTS, MCP_SERVER_MANIFEST, MCP_SERVER_PROFILE, MCP_WORKER_SWITCH,
)
from core.beichen_hub.sequence_protocol.package_portable import directory_files
from core.beichen_hub.sequence_protocol.material_execution import read_material, resolve_node_binding
from core.beichen_hub.contracts import ProtocolNodeType, ToolExecutionStatus
from core.beichen_hub.errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN

from .test_managed_mcp_runtime import INPUT_SCHEMA, OUTPUT_SCHEMA, SERVER_PATH, assert_closed, make_owner
from .test_managed_script_declared_tree import _texts
from .test_sequence_material_execution import _material_node
from .test_sequence_public_author_lifecycle import _invoke
from .test_sequence_owned_async import _body, graph  # noqa: F401


class _RecordingRunner(ControlledProcessRunner):
    def __init__(self):
        super().__init__(EngineeringConfig())
        self.commands = []
        self.results = []

    def run(self, command, **kwargs):
        self.commands.append(tuple(command))
        result = super().run(command, **kwargs)
        self.results.append(result)
        return result


def _materials():
    config = {"configuration_version": 2, "transport": "stdio", "runtime_profile": MCP_SERVER_PROFILE,
        "connection_id": "fixed_source_mcp", "connection_version": "1", "server_name": "Beichen synthetic MCP",
        "server_version": "1", "tool_name": "bounded_tool", "server_material_path": "materials/factory.py",
        "server_factory": "create_server", "server_output_schema": OUTPUT_SCHEMA, "timeout_seconds": 15}
    envelope = {"type": "object", "properties": {
        "content": {"type": "array", "maxItems": 256, "items": {"type": "object"}},
        "structuredContent": OUTPUT_SCHEMA, "isError": {"type": "boolean"}, "_meta": {"type": "object"}},
        "required": ["content", "isError", "structuredContent"], "additionalProperties": False}
    definition = {"package_id": "user.tools.fixed_source_mcp", "version": "1", "llm_name": "user_tool_fixed_source_mcp",
        "display_name": "Fixed factory MCP", "description": "A real bounded owned-source MCP server factory.",
        "input_schema": INPUT_SCHEMA, "output_schema": envelope,
        "binding": {"kind": "mcp", "ref_id": "fixed_source_mcp", "version": "1"}}
    materials = {MCP_CONFIG_PATH: json.dumps(config), "materials/serverkit/__init__.py": "",
        "materials/serverkit/backend.py": SERVER_PATH.read_text(encoding="utf-8"),
        "materials/factory.py": "from serverkit.backend import SyntheticServer\n\ndef create_server(owner_metadata):\n    return SyntheticServer()\n",
        "materials/serverkit/references/nested/receipt.txt": "Only this declared synthetic source tree is carried.\n"}
    return definition, materials


def _install_mcp(graph, owner):
    graph.tools.binding_resolver.mcp_owner = owner
    graph.sequence.stop()
    graph.sequence.install_node_owner_port(ProtocolNodeType.MCP, ManagedMcpNodePort(owner,
        binding_resolver=lambda request: resolve_node_binding(graph.tools, request.node, request.owner_context),
        authorizer=owner.authorizer, invocation_journal=graph.sequence.invocation_journal, argument_resolver=graph.arguments))
    graph.sequence.start()


def _ability(prepared, definition, identifier="synthetic.fixed_mcp_owned_capture"):
    body = _body(identifier, [_material_node(prepared, {"context_key": "value"})])
    body["metadata"]["input_schema"] = {"type": "object", "properties": {"value": {"type": "integer"}},
                                         "required": ["value"], "additionalProperties": False}
    body["metadata"]["output_schema"] = definition["output_schema"]
    body["nodes"][-1]["metadata"]["argument_bindings"] = {
        key: {"node_output": {"node_id": "material", "path": [key]}} for key in definition["output_schema"]["required"]}
    return body


def _journal_invocation(graph, invocation_id):
    with sqlite3.connect(graph.journal_path.resolve().as_uri() + "?mode=ro", uri=True) as database:
        database.row_factory = sqlite3.Row
        row = database.execute("SELECT * FROM protocol_invocations WHERE invocation_id = ?", (invocation_id,)).fetchone()
    assert row is not None
    return {**dict(row), "nodes": json.loads(row["node_receipts_json"])}


@pytest.mark.parametrize("graph", [{"material_capture": True}], indirect=True)
def test_fixed_source_factory_public_use_capture_original_tree_and_live_pin_guard(graph, tmp_path):
    owner, client = make_owner(tmp_path / "fixed-server")
    runner = _RecordingRunner()
    owner.server_runtime = ManagedMcpServerRuntime(runner=runner)
    _install_mcp(graph, owner)
    definition, materials = _materials()
    draft = graph.call("beichen_tools_create_package", {"definition": definition, "text_materials": _texts(materials),
        "required_paths": sorted(materials)}).output
    prepared = graph.call("beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]}).output
    body = _ability(prepared, definition)
    created = graph.call("beichen_sequence_create_protocol", {"definition": body}).output
    graph.call("beichen_sequence_register_protocol", {"candidate_id": created["candidate_id"]})
    graph.describe(body["protocol_id"], "ability_protocol")
    assert not runner.commands and not client.outcomes and not owner.workspace_root.exists()
    first = graph.call("beichen_sequence_run_protocol", {"protocol_id": body["protocol_id"], "input": {"value": 41}})
    assert first.output["output"]["structuredContent"]["value"] == 42
    assert len(runner.commands) == 1 and runner.commands[0][-1] == "--preflight"
    assert json.loads(runner.results[0].stdout)["modules"]["__future__"] == {"available": True}
    assert len(client.outcomes) == 2 and [item.receipt["call_count"] for item in client.outcomes] == [0, 1]
    for item in client.outcomes:
        assert_closed(item.receipt)
    cold_journal = _journal_invocation(graph, first.output["protocol_invocation_id"])
    assert cold_journal["status"] == "completed" and cold_journal["parent_operation_id"] == str(first.execution_id)
    cold_starts = [item["receipt"] for item in cold_journal["nodes"] if item["status"] == "child_started"]
    assert len(cold_starts) == 2
    assert cold_starts[0]["receipt_type"] == "managed_mcp_registration_admission"
    assert cold_starts[0]["material_execution_ref"] == prepared["material_ref"]
    assert cold_starts[1]["receipt_type"] == "sequence_managed_mcp_operation"
    assert cold_starts[1]["parent_operation_id"] == str(first.execution_id)
    assert not first.output["output"]["structuredContent"]["secret_inherited"]
    assert graph.tools.registered_candidate(definition["package_id"]) is None
    result = graph.call("beichen_sequence_use_material", {"material_ref": prepared["material_ref"], "arguments": {"value": 51}})
    assert result.output["structuredContent"]["value"] == 52 and len(client.outcomes) == 3
    manifest = graph.author.store.inspect_portable_candidate(created["candidate_id"])
    files = directory_files(graph.author.store.root / created["candidate_id"])
    root = manifest.owned_materials[0].material_root
    assert {path[len(root) + 1:]: data for path, data in files.items() if path.startswith(root + "/")} == read_material(
        graph.tools, prepared["material_ref"])[2]
    accepted = read_material(graph.tools, prepared["material_ref"])
    target = candidate_target(owner, accepted[0], accepted[2])
    assert target.connection.runtime_profile == MCP_SERVER_PROFILE
    assert MCP_WORKER_SWITCH not in target.connection.command and "-I" in target.connection.command
    assert (target.connection.cwd / MCP_SERVER_MANIFEST).is_file()
    calls_before = (target.connection.cwd / "calls.log").read_bytes()
    assert calls_before == b"call\ncall\n"
    admissions_before = set(owner.workspace_root.glob("mcpop_*/admission.json"))
    (target.connection.cwd / "materials/serverkit/backend.py").write_bytes(b"raise AssertionError('must not execute')\n")
    blocked = _invoke(graph, "beichen_sequence_use_material",
        {"material_ref": prepared["material_ref"], "arguments": {"value": 1}})
    assert blocked.status == ToolExecutionStatus.FAILED and blocked.error_code == MCP_FAILED
    assert set(blocked.output) == {"reason_code", "mcp_receipt"}
    assert blocked.output["reason_code"] == "mcp_program_pin_mismatch"
    assert len(client.outcomes) == 4 and sum(item.receipt["call_count"] for item in client.outcomes) == 2
    rejected = client.outcomes[-1]
    assert rejected.reason_code == "mcp_program_pin_mismatch" and not rejected.call_started
    assert rejected.receipt["call_count"] == 0 and rejected.receipt["call_started"] is False
    assert rejected.receipt["transport"]["opened"] is False and rejected.receipt["transport"]["process_id"] is None
    receipt = blocked.output["mcp_receipt"]
    assert receipt["status"] == "failed" and receipt["effect_status"] == "not_committed"
    assert receipt["mcp_receipt"] == rejected.receipt
    assert receipt["operation_id"] == mcp_operation_id(str(blocked.execution_id), target.binding_hash)
    operation = owner.workspace_root / receipt["operation_id"]
    assert json.loads((operation / "receipt.json").read_bytes()) == receipt
    assert not (operation / "admission.json").exists()
    assert set(owner.workspace_root.glob("mcpop_*/admission.json")) == admissions_before
    assert (target.connection.cwd / "calls.log").read_bytes() == calls_before and len(runner.commands) == 1
    assert _journal_invocation(graph, first.output["protocol_invocation_id"]) == cold_journal


@pytest.mark.parametrize("graph", [{"material_capture": True}], indirect=True)
def test_first_mcp_node_discovery_rejects_actual_schema_mismatch_without_business_call(graph, tmp_path):
    owner, client = make_owner(tmp_path / "mismatch-server")
    _install_mcp(graph, owner)
    definition, materials = _materials()
    definition["input_schema"] = {**definition["input_schema"], "properties": {
        **definition["input_schema"]["properties"], "optional_added": {"type": "string"}}}
    draft = graph.call("beichen_tools_create_package", {"definition": definition, "text_materials": _texts(materials),
        "required_paths": sorted(materials)}).output
    prepared = graph.call("beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]}).output
    body = _ability(prepared, definition, "synthetic.first_mcp_schema_mismatch")
    created = graph.call("beichen_sequence_create_protocol", {"definition": body}).output
    graph.call("beichen_sequence_register_protocol", {"candidate_id": created["candidate_id"]})
    graph.describe(body["protocol_id"], "ability_protocol")
    assert not client.outcomes and not owner.workspace_root.exists()
    failed = _invoke(graph, "beichen_sequence_run_protocol", {"protocol_id": body["protocol_id"], "input": {"value": 41}})
    assert failed.status == ToolExecutionStatus.UNCERTAIN and failed.error_code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
    assert set(failed.output) == {"protocol_result"}
    protocol_result = failed.output["protocol_result"]
    assert protocol_result["status"] == "uncertain" and protocol_result["reason_code"] == "mcp_tool_schema_pin_mismatch"
    assert "output" not in protocol_result
    assert len(client.outcomes) == 1 and not client.outcomes[0].call_started
    assert client.outcomes[0].reason_code == "mcp_tool_schema_pin_mismatch"
    assert client.outcomes[0].receipt["call_count"] == 0 and client.outcomes[0].receipt["call_started"] is False
    assert_closed(client.outcomes[0].receipt)
    journal = _journal_invocation(graph, protocol_result["protocol_invocation_id"])
    assert journal["status"] == "uncertain" and journal["parent_operation_id"] == str(failed.execution_id)
    assert [item["status"] for item in journal["nodes"]] == ["admitted", "child_started", "child_uncertain", "uncertain"]
    assert all(item["node_id"] == "material" for item in journal["nodes"])
    started, uncertain = journal["nodes"][1]["receipt"], journal["nodes"][2]["receipt"]
    assert started["material_execution_ref"] == prepared["material_ref"]
    assert started["operation_id"] == mcp_operation_id(str(failed.execution_id), protocol_result["protocol_invocation_id"],
        "material", "1", "material_admission", prepared["material_ref"]["binding_hash"])
    assert uncertain["operation_id"] == started["operation_id"] and uncertain["status"] == "not_admitted"
    assert uncertain["mcp_receipt"] == client.outcomes[0].receipt
    markers = list(owner.workspace_root.glob("admissions/*/attempt_*_started.json"))
    receipts = list(owner.workspace_root.glob("admissions/*/attempt_*_receipt.json"))
    assert len(markers) == len(receipts) == 1
    marker = json.loads(markers[0].read_bytes())
    assert marker["operation_id"] == started["operation_id"] and marker["pin"] == started["pin"]
    assert marker["status"] == "connection_pending"
    assert json.loads(receipts[0].read_bytes()) == uncertain
    assert not list(owner.workspace_root.glob("admissions/*/calls.log"))
    assert not list(owner.workspace_root.glob("admissions/*/admission_receipt.json"))


def test_frozen_selection_rejects_a_generic_python_executable_as_fixed_worker(tmp_path, monkeypatch):
    owner, _ = make_owner(tmp_path)
    definition, materials = _materials()
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    target = candidate_target(owner, ToolPackageDefinition.model_validate(definition),
                              {path: text.encode("utf-8") for path, text in materials.items()})
    assert target.connection.command[:2] == (sys.executable, MCP_WORKER_SWITCH)
    from .test_managed_mcp_runtime import context

    with pytest.raises(McpSessionBlocked, match="mcp_server_runtime_preflight_unavailable"):
        owner.server_runtime.assert_available(target.connection, replace(context(tmp_path), current_execution_id="exec_preflight"))
    assert not owner.workspace_root.exists()


def test_fixed_profile_rejects_uncarried_external_import_before_owned_source(tmp_path):
    owner, client = make_owner(tmp_path)
    definition, materials = _materials()
    materials["materials/serverkit/backend.py"] += "\nimport external_not_carried\n"
    with pytest.raises(ValueError, match="not carried by the declared installed runtime profile"):
        candidate_target(owner, ToolPackageDefinition.model_validate(definition),
                         {path: text.encode("utf-8") for path, text in materials.items()})
    assert not owner.workspace_root.exists() and not client.outcomes


def test_sidecar_branch_and_metadata_dependency_closure_are_explicit(monkeypatch):
    root = Path(__file__).resolve().parents[2]
    records = []
    hooks = types.ModuleType("PyInstaller.utils.hooks")
    hooks.collect_all = lambda name, **kwargs: (records.append(("all", name)) or ([], [], [name]))
    hooks.collect_data_files = lambda name: []
    hooks.collect_submodules = lambda name, **kwargs: [name]
    hooks.is_module_or_submodule = lambda name, module: name == module or name.startswith(module + ".")
    hooks.copy_metadata = lambda name, **kwargs: (records.append(("metadata", name, kwargs)) or [])
    monkeypatch.setitem(sys.modules, "PyInstaller", types.ModuleType("PyInstaller"))
    monkeypatch.setitem(sys.modules, "PyInstaller.utils", types.ModuleType("PyInstaller.utils"))
    monkeypatch.setitem(sys.modules, "PyInstaller.utils.hooks", hooks)
    build_records = []
    fake_build = lambda *args, **kwargs: (build_records.append(kwargs) or types.SimpleNamespace(
        pure=[], scripts=[], binaries=[], datas=[]))
    runpy.run_path(str(root / "tools/sidecar/beichen-sidecar.spec"), init_globals={
        "SPECPATH": str(root / "tools/sidecar"), "Analysis": fake_build, "PYZ": fake_build,
        "EXE": fake_build, "COLLECT": fake_build})
    assert ("metadata", "mcp", {"recursive": True}) in records
    assert all(("all", name) in records for name in ("mcp", "mcp_types", "httpx2", "httpcore2", "truststore"))
    assert "core.beichen_hub.sequence_protocol.managed_mcp_server_worker" in build_records[0]["hiddenimports"]
    assert set(MCP_SERVER_IMPORTS) <= set(build_records[0]["hiddenimports"])
    lock = (root / "tools/sidecar/requirements-sidecar-build.lock").read_text(encoding="utf-8")
    assert all(f"{name}=={version}" in lock for name, version in MCP_RUNTIME_DISTRIBUTIONS.items())
    assert "httpcore2==2.13.1" in lock and "truststore==0.10.4" in lock
    entry = runpy.run_path(str(root / "tools/sidecar/beichen-sidecar-entry.py"))
    worker = types.ModuleType("core.beichen_hub.sequence_protocol.managed_mcp_server_worker")
    seen = []
    worker.main = lambda args: (seen.append(args) or 37)
    monkeypatch.setitem(sys.modules, worker.__name__, worker)
    monkeypatch.setattr(sys, "argv", ["beichen-sidecar", MCP_WORKER_SWITCH, "--preflight"])
    assert entry["main"]() == 37 and seen == [["--preflight"]]
