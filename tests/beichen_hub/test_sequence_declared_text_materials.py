"""Public same-run UTF8 author input; no model, injected source attachment or runtime proof."""
from __future__ import annotations

import base64
import json
import sys
from pathlib import Path

import pytest

from core.beichen_hub.capabilities.tool_package_storage import load_tool_candidate
from core.beichen_hub.contracts import (
    AttachmentContentPart, AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType,
    AttachmentReference, ToolExecutionStatus,
)
from core.beichen_hub.sequence_protocol.package_archive import read_archive
from core.beichen_hub.sequence_protocol.package_materials import (
    MAX_TEXT_FILE_BYTES, MAX_TEXT_MATERIALS, MAX_TEXT_TREE_BYTES,
    declared_materials, text_material_input_limits,
)
from core.beichen_hub.sequence_protocol.package_portable import directory_files

from .test_sequence_owned_async import graph  # noqa: F401
from .test_sequence_public_author_lifecycle import _invoke


def _definition(kind):
    binding = {"kind": kind, "ref_id": f"declared_{kind}", "version": "1"}
    if kind == "script":
        binding.update(material_path="materials/entry.py", runtime_profile="python_run_json_v1")
    elif kind == "skill":
        binding["material_path"] = "materials/skill/SKILL.md"
    return {"package_id": f"user.tools.declared_{kind}", "version": "1",
        "llm_name": f"user_tool_declared_{kind}", "display_name": f"Declared {kind}",
        "description": "Passive same-run authored text material.",
        "input_schema": {"type": "object"}, "output_schema": {"type": "object"}, "binding": binding}


def _protocol():
    return {"protocol_id": "synthetic.declared_text_tree", "protocol_name": "Declared text tree",
        "version": "1", "description": "Passive authored portable bytes.", "entry_node": "done",
        "nodes": [{"node_id": "done", "node_type": "output", "title": "Done"}]}


def _texts(files):
    return [{"path": path, "text": text} for path, text in files.items()]


def _candidates(graph):
    root = graph.tools.store.root
    return set(item.name for item in root.iterdir()) if root.exists() else set()


def _attachment(event, data):
    attachment = AttachmentReference(media_type=AttachmentMediaType.FILE, filename="declared.bin",
        size_bytes=len(data), locators=[AttachmentLocator(kind=AttachmentLocatorKind.BASE64,
            value=base64.b64encode(data).decode())])
    return event.model_copy(update={"payload": event.payload.model_copy(update={
        "content": [*event.payload.content, AttachmentContentPart(attachment=attachment)]})}), attachment


def test_same_normal_run_public_create_writes_skill_mcp_and_script_without_source_attachments(graph):
    assert not any(isinstance(part, AttachmentContentPart) for part in graph.event.payload.content)
    original_event = graph.event
    config = {"configuration_version": 1, "transport": "stdio", "connection_id": "declared_mcp",
        "connection_version": "1", "server_name": "Declared", "server_version": "1",
        "tool_name": "bounded", "program": {"path": str(Path(sys.executable))},
        "arguments": [{"material_path": "materials/server.py"}]}
    trees = {
        "skill": {"materials/skill/SKILL.md": "# \u81ea\u5199\u6750\u6599\r\nSee references/nested.md\r\n",
                  "materials/skill/references/nested.md": "Owned instructions\n",
                  "materials/skill/scripts/helper.py": "VALUE = 7\n"},
        "mcp": {"materials/mcp_connection.json": json.dumps(config),
                "materials/server.py": "# Passive source; create must not start this file.\n",
                "materials/docs/server.txt": "Declared MCP notes\n"},
        "script": {"materials/entry.py": "def run(arguments):\n    return arguments\n",
                   "materials/notes.txt": "\u4fdd\u7559 UTF8\r\n"},
    }
    run_ids = set()
    for kind, tree in trees.items():
        created = graph.call("beichen_tools_create_package", {"definition": _definition(kind),
            "text_materials": _texts(tree), "required_paths": list(tree)})
        run_ids.add(created.run_id)
        assert created.output["content_complete"] and not created.output["validation_performed"]
        assert not created.output["registered"] and not created.output["execution_admissible"]
        definition, manifest, files = load_tool_candidate(graph.tools.store, created.output["candidate_id"])
        assert {path: files[path] for path in tree} == {path: text.encode("utf-8") for path, text in tree.items()}
        assert definition.binding.entrypoint == ("run" if kind == "script" else None)
        assert not manifest.runtime_dependencies_verified
        inspected = graph.call("beichen_tools_inspect_package", {"candidate_id": created.output["candidate_id"]}).output
        assert inspected["text_material_input_limits"] == text_material_input_limits()
        exported = graph.call("beichen_tools_export_package", {"candidate_id": created.output["candidate_id"]})
        archive = Path(exported.response_attachments[0].locators[0].value).read_bytes()
        assert read_archive(archive) == files
        attached, attachment = _attachment(graph.event, archive)
        imported = graph.call("beichen_tools_import_package", {"attachment_id": attachment.attachment_id},
            graph.context(attached)).output
        assert imported["candidate_id"] == created.output["candidate_id"] and not imported["auto_registered"]
        assert load_tool_candidate(graph.tools.store, imported["candidate_id"])[2] == files
    assert len(run_ids) == 1 and graph.event == original_event
    assert graph.tools.load() == ()


