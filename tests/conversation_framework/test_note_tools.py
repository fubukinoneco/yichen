from __future__ import annotations

from base64 import b64decode
from hashlib import sha256
import json
from pathlib import Path
from types import SimpleNamespace
import xml.etree.ElementTree as ET
from zipfile import ZipFile

import pytest

from core.shared.note_ooxml import NS, q
from core.shared.note_skill_documents import NoteToolError, prepare_note_result, validate_note_arguments
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired
from core.yichen_llm_workbench.v2.contracts import ToolAttemptState
from tests.yichen_llm_workbench.test_conversation_engineering import REFS, _approve, _physical, native, start


PNG = b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a7ioAAAAASUVORK5CYII=")


def sample_notes():
    def run(value, **style):
        return {"text": value, **style}

    return {"title": "版本比较", "blocks": [
        {"kind": "heading", "level": 2, "runs": [run("定义与判定", style="topic")]},
        {"kind": "paragraph", "label": "definition", "runs": [run("严格  定义", style="exact")]},
        {"kind": "paragraph", "label": "example", "runs": [run("cm"), run("2", script="superscript"), run(" → m")]},
        {"kind": "paragraph", "label": "confusable", "runs": [run("不能", style="judgment")]},
        {"kind": "list", "items": [{"marker": "Ⅲ.", "indent": 1, "runs": [run("顺序保留")]}]},
        {"kind": "table", "header_rows": 1, "column_weights": [1, 2, 3], "rows": [
            [{"runs": [run("版本")], "colspan": 2}, {"runs": [run("区别")]}],
            [{"runs": [run("甲")], "rowspan": 2}, {"runs": []}, {"runs": [run("严格对照")]}],
            [{"runs": [run("乙")]}, {"runs": []}],
        ]},
    ]}


def _word_tree(path):
    with ZipFile(path) as archive:
        assert archive.testzip() is None
        assert set(archive.namelist()) == {"[Content_Types].xml", "_rels/.rels", "word/document.xml",
                                          "word/_rels/document.xml.rels"}
        return ET.fromstring(archive.read("word/document.xml"))


def test_argument_observation_separates_note_calls_and_omits_unknown_keys():
    from core.conversation_framework.engineering_tools import ENGINEERING_TOOLS
    from core.yichen_llm_workbench.v2.agent_runtime.argument_diagnostics import ArgumentChecks, schema_issue

    ref = REFS["notes_export"]
    descriptor = SimpleNamespace(input_schema=ENGINEERING_TOOLS[ref].schema)
    body = sample_notes()
    missing = schema_issue(descriptor, body)
    assert missing == ("output_path", "required")
    body.update(output_path="private.docx", blocks=[{"kind": "table", "rows": "private structure"}])
    nested = schema_issue(descriptor, body)
    assert nested == ("rows", "array")
    checks = ArgumentChecks()
    checks.observe(ref, step=0, issue=missing)
    checks.observe(ref, step=1, issue=nested)
    checks.observe(REFS["notes_read_page"], step=2)
    checks.observe(ref, step=3)
    checks.observe("external-private-name", step=4, issue=schema_issue(descriptor, {"private-key": "private"}))
    result = checks.summary()["argument_checks"]
    assert result["counts"]["notes_export"] == [1, 1, 0, 1]
    assert result["counts"]["notes_page"] == [1, 0, 0, 0]
    assert "private" not in json.dumps(result)


