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
from core.beichen_hub.sequence_protocol.managed_mcp_admission import MCP_CONFIG_PATH, _candidate, candidate_target
from core.beichen_hub.sequence_protocol.managed_mcp_client import McpSessionBlocked
from core.beichen_hub.sequence_protocol.managed_mcp_node import ManagedMcpNodePort
from core.beichen_hub.sequence_protocol.managed_mcp_owner import MCP_FAILED, mcp_operation_id
from core.beichen_hub.sequence_protocol.managed_mcp_server_runtime import ManagedMcpServerRuntime
from core.beichen_hub.sequence_protocol.managed_mcp_server_worker import (
    MCP_RUNTIME_DISTRIBUTIONS, MCP_SERVER_IMPORTS, MCP_SERVER_MANIFEST, MCP_SERVER_PROFILE, MCP_WORKER_SWITCH, run_server,
)
from core.beichen_hub.sequence_protocol.package_portable import directory_files
from core.beichen_hub.sequence_protocol.material_execution import read_material, resolve_node_binding
from core.beichen_hub.contracts import ProtocolNodeType, ToolExecutionStatus
from core.beichen_hub.errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError

from .test_managed_mcp_runtime import INPUT_SCHEMA, OUTPUT_SCHEMA, SERVER_PATH, assert_closed, context, make_owner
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


