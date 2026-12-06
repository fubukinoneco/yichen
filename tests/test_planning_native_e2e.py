"""Pure R5 runner fences and current contracts; no App, model or worker launches."""
from __future__ import annotations

import ast
import copy
import hashlib
import importlib.util
import json
import re
from pathlib import Path
from unittest import mock

import pytest


ROOT = Path(__file__).resolve().parents[1]


def load_source(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


native = load_source("planning_native_r5", ROOT / "tools" / "verify" / "planning-native-e2e.py")
frozen = load_source("frozen_mcp_r5", ROOT / ".validation" / "r5-20261013" / "runtime-preparation" / "frozen-mcp-positive.py")


def json_file(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value), encoding="utf-8")
    return path


@pytest.fixture
def normal_candidate(tmp_path):
    candidate = tmp_path / "build" / native.NORMAL_CANDIDATE
    data = candidate / "data"
    endpoint = json_file(data / "system" / "agent-bridge" / "endpoint.json", {"schema_version": 1, "pid": 41})
    manifest = json_file(candidate / "yichen-release-manifest.json", {
        "distribution": "portable-test-candidate", "package_profile": "test",
        "temporary_auth_bypass_capable": False, "executable": "yichen.exe", "data_directory": "data",
    })
    seed = json_file(tmp_path / ".validation" / "r5-20261013" / "seed" / "identity-seed.json", {
        "schema_version": 1, "auth_mode": "normal", "synthetic_identity": True,
        "person_id": "a" * 64, "data_root": str(data),
    })
    marker = json_file(tmp_path / ".validation" / "r5-20261013" / "runtime-preparation" / "planning-normal-auth-approval.json", {
        "schema_version": 1, "purpose": "planning_native_normal_auth", "user_approved": True,
        "synthetic_identity": True, "person_id": "a" * 64, "data_root": str(data), "seed_receipt": str(seed),
    })
    return {"project": tmp_path, "candidate": candidate, "data": data, "endpoint": endpoint,
            "manifest": manifest, "marker": marker, "seed": seed}


def approval(fixture):
    return native.require_normal_auth_approval(fixture["marker"], fixture["data"], fixture["project"])


def test_current_command_allowlist_equals_native_registry_and_has_no_retired_handler():
    source = (ROOT / "apps" / "yichen-desktop" / "src-tauri" / "src" / "planning" / "mod.rs").read_text(encoding="utf-8")
    operations = source.split("const COMMAND_OPERATIONS: &[&str] = &[", 1)[1].split("];", 1)[0]
    current = set(re.findall(r'"(planning\.[a-z_.]+)"', operations))
    assert native.READ_COMMANDS | native.WRITE_COMMANDS == current
    assert not native.READ_COMMANDS & native.WRITE_COMMANDS
    assert not any("purchase" in command for command in current)
    assert not hasattr(native.Acceptance, "purchases")
    assert "planned" not in native.SNAPSHOT_KEYS["planning.finance.statistics"]
    for command in ("planning.finance.purchases.list", "planning.finance.purchase.create",
                    "planning.finance.purchase.update", "planning.finance.purchase.settle"):
        with pytest.raises(native.ContractFailure, match="planning_native.command_forbidden"):
            native.command_envelope(command, {})


def test_legacy_isolation_is_not_broadened(normal_candidate):
    fixture = normal_candidate
    with pytest.raises(native.ContractFailure, match="planning_native.candidate_path_forbidden"):
        native.require_candidate(fixture["data"], fixture["project"])
    for name in ("yichen-r4-20261011-a01", "yichen-r4-20261012-a02-native-assets", "planning-other"):
        with pytest.raises(native.ContractFailure, match="planning_native.candidate_path_forbidden"):
            native.require_candidate(fixture["project"] / "build" / name / "data", fixture["project"],
                                     authentication_mode="normal-auth", approval=approval(fixture))
    legacy = fixture["project"] / "build" / "planning-still-isolated"
    endpoint = json_file(legacy / "data" / "system" / "agent-bridge" / "endpoint.json", {})
    json_file(legacy / "yichen-release-manifest.json", {"distribution": "portable-test-candidate",
                                                      "temporary_auth_bypass_capable": True})
    (legacy / "LOCAL-TEST.txt").write_text("Synthetic protocol fixture only", encoding="utf-8")
    assert native.require_candidate(legacy / "data", fixture["project"]) == (legacy / "data", endpoint)