def test_real_docx_and_editable_native_note_keep_table_cells_and_semantic_styles(tmp_path):
    docx = tmp_path / "study.docx"
    arguments = sample_notes()
    validate_note_arguments("export", arguments)
    receipt = prepare_note_result("export", arguments, target=docx)
    assert receipt["format"] == "docx" and receipt["edition"] == "final_notes"
    assert receipt["layout_notes"] == ["list_numbering_preserved_as_fixed_labels"]
    xml = _word_tree(docx)
    table = xml.find(".//w:tbl", NS)
    assert table.find("w:tr/w:trPr/w:tblHeader", NS) is not None
    header, second, third = table.findall("w:tr", NS)
    assert header.find("w:tc/w:tcPr/w:gridSpan", NS).get(q("w", "val")) == "2"
    assert ([cell.findtext("w:p/w:r/w:t", default="", namespaces=NS) for cell in second.findall("w:tc", NS)]
            == ["甲", "", "严格对照"])
    assert third.find("w:tc/w:tcPr/w:vMerge", NS).get(q("w", "val")) == "continue"
    assert third.findall("w:tc", NS)[-1].find("w:p", NS) is not None
    assert {item.get(q("w", "val")) for item in xml.findall(".//w:color", NS)} >= {
        "222222", "205493", "0E5755", "296338", "AD2925"}
    assert xml.find(".//w:u", NS).get(q("w", "val")) == "single"
    assert xml.find(".//w:vertAlign", NS).get(q("w", "val")) == "superscript"
    body = [node.text for node in xml.findall(".//w:t", NS)]
    assert {"定义：", "例证：", "易混：", "严格  定义", "Ⅲ. ", " → m"} <= set(body)
    assert not any(node.get(q("w", "fill")) == "FFEB70" for node in xml.findall(".//w:shd", NS))

    native_note = tmp_path / "study.ycnote"
    receipt = prepare_note_result("export", {**arguments, "format": "ycnote"}, target=native_note)
    assert receipt["format"] == "ycnote" and receipt["edition"] == "final_notes"
    note = json.loads(native_note.read_bytes())
    assert (note["format"], note["version"], note["documentVersion"]) == ("yichen-notebook", 1, 1)
    nodes = note["document"]["content"]["main"]
    assert [node["level"] for node in nodes if node.get("type") == "title"] == ["first", "second"]
    assert {"#0E5755", "#296338", "#AD2925", "#222222"} <= {node.get("color") for node in nodes}
    assert any(node.get("value") == "严格  定义" and node["underline"] for node in nodes)
    assert any(node.get("type") == "superscript" for node in nodes)
    grid, = [node for node in nodes if node.get("type") == "table"]
    first, second, third = grid["trList"]
    assert first["tdList"][0]["colspan"] == 2 and first["pagingRepeat"]
    assert second["tdList"][0]["rowspan"] == 2
    assert second["tdList"][1]["value"] == third["tdList"][1]["value"] == [{"value": ""}]


@pytest.mark.parametrize("fmt", ["docx", "ycnote"])
def test_review_is_its_own_edition_and_false_fidelity_is_rejected(tmp_path, fmt):
    destination = tmp_path / f"review.{fmt}"
    arguments = {"title": "待复核", "format": fmt,
                 "review_items": [{"kind": "conflict", "location": "表一行二", "text": "与前页的单位矛盾"}]}
    validate_note_arguments("export", arguments)
    result = prepare_note_result("export", arguments, target=destination)
    assert result["edition"] == "review_checklist"
    if fmt == "docx":
        xml = _word_tree(destination)
        assert next(node.get(q("w", "fill")) for node in xml.findall(".//w:shd", NS)) == "FFEB70"
    else:
        document = json.loads(destination.read_bytes())["document"]["content"]["main"]
        assert {"value": "矛盾：", "rowMargin": 1.35, "color": "#222222", "bold": True,
                "highlight": "#FFEB70"} in document
    with pytest.raises(NoteToolError, match="note_arguments_invalid"):
        validate_note_arguments("export", {**arguments, "blocks": sample_notes()["blocks"]})
    broken = sample_notes()
    broken["blocks"][-1]["rows"][2].pop()
    with pytest.raises(NoteToolError, match="note_table_shape_invalid"):
        validate_note_arguments("export", broken)