def test_ability_public_create_uses_same_text_collector_and_original_binary_attachment(graph):
    attached, attachment = _attachment(graph.event, b"\x89PNG\r\n\0owned\xff")
    tree = {"materials/skill/SKILL.md": "# \u81ea\u5199 skill\r\n",
            "materials/skill/references/nested.md": "nested\n", "materials/script/util.py": "VALUE = 7\n"}
    result = graph.call("beichen_sequence_create_package", {"definition": _protocol(),
        "text_materials": _texts(tree), "materials": [{"attachment_id": attachment.attachment_id,
            "destination": "materials/assets/owned.png", "format": "file"}],
        "required_paths": [*tree, "materials/assets/owned.png"]}, graph.context(attached)).output
    assert result["carried_materials_complete"] and not result["execution_allowed"] and not result["registered"]
    files = directory_files(graph.tools.store.root / result["candidate_id"])
    assert {path: files[path] for path in tree} == {path: text.encode("utf-8") for path, text in tree.items()}
    assert files["materials/assets/owned.png"] == b"\x89PNG\r\n\0owned\xff"
    assert graph.call("beichen_sequence_inspect_package", {"candidate_id": result["candidate_id"]}).output[
        "text_material_input_limits"] == text_material_input_limits()
    exported = graph.call("beichen_sequence_export_package", {"kind": "candidate", "id": result["candidate_id"]})
    archive = Path(exported.response_attachments[0].locators[0].value).read_bytes()
    assert read_archive(archive) == files
    import_event, import_attachment = _attachment(graph.event, archive)
    imported = graph.call("beichen_sequence_import_package", {"attachment_id": import_attachment.attachment_id},
        graph.context(import_event)).output
    assert imported["candidate_id"] == result["candidate_id"]
    assert directory_files(graph.tools.store.root / imported["candidate_id"]) == files


@pytest.mark.parametrize("tool", ["beichen_tools_create_package", "beichen_sequence_create_package"])
@pytest.mark.parametrize("texts", [
    [{"path": "../outside.txt", "text": "no"}],
    [{"path": "C:/outside.txt", "text": "no"}],
    [{"path": "materials/../outside.txt", "text": "no"}],
    [{"path": "materials/.env", "text": "no"}],
    [{"path": "materials/a.txt", "text": "one"}, {"path": "materials/a.txt", "text": "one"}],
    [{"path": "materials/a.txt", "text": "one"}, {"path": "materials/A.txt", "text": "two"}],
    [{"path": "materials/a.txt", "text": "one"}, {"path": "materials/a.txt/nested", "text": "two"}],
    [{"path": "materials/credentials.json", "text": "{}"}],
    [{"path": "materials/config.json", "text": '{"api_key":"not-portable"}'}],
])
def test_public_text_invalid_paths_overlap_and_secrets_leave_no_partial_candidate(graph, tool, texts):
    before = _candidates(graph)
    definition = _definition("script") if tool.startswith("beichen_tools") else _protocol()
    outcome = _invoke(graph, tool, {"definition": definition, "text_materials": texts})
    assert outcome.status == ToolExecutionStatus.FAILED
    assert _candidates(graph) == before


def test_public_script_shortcut_and_attachment_collisions_do_not_overwrite(graph):
    before = _candidates(graph)
    same = {"path": "materials/entry.py", "text": "def run(arguments): return arguments\n"}
    outcome = _invoke(graph, "beichen_tools_create_package", {"definition": _definition("script"),
        "script_text": same["text"], "text_materials": [same]})
    assert outcome.status == ToolExecutionStatus.FAILED and _candidates(graph) == before
    attached, attachment = _attachment(graph.event, same["text"].encode())
    arguments = {"definition": _definition("script"), "text_materials": [same],
        "materials": [{"attachment_id": attachment.attachment_id, "destination": same["path"], "format": "file"}]}
    outcome = _invoke(graph, "beichen_tools_create_package", arguments, graph.context(attached))
    assert outcome.status == ToolExecutionStatus.FAILED and _candidates(graph) == before


def test_declared_text_count_and_utf8_not_character_budgets_are_enforced(graph):
    before = _candidates(graph)
    oversized = "\u754c" * (MAX_TEXT_FILE_BYTES // 3 + 1)
    assert len(oversized) < MAX_TEXT_FILE_BYTES and len(oversized.encode()) > MAX_TEXT_FILE_BYTES
    outcome = _invoke(graph, "beichen_tools_create_package", {"definition": _definition("script"),
        "text_materials": [{"path": "materials/large.txt", "text": oversized}]})
    assert outcome.status == ToolExecutionStatus.FAILED and _candidates(graph) == before
    with pytest.raises(ValueError, match="declaration budget"):
        declared_materials(graph.context(), attachments=[], texts=[
            {"path": f"materials/{index}.txt", "text": ""} for index in range(MAX_TEXT_MATERIALS + 1)])
    with pytest.raises(ValueError, match="UTF8.*byte budget"):
        declared_materials(graph.context(), attachments=[], texts=[
            {"path": f"materials/{index}.txt", "text": "x" * MAX_TEXT_FILE_BYTES}
            for index in range(MAX_TEXT_TREE_BYTES // MAX_TEXT_FILE_BYTES + 1)])
    assert _candidates(graph) == before