def test_normal_manifest_requires_false_bypass_and_seed_bound_marker(normal_candidate):
    fixture = normal_candidate
    approved = approval(fixture)
    assert native.require_candidate(fixture["data"], fixture["project"], authentication_mode="normal-auth",
                                    approval=approved) == (fixture["data"], fixture["endpoint"])
    with pytest.raises(native.ContractFailure, match="planning_native.normal_auth_approval_required"):
        native.require_candidate(fixture["data"], fixture["project"], authentication_mode="normal-auth")
    manifest = json.loads(fixture["manifest"].read_text(encoding="utf-8"))
    for field, value in (("temporary_auth_bypass_capable", True), ("temporary_auth_bypass_capable", None),
                         ("package_profile", "official"), ("data_directory", "other")):
        json_file(fixture["manifest"], {**manifest, field: value})
        with pytest.raises(native.ContractFailure, match="planning_native.candidate_profile_forbidden"):
            native.require_candidate(fixture["data"], fixture["project"], authentication_mode="normal-auth", approval=approved)


def test_sealed_release_manifest_budget_is_separate_from_small_business_json(normal_candidate):
    fixture = normal_candidate
    manifest = json.loads(fixture["manifest"].read_text(encoding="utf-8"))
    manifest["pure_fixture_padding"] = "x" * (native.MAX_JSON_BYTES + 1)
    json_file(fixture["manifest"], manifest)
    with pytest.raises(native.ContractFailure, match="planning_native.json_file_invalid"):
        native.read_json(fixture["manifest"])
    assert native.MAX_RELEASE_MANIFEST_BYTES == 32 * 1024 * 1024
    assert native.require_candidate(fixture["data"], fixture["project"], authentication_mode="normal-auth",
                                    approval=approval(fixture)) == (fixture["data"], fixture["endpoint"])
    executable = fixture["candidate"] / "runtime/beichen-sidecar/beichen-sidecar.exe"
    executable.parent.mkdir(parents=True)
    executable.write_bytes(b"pure path-fence fixture; never executed")
    assert frozen.fence_candidate(fixture["candidate"], fixture["project"]) == executable


@pytest.mark.parametrize("field,value", [("user_approved", False), ("synthetic_identity", False), ("purpose", "other")])
def test_normal_approval_fails_closed(normal_candidate, field, value):
    fixture = normal_candidate
    marker = json.loads(fixture["marker"].read_text(encoding="utf-8"))
    json_file(fixture["marker"], {**marker, field: value})
    with pytest.raises(native.ContractFailure, match="planning_native.normal_auth_approval_invalid"):
        approval(fixture)


@pytest.mark.parametrize("field,value", [("person_id", "b" * 64), ("auth_mode", "bypass"), ("synthetic_identity", False)])
def test_normal_seed_must_match_the_approved_identity(normal_candidate, field, value):
    fixture = normal_candidate
    seed = json.loads(fixture["seed"].read_text(encoding="utf-8"))
    json_file(fixture["seed"], {**seed, field: value})
    with pytest.raises(native.ContractFailure, match="planning_native.normal_auth_seed_mismatch"):
        approval(fixture)


def test_normal_evidence_remains_r5_owned_and_rejects_redirects(normal_candidate):
    fixture = normal_candidate
    assert native.require_evidence_path(fixture["marker"], fixture["project"]) == fixture["marker"]
    for path in (fixture["data"] / "report.json", fixture["project"] / ".validation" / "r4-20261010" / "report.json"):
        with pytest.raises(native.ContractFailure, match="planning_native.evidence_path_forbidden"):
            native.require_evidence_path(path, fixture["project"])
    original = native.is_link
    with mock.patch.object(native, "is_link", side_effect=lambda path: path == fixture["seed"] or original(path)):
        with pytest.raises(native.ContractFailure, match="planning_native.evidence_path_redirected"):
            approval(fixture)