def test_beichen_registered_handler_exports_to_own_workspace_without_clobber(tmp_path):
    from core.beichen_hub.capabilities.engineering.config import EngineeringConfig
    from core.beichen_hub.capabilities.engineering.directory_access import EngineeringDirectoryAccess
    from core.beichen_hub.capabilities.engineering.scope import EngineeringScopeResolver
    from core.beichen_hub.capabilities.notes import NoteCapabilityProvider
    from core.beichen_hub.contracts import ControlMode
    from core.beichen_hub.errors import HubRuntimeError

    def authority(_):
        return {"schema_version": 1, "actor_person_id": "PID_NOTE_FIXTURE", "governance_revision": 1,
                "read_allowed": True, "write_allowed": True, "local_core_approver": True}

    access = EngineeringDirectoryAccess(authority)
    resolver = EngineeringScopeResolver(EngineeringConfig(), project_root=tmp_path, directory_access=access)
    gates = []
    provider = NoteCapabilityProvider(resolver, SimpleNamespace(require_write=lambda *_: None))
    exports = next(item for item in provider.load() if item.definition.capability_id == "beichen.notes.export")
    context = SimpleNamespace(control_mode=ControlMode.WORKSPACE, is_cancelled=lambda: False,
        current_execution_request=object(), current_execution_id=None, begin_effect=lambda: gates.append("publish"))
    result = exports.handler.execute(sample_notes(), context)
    output = Path(result["output_path"])
    assert result["status"] == "exported" and output.parent == resolver.workspace_root
    assert result["sha256"] == sha256(output.read_bytes()).hexdigest()
    assert _word_tree(output).find(".//w:tbl", NS) is not None and gates == ["publish"]
    with pytest.raises(HubRuntimeError, match="fresh output path"):
        exports.handler.execute({**sample_notes(), "output_path": output.name}, context)
    assert gates == ["publish"]


