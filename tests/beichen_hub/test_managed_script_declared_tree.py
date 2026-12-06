"""Pinned callable/module closure with actual source workers, not sealed App evidence."""
from __future__ import annotations

import hashlib
import json
from copy import deepcopy
from pathlib import Path

import pytest
from pydantic import ValidationError

from core.beichen_hub.capabilities.tool_package_contracts import ToolBinding, ToolPackageDefinition
from core.beichen_hub.capabilities.tool_package_storage import load_tool_candidate, save_tool_candidate
from core.beichen_hub.contracts import (
    AttachmentContentPart, ToolExecutionStatus, canonical_json_hash,
)
from core.beichen_hub.sequence_protocol.dispatcher import ProtocolNodeDispatchStatus
from core.beichen_hub.sequence_protocol.managed_script_binding import ManagedScriptMaterial
from core.beichen_hub.sequence_protocol.managed_script_owner import (
    MAX_SCRIPT_RECEIPT_BYTES, SCRIPT_RECEIPT_RESULT_RESERVE_BYTES,
)
from core.beichen_hub.sequence_protocol.managed_script_worker import (
    MAX_SOURCE_BYTES, MAX_SOURCE_FILES, RUNTIME_PROFILE, WORKER_PROTOCOL,
    declared_source_layout, execute_packet, script_execution_pin,
)
from core.beichen_hub.sequence_protocol.package import ProtocolPackageStore
from core.beichen_hub.sequence_protocol.package_archive import read_archive
from core.beichen_hub.sequence_protocol.protocol_pin import ProtocolVersionPin

from .test_managed_script_runtime import VALUE_SCHEMA, context, make_owner
from .test_sequence_owned_async import _body, _node, graph  # noqa: F401
from .test_sequence_public_author_lifecycle import _install_script, _invoke


ENTRY = "from .helpers import bump\nfrom local.helpers import bump as absolute_bump\ndef compute(arguments):\n    return {'value': absolute_bump(arguments['value'])}\n"
TREE = {"materials/local/entry.py": ENTRY,
        "materials/local/helpers.py": "def bump(value):\n    return value + 1\n",
        "materials/docs/not-a-python-module.txt": "\u4fdd\u7559 bytes\r\n"}


def _definition(version="1", *, entry="materials/local/entry.py", callable_name="compute"):
    return {"package_id": "user.tools.declared_tree", "version": version,
        "llm_name": "user_tool_declared_tree", "display_name": "Declared tree SCRIPT",
        "description": "Source-only real declared module behavior.",
        "input_schema": VALUE_SCHEMA, "output_schema": VALUE_SCHEMA,
        "binding": {"kind": "script", "ref_id": "declared_tree", "version": "same_owner_version",
            "material_path": entry, "entrypoint": callable_name, "runtime_profile": RUNTIME_PROFILE}}


def _texts(tree):
    return [{"path": path, "text": text} for path, text in tree.items()]


def _package(tmp_path, tree, *, entry="materials/local/entry.py", callable_name="compute"):
    store = ProtocolPackageStore(tmp_path / "packages")
    definition = ToolPackageDefinition.model_validate(_definition(entry=entry, callable_name=callable_name))
    manifest, path = save_tool_candidate(store, definition,
        materials={name: text.encode("utf-8") for name, text in tree.items()})
    return load_tool_candidate(store, path.name)


def _packet(tree, entry="materials/local/entry.py", callable_name="compute"):
    sources = {path: text.encode("utf-8") for path, text in tree.items() if path.endswith(".py")}
    pin = script_execution_pin(sources, entry, callable_name)
    _, imports = declared_source_layout(sources, entry, callable_name)
    return {"protocol": WORKER_PROTOCOL, "runtime_profile": RUNTIME_PROFILE,
        "ref_id": "declared_tree", "version": "same_owner_version", "material_path": entry,
        "entrypoint": callable_name, "definition_hash": pin["definition_hash"],
        "source_tree_sha256": pin["source_tree_sha256"], "arguments": {"value": 41}, "imports": list(imports),
        "sources": [{"path": path, "source": data.decode("utf-8"), "sha256": hashlib.sha256(data).hexdigest()}
                    for path, data in sorted(sources.items())]}