class PublicBridge:
    def __init__(self):
        self.calls = []
        self.identity = {"person_id": "a" * 64, "identity_epoch": 2, "phase": "normal_ready", "worker_mode": "normal"}

    def _read_endpoint(self, _path):
        return {"pid": 41, "port": 1, "token": "f" * 64}

    def _request(self, _endpoint, method, path, body=None):
        self.calls.append((method, path, body))
        if path == native.IDENTITY_PATH:
            return {"ok": True, "data": copy.deepcopy(self.identity)}
        return {"ok": True, "data": {"protocol_version": {"major": 0, "minor": 1},
            "command_id": body["command_id"], "trace": {"trace_id": body["trace"]["trace_id"],
            "span_id": "1" * 16, "parent_span_id": body["trace"]["span_id"]},
            "outcome": {"status": "succeeded", "data": {"receipt": None}}}}


def test_native_identity_checks_real_public_fields_pid_and_mutation_boundary():
    bridge = PublicBridge()
    client = native.NativeClient(bridge, Path("unused-endpoint.json"), [])
    bound = {"person_id": "a" * 64}
    with pytest.raises(native.ContractFailure, match="planning_native.endpoint_pid_mismatch"):
        client.bind_normal_identity(bound, {"pid": 42})
    assert bridge.calls == []
    assert client.bind_normal_identity(bound, {"pid": 41}) == bridge.identity
    client.call("planning.task.create", {"title": "Synthetic"})
    assert [entry[:2] for entry in bridge.calls] == [
        ("GET", native.IDENTITY_PATH), ("GET", native.IDENTITY_PATH), ("POST", native.COMMAND_PATH)]
    bridge.identity["person_id"] = "b" * 64
    with pytest.raises(native.ContractFailure, match="planning_native.normal_auth_native_identity_mismatch"):
        client.call("planning.task.create", {"title": "Must not submit"})
    assert len([entry for entry in bridge.calls if entry[0] == "POST"]) == 1
    assert "f" * 64 not in json.dumps(client.requests)


def test_task_updates_preserve_required_body_and_full_tree_snapshot():
    task = {"item_id": "new_task", "revision": 3, "title": "Title", "body": "Full task body",
            "notes": "Notes", "parent_task_id": None, "task_date": None}
    acceptance = native.Acceptance(None, Path("unused.json"), {}, {"assertions": []})
    with mock.patch.object(acceptance, "item_write", return_value=task) as write:
        acceptance.task_update(task, "task.test_update", title="Edited")
    payload = write.call_args.args[1]
    assert payload["body"] == task["body"] and payload["notes"] == task["notes"]
    assert payload["parent_task_id"] is None and payload["task_date"] is None
    assert native.SNAPSHOT_KEYS["planning.task.tree.get"] == {"root_task_id", "items", "task_progress"}
    tree = ast.parse((ROOT / "tools" / "verify" / "planning-native-e2e.py").read_text(encoding="utf-8"))
    updates = [node for node in ast.walk(tree) if isinstance(node, ast.Call) and node.args
               and isinstance(node.args[0], ast.Constant) and node.args[0].value == "planning.task.update"]
    helper = next(node for node in ast.walk(tree) if isinstance(node, ast.FunctionDef) and node.name == "task_update")
    helper_updates = [node for node in ast.walk(helper) if node in updates]
    assert len(helper_updates) == 1
    helper_payload = helper_updates[0].args[1]
    assert isinstance(helper_payload, ast.Dict)
    expanded = [value for key, value in zip(helper_payload.keys, helper_payload.values) if key is None]
    # The runtime capture above proves this exact helper's **payload carries body.
    assert len(expanded) == 1 and isinstance(expanded[0], ast.Name) and expanded[0].id == "payload"
    direct_updates = [node for node in updates if node is not helper_updates[0]]
    assert direct_updates
    assert all(len(node.args) > 1 and isinstance(node.args[1], ast.Dict)
               and "body" in [key.value for key in node.args[1].keys if isinstance(key, ast.Constant)]
               for node in direct_updates)