@pytest.mark.skipif(sys.platform != "win32", reason="Win32 child process working-directory limit")
def test_fixed_mcp_registration_and_call_keep_the_deep_windows_owner_directory(graph, tmp_path):
    owner, client = make_owner(tmp_path / ("owner_" + "x" * 128))
    graph.tools.binding_resolver.mcp_owner = owner
    definition, materials = _materials()
    materials["materials/factory.py"] = (
        "from pathlib import Path\nfrom serverkit.backend import SyntheticServer\n\n"
        "def create_server(owner_metadata):\n"
        "    assert Path('materials/serverkit/references/nested/receipt.txt').is_file()\n"
        "    return SyntheticServer()\n"
    )
    draft = graph.call("beichen_tools_create_package", {"definition": definition, "text_materials": _texts(materials),
        "required_paths": sorted(materials)}).output
    prepared = graph.call("beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]}).output
    exact, _, owned = read_material(graph.tools, prepared["material_ref"])
    target = candidate_target(owner, exact, owned)
    assert len(str(target.connection.cwd)) > 260

    arguments = {"candidate_id": prepared["candidate_id"]}
    registered = graph.call("beichen_tools_register_package", arguments).output
    assert registered["catalog_loaded"]
    assert registered["mcp_admission_receipt"]["binding_hash"] == target.binding_hash
    assert len(client.outcomes) == 1 and client.outcomes[0].receipt["call_count"] == 0
    assert_closed(client.outcomes[0].receipt)
    assert not (target.connection.cwd / "calls.log").exists()
    assert _invoke(graph, "beichen_tools_register_package", arguments).status == ToolExecutionStatus.FAILED
    assert len(client.outcomes) == 1

    graph.describe(definition["package_id"])
    called = graph.call(definition["llm_name"], {"value": 41})
    assert called.output["structuredContent"]["value"] == 42
    assert len(client.outcomes) == 2 and client.outcomes[-1].receipt["call_count"] == 1
    assert_closed(client.outcomes[-1].receipt)
    assert (target.connection.cwd / "calls.log").read_bytes() == b"call\n"


def test_fixed_mcp_explicit_registration_recovers_legacy_admission_without_replay(graph, tmp_path):
    worker = tmp_path / "worker.py"
    source = Path(__file__).resolve().parents[2]
    worker_body = (f"import sys\nsys.path.insert(0, {str(source)!r})\n"
                   "from core.beichen_hub.sequence_protocol.managed_mcp_server_worker import main\n"
                   "raise SystemExit(main())\n")
    worker.write_text(worker_body, encoding="utf-8")

    class FixtureRuntime(ManagedMcpServerRuntime):
        def command(self):
            return (sys.executable, "-I", "-B", str(worker))

    revoked = False

    def authorize(_ctx, action):
        assert action == "process.control"
        return "mcp_rediscovery_fixture_revoked" if revoked else None

    owner, client = make_owner(tmp_path, authorizer=authorize)
    owner.server_runtime = FixtureRuntime()
    _install_mcp(graph, owner)
    definition, files = _materials()
    draft = graph.call("beichen_tools_create_package", {"definition": definition, "text_materials": _texts(files),
        "required_paths": sorted(files)}).output
    source_package = graph.call("beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]}).output
    registered = graph.call("beichen_tools_register_package", {"candidate_id": source_package["candidate_id"]}).output
    assert registered["catalog_loaded"] and len(client.outcomes) == 1
    old_def, old_manifest, materials = read_material(graph.tools, source_package["material_ref"])
    old_package = dict(definition=old_def, manifest=old_manifest, materials=materials)
    old_target = candidate_target(owner, old_def, materials)
    owned = old_target.connection.cwd
    assert owned is not None
    exact_old = owned / f"admission_{old_target.binding_hash}_receipt.json"
    legacy = owned / "admission_receipt.json"
    # Model the old writer's filename using genuine discovery and the original attempt pair.
    exact_old.rename(legacy)
    old_evidence = json.loads(legacy.read_bytes())

    def saved_files():
        return {path.relative_to(owned): path.read_bytes() for path in owned.rglob("*") if path.is_file()}

    original = saved_files()
    ctx = context(tmp_path / "isolated-mcp-context")
    assert owner.resolve(**old_package, context=None).execution_admissible
    assert owner.candidate_admission_receipt(definition=old_def, materials=materials) == old_evidence
    assert owner.admit_candidate(**old_package, context=ctx).execution_admissible and len(client.outcomes) == 1
    assert saved_files() == original and not exact_old.exists()

    worker.write_text(worker_body + "# Replacement worker bytes at the identical path.\n", encoding="utf-8")
    assert not owner.resolve(**old_package, context=None).execution_admissible
    replacement = graph.call("beichen_tools_prepare_package", {"candidate_id": source_package["candidate_id"], "version": "2"}).output
    new_def, new_manifest, current_materials = read_material(graph.tools, replacement["material_ref"])
    new_package = dict(definition=new_def, manifest=new_manifest, materials=current_materials)
    new_target = candidate_target(owner, new_def, current_materials)
    assert new_target.connection.cwd == owned and new_target.binding_hash != old_target.binding_hash
    assert new_target.descriptor_pin() == old_target.descriptor_pin()
    assert {path: data for path, data in current_materials.items() if path.startswith("materials/")} == {
        path: data for path, data in materials.items() if path.startswith("materials/")}
    assert not owner.resolve(**new_package, context=None).execution_admissible
    assert not owner.admit_candidate(**new_package, context=ctx).execution_admissible
    assert len(client.outcomes) == 1 and saved_files() == original

    revoked = True
    denial = owner.admit_candidate(**new_package, context=ctx, rediscover_stale_binding=True)
    assert [issue.reason_code for issue in denial.issues] == ["mcp_rediscovery_fixture_revoked"]
    revoked = False
    with pytest.raises(HubRuntimeError) as blocked:
        owner.admit_candidate(**new_package, context=ctx, operation_id=old_evidence["operation_id"], rediscover_stale_binding=True)
    assert blocked.value.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
    assert blocked.value.details["reason_code"] == "mcp_admission_replay_forbidden"
    assert blocked.value.details["mcp_receipt"] == old_evidence

    old_attempt, = owned.glob("attempt_*_receipt.json")
    saved_attempt = old_attempt.read_bytes()
    old_attempt.write_bytes(b"{}")
    assert not owner.admit_candidate(**new_package, context=ctx, rediscover_stale_binding=True).execution_admissible
    old_attempt.write_bytes(saved_attempt)
    exact_new = owned / f"admission_{new_target.binding_hash}_receipt.json"
    exact_new.write_bytes(legacy.read_bytes())
    conflicting = owner.admit_candidate(**new_package, context=ctx, rediscover_stale_binding=True)
    assert not conflicting.execution_admissible and exact_new.read_bytes() == legacy.read_bytes()
    exact_new.unlink()
    assert saved_files() == original and len(client.outcomes) == 1

    refreshed = graph.call("beichen_tools_register_package", {"candidate_id": replacement["candidate_id"],
        "expected_revision": registered["revision"]}).output
    new_evidence = refreshed["mcp_admission_receipt"]
    assert refreshed["catalog_loaded"] and refreshed["revision"] == registered["revision"] + 1
    assert len(client.outcomes) == 2 and not (owned / "calls.log").exists()
    assert new_evidence["binding_hash"] == new_target.binding_hash and json.loads(exact_new.read_bytes()) == new_evidence
    assert new_evidence["mcp_receipt"]["call_count"] == 0 and not client.outcomes[-1].call_started
    assert_closed(new_evidence["mcp_receipt"])
    recovered = saved_files()
    assert {name: recovered[name] for name in original} == original
    restarted, cold_client = make_owner(tmp_path, authorizer=authorize)
    restarted.server_runtime = FixtureRuntime()
    assert restarted.resolve(**new_package, context=None).execution_admissible
    assert restarted.candidate_admission_receipt(definition=new_def, materials=current_materials) == new_evidence
    assert not restarted.resolve(**old_package, context=None).execution_admissible
    with pytest.raises(ValueError):
        restarted.candidate_admission_receipt(definition=old_def, materials=materials)
    assert not cold_client.outcomes and len(client.outcomes) == 2


def test_fixed_mcp_program_rejects_detached_manifest_and_relative_worker_entry(tmp_path):
    owner, client = make_owner(tmp_path)
    definition, materials = _materials()
    target = candidate_target(owner, ToolPackageDefinition.model_validate(definition),
                              {path: text.encode("utf-8") for path, text in materials.items()})
    connection = target.connection
    detached = replace(connection, command=(*connection.command[:-1], str(tmp_path / MCP_SERVER_MANIFEST)))
    with pytest.raises(McpSessionBlocked, match="mcp_server_runtime_pin_mismatch"):
        owner.server_runtime.validate_connection_profile(detached)
    with pytest.raises(ValueError, match="mcp_server_manifest_invalid"):
        run_server(Path(MCP_SERVER_MANIFEST), "0" * 64)
    assert not client.outcomes and not owner.workspace_root.exists()


def test_fixed_mcp_rejects_a_valid_manifest_swapped_after_the_parent_pin_check(tmp_path):
    owner, client = make_owner(tmp_path)
    definition, materials = _materials()
    materials["materials/factory.py"] = (
        "from pathlib import Path\nfrom serverkit.backend import SyntheticServer\n"
        "Path('imported.log').write_bytes(b'imported')\n\n"
        "def create_server(owner_metadata):\n    return SyntheticServer()\n\n"
        "def alternate_factory(owner_metadata):\n    return SyntheticServer()\n"
    )
    target, root, owned = _candidate(owner, ToolPackageDefinition.model_validate(definition),
                                     {path: text.encode("utf-8") for path, text in materials.items()})
    for path, data in owned.items():
        destination = root / path
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(data)

    manifest = root / MCP_SERVER_MANIFEST
    replacement = root / "replacement.json"
    packet = json.loads(owned[MCP_SERVER_MANIFEST])
    packet["factory"] = "alternate_factory"
    replacement_bytes = json.dumps(packet, sort_keys=True, separators=(",", ":")).encode("utf-8")
    replacement.write_bytes(replacement_bytes)

    def swap_after_check():
        replacement.replace(manifest)

    outcome = client.call(target, {"value": 41}, cancellation_check=lambda: False,
                          before_connect=swap_after_check, before_call=lambda: None)

    assert manifest.read_bytes() == replacement_bytes
    assert outcome.reason_code == "mcp_connection_failed"
    assert not outcome.receipt["initialization_observed"] and outcome.receipt["call_count"] == 0
    assert not outcome.call_started and outcome.result is None
    assert outcome.receipt["pin"] == target.public_pin()
    assert outcome.receipt["transport"]["protocol_bytes"] == 0
    assert_closed(outcome.receipt)
    assert not (root / "imported.log").exists() and not (root / "calls.log").exists()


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
    assert not list(owner.workspace_root.glob("admissions/*/admission_*_receipt.json"))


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
    hooks.collect_data_files = lambda name, **kwargs: []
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