@pytest.mark.parametrize("tree,entry,expected", [
    (TREE, "materials/local/entry.py", 42),
    ({"materials/project/__init__.py": "OFFSET = 2\n",
      "materials/project/helpers.py": "from . import OFFSET\ndef bump(value): return value + OFFSET\n",
      "materials/project/entry.py": "from .helpers import bump\ndef compute(arguments): return {'value': bump(arguments['value'])}\n"},
     "materials/project/entry.py", 43),
    ({"materials/feature/sub/entry.py": "from ..shared import bump\ndef compute(arguments): return {'value': bump(arguments['value'])}\n",
      "materials/feature/shared.py": "def bump(value): return value + 3\n"},
     "materials/feature/sub/entry.py", 44),
])
def test_real_worker_uses_declared_namespace_package_and_in_root_relative_imports(tmp_path, tree, entry, expected):
    owner, process = make_owner(tmp_path)
    definition, manifest, files = _package(tmp_path, tree, entry=entry)
    resolved = owner.resolve(definition=definition, manifest=manifest, materials=files, context=None)
    assert resolved.execution_admissible, resolved.issues
    assert process.execution_count() == 0
    result = resolved.handler.execute({"value": 41}, context(tmp_path))
    assert result.output == {"value": expected} and process.execution_count() == 1
    receipt = owner.read_operation_receipt(result.effect_receipt.result_ref, expected_hash=result.effect_receipt.result_hash)
    assert receipt["deployment"] == "source_test_only" and receipt["exit_code"] == 0
    assert receipt["pin"]["entrypoint"] == "compute" and receipt["pin"]["material_path"] == entry
    assert receipt["pin"]["pin_semantics"] == "declared_python_tree_callable_v1"
    settings = process.commands[-1][1]
    assert not (settings["cwd"] / "materials").exists()
    assert not (settings["cwd"] / "core").exists()