def test_beichen_saved_default_is_local_and_read_back_after_restart(tmp_path):
    from datetime import timedelta
    from core.beichen_hub.capabilities.engineering.config import EngineeringConfig
    from core.beichen_hub.capabilities.engineering.directory_access import EngineeringDirectoryAccess
    from core.beichen_hub.capabilities.engineering.scope import EngineeringScopeResolver
    from core.beichen_hub.capabilities.notes import NoteCapabilityProvider
    from core.beichen_hub.connectors.native import NativeInteractionConnector
    from core.beichen_hub.contracts import (
        CapabilityPolicyOutcome, ControlMode, InteractionDecision, InteractionKind, utc_now,
    )
    from core.beichen_hub.contracts.capability import canonical_json_hash
    from core.beichen_hub.contracts.common import new_run_id, new_tool_call_id, new_wait_id
    from core.beichen_hub.errors import HubRuntimeError

    identity = "PID_NOTE_FIXTURE"
    access = EngineeringDirectoryAccess(lambda _: {"schema_version": 1, "actor_person_id": identity,
        "governance_revision": 1, "read_allowed": True, "write_allowed": True, "local_core_approver": True})
    resolver = EngineeringScopeResolver(EngineeringConfig(), project_root=tmp_path, workspace_root=tmp_path,
                                        directory_access=access)

    def load():
        provider = NoteCapabilityProvider(resolver, SimpleNamespace(require_write=lambda *_: None))
        return {item.definition.capability_id.rsplit(".", 1)[-1]: item for item in provider.load()}

    args = {"format": "ycnote", "expected_revision": 0}
    connector = NativeInteractionConnector()

    def context(session_id, workspace="workspace-a", *, confirmed=False, approved_arguments=args):
        run_id, wait_id = new_run_id(), new_wait_id()
        raw_scope = {"owner_id": identity, "principal_id": "local", "workspace_id": workspace,
                     "desktop_session_id": session_id, "desktop_worker_generation": 1}
        captured = []

        def capture(event):
            captured.append(event)
            return SimpleNamespace(model_dump=lambda **_: {})

        native = dict(channel_id="test", model_id="test", session_id=session_id, workspace_id=workspace,
                      actor_id=identity, trusted_host_scope=raw_scope, event_submitter=capture)
        connector.submit_text(None, text="Note format", **native)
        root = captured.pop()
        invocation = SimpleNamespace(tool_call_id=new_tool_call_id(), arguments_hash=canonical_json_hash(args))
        grant = None
        trigger = root
        if confirmed:
            connector.submit_interaction(None, run_id=run_id, interaction_id=wait_id, text="",
                interaction_kind=InteractionKind.CONFIRMATION, decision=InteractionDecision.ACCEPTED, **native)
            trigger = captured.pop()
            grant = SimpleNamespace(run_id=run_id, interaction_id=wait_id, session_id=session_id,
                arguments_hash=canonical_json_hash(approved_arguments), tool_call_id=invocation.tool_call_id,
                capability_id="beichen.notes.set_default", expires_at=utc_now() + timedelta(seconds=30))
        return SimpleNamespace(root_event=root, trigger_event=trigger, confirmation_grant=grant,
            automatic_confirmation_approved=False, source=root.source, actor=root.actor, session=root.session,
            event_id=root.event_id, run_id=run_id, control_mode=ControlMode.WORKSPACE, is_cancelled=lambda: False,
            current_execution_request=invocation, current_execution_id=None, begin_effect=lambda: None)

    tools = load()
    setter = tools["set_default"]
    assert setter.manual_confirmation_only
    guard = setter.guard.evaluate(SimpleNamespace(arguments=args), setter.definition, context("old"))
    assert guard.outcome is CapabilityPolicyOutcome.REQUIRE_CONFIRMATION
    with pytest.raises(HubRuntimeError) as denied:
        setter.handler.execute(args, context("old"))
    assert denied.value.code == "note_preference_confirmation"
    with pytest.raises(HubRuntimeError) as mismatched:
        setter.handler.execute(args, context("old", confirmed=True, approved_arguments={**args, "format": "docx"}))
    assert mismatched.value.code == "note_preference_confirmation"
    assert setter.handler.execute(args, context("old", confirmed=True))["revision"] == 1
    identity = "PID_OTHER"
    assert load()["get_default"].handler.execute({}, context("new-user"))["format"] == "docx"
    identity = "PID_NOTE_FIXTURE"
    reopened = load()
    assert reopened["get_default"].handler.execute({}, context("new"))["format"] == "ycnote"
    assert reopened["get_default"].handler.execute({}, context("new", "workspace-b"))["format"] == "docx"
    saved = reopened["export"].handler.execute(sample_notes(), context("new"))
    assert Path(saved["output_path"]).parent == tmp_path / "runtime_state" / "beichen_hub" / "workspace"
    assert Path(saved["output_path"]).suffix == ".ycnote"
    named = Path(saved["output_path"]).with_name("named.docx")
    exported = reopened["export"].handler.execute({**sample_notes(), "format": "docx", "output_path": str(named)},
                                                   context("new"))
    assert Path(exported["output_path"]) == named and named.exists()
    with pytest.raises(HubRuntimeError):
        reopened["export"].handler.execute({**sample_notes(), "format": "docx",
            "output_path": str(named.parent.parent / "protected.docx")}, context("new"))
    assert not (named.parent.parent / "protected.docx").exists()

    stored, = named.parent.parent.glob("note-format-*.json")
    original = stored.read_bytes()
    corrupt = b'{"format":"ycnote","format":"docx","revision":1}'
    stored.write_bytes(corrupt)
    with pytest.raises(HubRuntimeError) as error:
        load()["get_default"].handler.execute({}, context("new"))
    assert error.value.code == "note_io_failed"
    update = {"format": "docx", "expected_revision": 1}
    policy = setter.guard.evaluate(SimpleNamespace(arguments=update), setter.definition, context("new"))
    assert policy.outcome is CapabilityPolicyOutcome.DENY and stored.read_bytes() == corrupt
    stored.write_bytes(original)  # Restore the exact cold fixture, not an inferred default.
    assert load()["get_default"].handler.execute({}, context("restored"))["format"] == "ycnote"