def test_frozen_material_packet_uses_owned_nested_closure_and_production_manifest(tmp_path):
    from core.beichen_hub.sequence_protocol.managed_mcp_admission import MCP_CONFIG_PATH, candidate_configuration
    from core.beichen_hub.sequence_protocol.managed_mcp_server_worker import MCP_SERVER_MANIFEST, MCP_WORKER_SWITCH
    from core.beichen_hub.sequence_protocol.managed_script_worker import declared_source_layout

    source, _, output_schema = frozen.synthetic_source()
    files = frozen.owned_materials(tmp_path / "beichen-sidecar.exe", "a" * 64, source, output_schema)
    configuration = candidate_configuration(files[MCP_CONFIG_PATH])
    assert configuration.configuration_version == 1
    assert configuration.arguments[:2] == [MCP_WORKER_SWITCH, "--manifest"]
    assert configuration.arguments[2].material_path == "materials/" + MCP_SERVER_MANIFEST
    packet = json.loads(files["materials/" + MCP_SERVER_MANIFEST])
    assert set(packet) == {"protocol", "runtime_profile", "server_name", "server_version", "material_path", "factory", "members"}
    declared = {}
    for member in packet["members"]:
        carried = files["materials/" + member["path"]]
        assert hashlib.sha256(carried).hexdigest() == member["sha256"]
        declared[member["path"]] = carried
    layout, imports = declared_source_layout(declared, packet["material_path"], packet["factory"])
    assert "factory" in layout and "serverkit.backend" in layout and "mcp.server" in imports


def test_frozen_output_and_context_are_strictly_synthetic(tmp_path):
    allowed = tmp_path / ".validation" / "r5-20261013" / "runtime-preparation" / "frozen-mcp-a01"
    assert frozen.fence_output(allowed, tmp_path) == allowed
    for path in (tmp_path / "build" / "frozen-mcp-a01", allowed / "nested", tmp_path / ".validation" / "r4" / "frozen-mcp-a01"):
        with pytest.raises(frozen.RunnerFailure, match="frozen_mcp.output_path_forbidden"):
            frozen.fence_output(path, tmp_path)
    allowed.mkdir(parents=True)
    with pytest.raises(frozen.RunnerFailure, match="frozen_mcp.output_already_exists_no_replay"):
        frozen.fence_output(allowed, tmp_path)
    context = frozen.synthetic_context("a" * 32)
    assert context.source.adapter == "synthetic_frozen_mcp_harness"
    assert context.logical_work_thread is None and context.governance_caller_binding is None
    assert not context.automatic_confirmation_approved and context.current_execution_id == "exec_" + "a" * 32


def test_frozen_sdk_receipt_requires_initialize_list_single_call_and_owned_exit():
    receipt = {"sdk_version": "2.3.0", "initialization_observed": True, "listed_tool_count": 1,
        "call_count": 1, "call_started": True, "automatic_replay": False,
        "transport": {"opened": True, "closed": True, "process_exit_verified": True, "process_id": 41, "exit_code": 0}}
    frozen.require_sdk_receipt(receipt, 1)
    for key, value in (("initialization_observed", False), ("listed_tool_count", 0), ("call_count", 2), ("automatic_replay", True)):
        with pytest.raises(frozen.RunnerFailure, match="frozen_mcp.sdk_initialize_list_call_unconfirmed"):
            frozen.require_sdk_receipt({**receipt, key: value}, 1)
    with pytest.raises(frozen.RunnerFailure, match="frozen_mcp.owned_process_exit_unconfirmed"):
        frozen.require_sdk_receipt({**receipt, "transport": {**receipt["transport"], "process_exit_verified": False}}, 1)