def test_public_tree_helper_only_v2_then_entry_migration_cas_stale_pin_and_complete_roundtrip(graph, tmp_path):
    owner, process = make_owner(tmp_path / "worker")
    graph.tools.binding_resolver.script_owner = owner
    draft = graph.call("beichen_tools_create_package", {"definition": _definition(), "text_materials": _texts(TREE)}).output
    assert process.commands == [] and not draft["registered"]
    first = graph.call("beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]}).output
    first_pin = first["owner_binding_pin"]["owner_pin"]
    assert first_pin["definition_hash"] == first["binding"]["definition_hash"]
    assert first_pin["definition_hash"] != first_pin["source_sha256"]
    assert process.commands == []
    registered = graph.call("beichen_tools_register_package", {"candidate_id": first["candidate_id"]}).output
    assert registered["revision"] == 1 and registered["catalog_loaded"]
    graph.describe("user.tools.declared_tree")
    stale_context = graph.context()
    assert graph.call("user_tool_declared_tree", {"value": 41}).output == {"value": 42}
    old_files = load_tool_candidate(graph.tools.store, first["candidate_id"])[2]
    old_binding = ToolBinding.model_validate(first["binding"])
    changed_tree = {**TREE, "materials/local/helpers.py": TREE["materials/local/helpers.py"].replace("+ 1", "+ 2")}
    draft2 = graph.call("beichen_tools_create_package", {"definition": _definition("2"),
        "text_materials": _texts(changed_tree)}).output
    second = graph.call("beichen_tools_prepare_package", {"candidate_id": draft2["candidate_id"]}).output
    second_pin = second["owner_binding_pin"]["owner_pin"]
    assert second_pin["source_sha256"] == first_pin["source_sha256"]
    assert second_pin["source_tree_sha256"] != first_pin["source_tree_sha256"]
    assert second["binding"]["definition_hash"] != old_binding.definition_hash
    assert second["binding"]["version"] == old_binding.version
    missing_cas = _invoke(graph, "beichen_tools_register_package", {"candidate_id": second["candidate_id"]})
    assert missing_cas.status == ToolExecutionStatus.FAILED and process.execution_count() == 1
    updated = graph.call("beichen_tools_register_package", {"candidate_id": second["candidate_id"], "expected_revision": 1}).output
    assert updated["revision"] == 2
    obsolete_binding = graph.tools.resolve_owned_binding(old_binding, graph.context())
    assert not obsolete_binding.execution_admissible
    assert obsolete_binding.issues[0].reason_code == "owned_binding_unresolved"
    stale = _invoke(graph, "user_tool_declared_tree", {"value": 41}, stale_context)
    assert stale.status == ToolExecutionStatus.DENIED and process.execution_count() == 1
    graph.describe("user.tools.declared_tree")
    assert graph.call("user_tool_declared_tree", {"value": 41}).output == {"value": 43}
    migrated_tree = {"materials/reorganized/main.py":
        "from .nested.helpers import bump\ndef evaluate(arguments): return {'value': bump(arguments['value'])}\n",
        "materials/reorganized/nested/helpers.py": "def bump(value): return value + 4\n",
        "materials/docs/not-a-python-module.txt": TREE["materials/docs/not-a-python-module.txt"]}
    draft3 = graph.call("beichen_tools_create_package", {"definition": _definition("3",
        entry="materials/reorganized/main.py", callable_name="evaluate"), "text_materials": _texts(migrated_tree)}).output
    third = graph.call("beichen_tools_prepare_package", {"candidate_id": draft3["candidate_id"]}).output
    final = graph.call("beichen_tools_register_package", {"candidate_id": third["candidate_id"], "expected_revision": 2}).output
    assert final["revision"] == 3 and third["binding"]["ref_id"] == old_binding.ref_id
    assert not graph.tools.resolve_owned_binding(ToolBinding.model_validate(second["binding"]), graph.context()).execution_admissible
    graph.describe("user.tools.declared_tree")
    assert graph.call("user_tool_declared_tree", {"value": 41}).output == {"value": 45}
    assert process.execution_count() == 3
    for candidate, expected_files in ((first["candidate_id"], old_files),
        (third["candidate_id"], load_tool_candidate(graph.tools.store, third["candidate_id"])[2])):
        exported = graph.call("beichen_tools_export_package", {"candidate_id": candidate})
        attachment = exported.response_attachments[0]
        archive = Path(attachment.locators[0].value).read_bytes()
        assert read_archive(archive) == expected_files
        attached = graph.event.model_copy(update={"payload": graph.event.payload.model_copy(update={
            "content": [*graph.event.payload.content, AttachmentContentPart(attachment=attachment)]})})
        imported = graph.call("beichen_tools_import_package", {"attachment_id": attachment.attachment_id}, graph.context(attached)).output
        assert imported["candidate_id"] == candidate and not imported["auto_registered"]
        assert load_tool_candidate(graph.tools.store, candidate)[2] == expected_files
    assert process.execution_count() == 3


def test_public_ability_changed_v2_reveals_new_pin_preserves_history_and_rejects_unused_old_grant(graph, tmp_path):
    _, process, authorizations = _install_script(graph, tmp_path / "worker")
    draft = graph.call("beichen_tools_create_package", {
        "definition": _definition(), "text_materials": _texts(TREE)}).output
    prepared = graph.call("beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]}).output
    tool = graph.call("beichen_tools_register_package", {"candidate_id": prepared["candidate_id"]}).output
    graph.describe("user.tools.declared_tree")
    body = _body("synthetic.declared_tree_ability", [_node("script", "script", prepared["binding"],
        {"context_key": "value"}, binding_hash=tool["binding_hash"])])
    body["metadata"]["input_schema"] = body["metadata"]["output_schema"] = VALUE_SCHEMA
    body["nodes"][-1]["metadata"]["argument_bindings"] = {
        "value": {"node_output": {"node_id": "script", "path": ["value"]}}}
    first = graph.call("beichen_sequence_create_protocol", {"definition": body}).output
    graph.call("beichen_sequence_validate_protocol", {"candidate_id": first["candidate_id"]})
    registered = graph.call("beichen_sequence_register_protocol", {"candidate_id": first["candidate_id"]}).output
    assert registered["revision"] == 1 and registered["catalog_loaded"]
    old_pin = ProtocolVersionPin.model_validate(graph.call("beichen_sequence_inspect_protocol", {
        "protocol_id": body["protocol_id"]}).output["content_pin"])
    old_description = graph.describe(body["protocol_id"], "ability_protocol")
    assert old_description["definition"]["content_pin"] == old_pin.model_dump(mode="json")
    unused_old_context = graph.context()
    unused_old_grant = unused_old_context.invocation_grants["beichen_sequence_run_protocol"]
    assert unused_old_grant.used_count == 0
    first_run = graph.call("beichen_sequence_run_protocol", {
        "protocol_id": body["protocol_id"], "input": {"value": 41}})
    assert first_run.output["output"] == {"value": 42} and process.execution_count() == 1
    old_export = graph.call("beichen_sequence_export_package", {
        "kind": "protocol", "id": body["protocol_id"], "version": "1"}).output
    old_archive = graph.packages.artifact_path(old_export["artifact_id"]).read_bytes()

    changed = deepcopy(body)
    changed["version"] = "2"
    changed["nodes"][0]["metadata"]["argument_bindings"]["value"] = {"literal": 7}
    changed["nodes"][-1]["metadata"]["argument_bindings"]["value"] = {"literal": 99}
    second = graph.call("beichen_sequence_create_protocol", {"definition": changed}).output
    graph.call("beichen_sequence_validate_protocol", {"candidate_id": second["candidate_id"]})
    denied = _invoke(graph, "beichen_sequence_register_protocol", {"candidate_id": second["candidate_id"]})
    assert denied.status == ToolExecutionStatus.FAILED and process.execution_count() == 1
    updated = graph.call("beichen_sequence_register_protocol", {
        "candidate_id": second["candidate_id"], "expected_revision": 1}).output
    assert updated["revision"] == 2 and updated["catalog_loaded"]
    new_pin = ProtocolVersionPin.model_validate(graph.call("beichen_sequence_inspect_protocol", {
        "protocol_id": body["protocol_id"]}).output["content_pin"])
    assert new_pin.ref_id == old_pin.ref_id and new_pin.version == "2"
    assert new_pin.definition_hash != old_pin.definition_hash
    assert graph.protocols.read_accepted(old_pin).version == "1"
    new_description = graph.describe(body["protocol_id"], "ability_protocol")
    assert new_description["definition"]["content_pin"] == new_pin.model_dump(mode="json")
    second_run = graph.call("beichen_sequence_run_protocol", {
        "protocol_id": body["protocol_id"], "input": {"value": 41}})
    assert second_run.output["protocol_version"] == "2" and second_run.output["output"] == {"value": 99}
    journal = graph.sequence.invocation_journal.read(second_run.output["protocol_invocation_id"])
    child = next(item["receipt"] for item in json.loads(journal["node_receipts_json"])
                 if item["status"] == "child_completed")
    assert child["exit_code"] == 0 and child["deployment"] == "source_test_only"
    assert child["result_hash"] == canonical_json_hash({"value": 8})
    assert child["pin"]["definition_hash"] == prepared["binding"]["definition_hash"]
    assert process.execution_count() == 2 and len(authorizations) == 2
    history = graph.call("beichen_sequence_export_package", {
        "kind": "protocol", "id": body["protocol_id"], "version": "1"}).output
    current = graph.call("beichen_sequence_export_package", {
        "kind": "protocol", "id": body["protocol_id"], "version": "2"}).output
    assert graph.packages.artifact_path(history["artifact_id"]).read_bytes() == old_archive
    assert graph.packages.artifact_path(current["artifact_id"]).read_bytes() != old_archive
    still_unused = graph.state.capability_disclosures.lookup_invocation_grant(
        invocation_id=unused_old_context.invocation_id, llm_name="beichen_sequence_run_protocol")
    assert still_unused.grant_id == unused_old_grant.grant_id and still_unused.used_count == 0
    stale = _invoke(graph, "beichen_sequence_run_protocol", {
        "protocol_id": body["protocol_id"], "input": {"value": 41}}, unused_old_context)
    assert stale.status != ToolExecutionStatus.SUCCEEDED, stale.output
    assert process.execution_count() == 2 and len(authorizations) == 2


def test_single_source_run_path_migration_keeps_byte_hash_but_not_old_complete_binding(graph, tmp_path):
    owner, process = make_owner(tmp_path)
    graph.tools.binding_resolver.script_owner = owner
    source = "def run(arguments): return {'value': arguments['value'] + (1 if __name__ == 'entry' else 2)}\n"
    first_draft = graph.call("beichen_tools_create_package", {
        "definition": _definition(entry="materials/entry.py", callable_name="run"), "script_text": source}).output
    first = graph.call("beichen_tools_prepare_package", {"candidate_id": first_draft["candidate_id"]}).output
    graph.call("beichen_tools_register_package", {"candidate_id": first["candidate_id"]})
    graph.describe("user.tools.declared_tree")
    assert graph.call("user_tool_declared_tree", {"value": 41}).output == {"value": 42}
    second_draft = graph.call("beichen_tools_create_package", {
        "definition": _definition("2", entry="materials/reorganized/entry.py", callable_name="run"),
        "script_text": source}).output
    second = graph.call("beichen_tools_prepare_package", {"candidate_id": second_draft["candidate_id"]}).output
    first_pin, second_pin = [item["owner_binding_pin"]["owner_pin"] for item in (first, second)]
    assert first_pin["pin_semantics"] == second_pin["pin_semantics"] == "single_source_run_sha256_v1"
    assert first_pin["source_sha256"] == second_pin["source_sha256"] == hashlib.sha256(source.encode()).hexdigest()
    assert first["binding"]["definition_hash"] == second["binding"]["definition_hash"]
    assert first["binding"]["version"] == second["binding"]["version"]
    assert first_pin["material_path"] != second_pin["material_path"]
    assert first_pin["source_tree_sha256"] != second_pin["source_tree_sha256"]
    assert first_pin["manifest_hash"] != second_pin["manifest_hash"]
    graph.call("beichen_tools_register_package", {"candidate_id": second["candidate_id"], "expected_revision": 1})
    old = graph.tools.resolve_owned_binding(ToolBinding.model_validate(first["binding"]), graph.context())
    assert not old.execution_admissible and old.issues[0].reason_code == "owned_binding_unresolved"
    graph.describe("user.tools.declared_tree")
    assert graph.call("user_tool_declared_tree", {"value": 41}).output == {"value": 43}
    assert process.execution_count() == 2


def test_script_receipt_budget_reads_and_writes_full_declared_pin_above_old_limit(tmp_path):
    owner, _ = make_owner(tmp_path)
    prefix = "/".join("part" + str(index) + "x" * 84 for index in range(5))
    sources = {f"materials/{prefix}/module_{index:03d}.py": b"VALUE = 1\n"
               for index in range(MAX_SOURCE_FILES)}
    entry = next(iter(sources))
    sources[entry] = b"def run(arguments): return arguments\n"
    declared_source_layout(sources, entry, "run")
    pin = script_execution_pin(sources, entry, "run")
    receipt = {"operation_id": "seqop_" + "1" * 32, "pin": pin,
        "deployment": "source_test_only", "exit_code": 0, "status": "succeeded"}
    data = owner._receipt_bytes(receipt, reserve_bytes=SCRIPT_RECEIPT_RESULT_RESERVE_BYTES)
    assert 64 * 1024 < len(data) < MAX_SCRIPT_RECEIPT_BYTES - SCRIPT_RECEIPT_RESULT_RESERVE_BYTES
    (owner.workspace_root / receipt["operation_id"]).mkdir(parents=True)
    reference, digest = owner._persist_operation_receipt(receipt)
    assert owner.read_operation_receipt(reference, expected_hash=digest) == receipt
    assert digest == hashlib.sha256(data).hexdigest()
    with pytest.raises(ValueError, match="receipt exceeds its byte budget"):
        owner._receipt_bytes({**receipt, "synthetic_observation": "x" * MAX_SCRIPT_RECEIPT_BYTES})


def test_oversized_script_receipt_skeleton_is_rejected_before_process_or_admission(tmp_path):
    owner, process = make_owner(tmp_path)
    definition, manifest, files = _package(tmp_path, TREE)
    material = ManagedScriptMaterial.from_package(definition, manifest, files)
    admissions = []
    result = owner._execute(material, {"value": 41}, context(tmp_path),
        operation_id="seqop_" + "2" * 32, deployment="source_test_only",
        lineage={"synthetic_lineage": "x" * MAX_SCRIPT_RECEIPT_BYTES}, admission=admissions.append)
    assert result.status == ProtocolNodeDispatchStatus.FAILED and result.reason_code == "script_request_invalid"
    assert result.receipt["effect_status"] == "not_started"
    assert not admissions and process.commands == [] and not owner.workspace_root.exists()


def test_passive_text_input_does_not_expand_the_script_executable_source_budget(graph, tmp_path):
    owner, process = make_owner(tmp_path)
    graph.tools.binding_resolver.script_owner = owner
    source = "def run(arguments): return arguments\n#" + "x" * MAX_SOURCE_BYTES
    definition = _definition(entry="materials/entry.py", callable_name="run")
    draft = graph.call("beichen_tools_create_package", {"definition": definition,
        "text_materials": [{"path": "materials/entry.py", "text": source}]}).output
    inspected = graph.call("beichen_tools_inspect_package", {"candidate_id": draft["candidate_id"]}).output
    assert inspected["content_complete"] and inspected["binding_preparation"]["state"] == "blocked"
    denied = _invoke(graph, "beichen_tools_prepare_package", {"candidate_id": draft["candidate_id"]})
    assert denied.status == ToolExecutionStatus.FAILED and process.commands == []
    sources = {f"materials/source_{index}.py": b"VALUE = 1\n" for index in range(MAX_SOURCE_FILES + 1)}
    with pytest.raises(ValueError, match="file or UTF8 byte budget"):
        declared_source_layout(sources, "materials/source_0.py", "run")


@pytest.mark.parametrize("tree,entry,message", [
    ({"materials/json.py": "def compute(arguments): return arguments\n"}, "materials/json.py", "fixed runtime"),
    ({"materials/pkg.py": "VALUE = 1\n", "materials/pkg/entry.py": "def compute(arguments): return arguments\n"},
     "materials/pkg/entry.py", "also contain a package"),
    ({"materials/pkg.py": "VALUE = 1\n", "materials/pkg/__init__.py": "def compute(arguments): return arguments\n"},
     "materials/pkg/__init__.py", "module/package name conflict"),
    ({"materials/entry.py": "from .helpers import bump\ndef compute(arguments): return arguments\n",
      "materials/helpers.py": "VALUE = 1\n"}, "materials/entry.py", "relative import leaves"),
    ({"materials/local/entry.py": "from .missing import bump\ndef compute(arguments): return arguments\n"},
     "materials/local/entry.py", "relative module is undeclared"),
    ({"materials/local/entry.py": "import local.missing\ndef compute(arguments): return arguments\n"},
     "materials/local/entry.py", "local module is undeclared"),
    ({"materials/invalid-name/entry.py": "def compute(arguments): return arguments\n"},
     "materials/invalid-name/entry.py", "not a Python module path"),
])
def test_conflicting_or_undeclared_modules_are_precise_passive_rejections(tmp_path, tree, entry, message):
    owner, process = make_owner(tmp_path)
    definition, manifest, files = _package(tmp_path, tree, entry=entry)
    resolved = owner.resolve(definition=definition, manifest=manifest, materials=files, context=None)
    assert not resolved.execution_admissible and resolved.issues[0].reason_code == "script_material_invalid"
    assert message in resolved.issues[0].message and "materials/" in resolved.issues[0].message
    assert process.commands == []


def test_helper_manifest_hash_drift_and_entrypoint_changes_cannot_reuse_exact_pin(tmp_path):
    definition, manifest, files = _package(tmp_path, TREE)
    original = ManagedScriptMaterial.from_package(definition, manifest, files)
    forged = {**files, "materials/local/helpers.py": b"def bump(value): return value + 999\n"}
    with pytest.raises(ValueError, match="immutable manifest.*helpers.py"):
        ManagedScriptMaterial.from_package(definition, manifest, forged)
    alternative = {"materials/entry.py": "def first(arguments): return arguments\ndef second(arguments): return arguments\n"}
    sources = {path: text.encode() for path, text in alternative.items()}
    first = script_execution_pin(sources, "materials/entry.py", "first")
    second = script_execution_pin(sources, "materials/entry.py", "second")
    assert first["definition_hash"] != second["definition_hash"]
    assert first["source_tree_sha256"] == second["source_tree_sha256"]
    assert original.pin()["source_members"] == script_execution_pin(
        dict(original.sources), original.material_path, original.entrypoint)["source_members"]


@pytest.mark.parametrize("entrypoint", ["async", "class", "run.value", "../run", "1run", "run();", ""])
def test_entrypoint_schema_requires_a_real_callable_identifier(entrypoint):
    with pytest.raises(ValidationError):
        ToolPackageDefinition.model_validate(_definition(callable_name=entrypoint))


@pytest.mark.parametrize("damage", ["member_hash", "tree_hash", "callable_hash", "undeclared_import", "duplicate"])
def test_worker_v2_rejects_forged_tree_packet_before_any_user_code(damage):
    packet = _packet(TREE)
    if damage == "member_hash":
        packet["sources"][0]["sha256"] = "0" * 64
    elif damage == "tree_hash":
        packet["source_tree_sha256"] = "0" * 64
    elif damage == "callable_hash":
        packet["definition_hash"] = "0" * 64
    elif damage == "undeclared_import":
        packet["imports"] = ["os"]
    else:
        packet["sources"].append(packet["sources"][0].copy())
    result, exit_code = execute_packet(packet)
    assert exit_code == 2 and result["reason_code"] == "script_request_invalid"
    assert result["user_code_started"] is False