def test_workbench_scoped_note_roundtrip_and_cancelled_publication(native, tmp_path, monkeypatch):
    host, _, _, session = native
    project, outside = tmp_path / "notes", tmp_path / "other-files"
    project.mkdir()
    outside.mkdir()
    original = project / "reference.png"
    original.write_bytes(PNG)
    foreign = outside / original.name
    foreign.write_bytes(PNG)
    _, binding = session(project)
    turn = start(binding)
    inspect, convert, export = (REFS["notes_" + name] for name in ("inspect", "convert", "export"))
    assert not binding.authorize("tool", inspect, {"sources": [{"path": str(foreign)}]})
    assert not binding.authorize("tool", export, sample_notes())  # No implicit Workbench output root.
    assert not binding.authorize("tool", export, {**sample_notes(), "output_path": str(outside / "paper.docx")})
    identified = _physical(host, binding, turn, inspect, {"sources": [{"path": original.name}]})
    assert identified.state is ToolAttemptState.SUCCEEDED
    assert identified.payload["supported"] and identified.payload["inputs"][0]["name"] == original.name
    assert sorted(path.name for path in project.iterdir()) == [original.name]
    album_args = {"sources": [{"path": original.name}], "output_path": "album.docx"}
    album = _physical(host, binding, turn, convert, album_args)
    assert album.state is ToolAttemptState.SUCCEEDED and album.payload["page_count"] == 1
    with ZipFile(project / "album.docx") as archive:
        assert archive.read("word/media/page-0001.png") == PNG
    assert not binding.authorize("tool", convert, album_args)
    rendered = _physical(host, binding, turn, export, {**sample_notes(), "output_path": "notes.docx"})
    assert rendered.state is ToolAttemptState.SUCCEEDED and rendered.effect is not None
    assert _word_tree(project / "notes.docx").find(".//w:tbl", NS) is not None
    assert original.read_bytes() == PNG

    from core.conversation_framework import note_tools

    serialize = note_tools.prepare_note_result
    cancelled = False

    def serialize_then_cancel(*args, **kwargs):
        nonlocal cancelled
        result = serialize(*args, **kwargs)
        cancelled = True
        return result

    monkeypatch.setattr(note_tools, "prepare_note_result", serialize_then_cancel)
    result = _physical(host, binding, turn, export, {**sample_notes(), "output_path": "cancelled.docx"},
                       is_cancelled=lambda: cancelled)
    assert not result.executed and not (project / "cancelled.docx").exists()


def test_workbench_requires_persistent_default_confirmation_even_in_full_mode(native, tmp_path):
    host, _, invoke, session = native
    get, set_format, export = (REFS["notes_" + name] for name in ("get_default", "set_default", "export"))
    old_scope, old = session(None)
    turn = start(old)
    assert _physical(host, old, turn, get, {}).payload["format"] == "docx"
    args = {"format": "ycnote", "expected_revision": 0}
    pending = old.authorize("tool", set_format, args)
    assert type(pending) is InteractiveApprovalRequired
    assert _physical(host, old, turn, get, {}).payload["revision"] == 0
    _approve(invoke, old_scope, pending)
    result = _physical(host, old, turn, set_format, args, approve=pending.consume)
    assert result.payload == {"status": "saved", "format": "ycnote", "revision": 1,
                              "scope": "current_host_user_workspace"}
    assert old.authorize("tool", set_format, args) is False  # The approval's old revision cannot be reused.
    project = tmp_path / "second"
    project.mkdir()
    _, opened = session(project)
    new_turn = start(opened)
    assert _physical(host, opened, new_turn, get, {}).payload["format"] == "ycnote"
    result = _physical(host, opened, new_turn, export, {**sample_notes(), "output_path": "default.ycnote"})
    assert result.state is ToolAttemptState.SUCCEEDED and (project / "default.ycnote").is_file()
    explicit = _physical(host, opened, new_turn, export,
                         {**sample_notes(), "format": "docx", "output_path": "one-off.docx"})
    assert explicit.state is ToolAttemptState.SUCCEEDED and (project / "one-off.docx").is_file()
    assert _physical(host, opened, new_turn, get, {}).payload["format"] == "ycnote"
    preference = host._engineering.note_preferences
    assert preference.get(("other-user", "workspace")).format == "docx"
