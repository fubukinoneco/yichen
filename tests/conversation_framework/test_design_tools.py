"""Exercise Design's private owner through Workbench's actual provider assembly."""

import json
from threading import Event
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework.contracts import FrameworkError
from core.conversation_framework.beichen_control import Target
from core.conversation_framework.design_documents import DESIGN_REFS
from core.conversation_framework.local_history import local_history_ref
from core.conversation_framework.session_sidebar import READ_SESSION_SIDEBAR
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from tests.conversation_framework.test_local_history import _MODEL, conversation


_OPS = "conversation.framework.design."
_NAMES = {action: tool_function_name(ref) for ref, action in DESIGN_REFS.items()}
_QUESTION = "Choose the design format before I start."
_FORMATS = ["Chat long form", "Word document", "PowerPoint slides"]
_A = {"title": "First section", "body": "**Source manuscript**"}
_B = {"title": "Second section", "body": "Markdown remains intact."}
_C = {"title": "First slide", "body": "- One takeaway"}
_D = {"title": "Second slide", "body": "- Second takeaway"}


def _target(entry):
    row = entry["session"]
    return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"],
            "owner_epoch": row["owner_epoch"]}


def _tools(wire):
    return {item["function"]["name"]: item["function"] for item in wire.get("tools", ())}


def _tool(wire, action, arguments):
    name = _NAMES.get(action, action)
    assert name in _tools(wire)
    return httpx.Response(200, json={"choices": [{"message": {"content": "", "tool_calls": [
        {"type": "function", "id": "design-" + uuid4().hex,
         "function": {"name": name, "arguments": json.dumps(arguments)}},
    ]}, "finish_reason": "tool_calls"}]})


def _answer(wire, *, text="Fixture final. No document write from plain answer."):
    return httpx.Response(200, json={"choices": [{"message": {"content": text}, "finish_reason": "stop"}]})


def _result(wire, *, effect=False):
    last = wire["messages"][-1]
    assert last["role"] == "tool"
    result = json.loads(last["content"])
    assert result["outcome_known"] and result["executed"] and result["effect"] is effect, result
    return result["result"]


def test_design_prompt_native_autosave_and_revisioned_format_change(conversation):
    c = conversation
    entry = c.native(_OPS + "create", title="Fixture design", mutation_id=uuid4().hex)["entry"]
    exact = _target(entry)
    scope = {key: exact[key] for key in ("project_id", "conversation_id")}
    assert c.native(_OPS + "view", **exact)["file"] is None

    def clarify(wire):
        assert set(_NAMES.values()) <= set(_tools(wire))
        assert tool_function_name(local_history_ref()) in _tools(wire)  # Original Workbench navigation remains available.
        assert "PowerPoint" in wire["messages"][0]["content"] and "yc1" in wire["messages"][0]["content"]
        assert '\n```yc1\n{"type":"media","ref":"原样填入真实 att_ref","side":"left"' in wire["messages"][0]["content"]
        assert "打开网页或粘贴网址不算取得素材" in wire["messages"][0]["content"]
        return _tool(wire, "workbench_ask_user", {"prompt": _QUESTION, "options": _FORMATS})

    c.scripts.append(clarify)
    initial = c.native("llm.interactive.turn.start", **scope, request_id=uuid4().hex, text="Create a design",
                       model_option_ref=_MODEL, question_ui=True)
    state, _ = c.events(scope, initial["turn_id"], "turn.state")
    assert state["state"] == "completed" and state["workbench_question"]["prompt"] == _QUESTION
    assert c.native(_OPS + "view", **exact)["file"] is None

    def prepare_first(wire):
        inspected = _result(wire)
        assert inspected["active_file_id"] is None and inspected["files"] == []
        return _tool(wire, "create_file", {"selection_ref": inspected["selection_ref"], "format": "docx",
                                          "title": "Fixture manuscript", "pages": [_A, _B]})

    first_results = []

    def confirm_first(wire):
        first_results.append(_result(wire, effect=True))
        return _answer(wire, text="A plain answer after the real file has been written.")

    c.scripts.extend([lambda wire: _tool(wire, "inspect", {}), prepare_first, confirm_first])
    turn = c.start(scope, "Write the Word document")
    terminal, events = c.events(scope, turn, "turn.state")
    assert terminal["state"] == "completed" and not any(event["kind"] == "approval.requested" for event in events)
    first = c.native(_OPS + "view", **exact)["file"]
    assert first["pages"] == [_A, _B] and first["file_id"] == first_results[0]["file"]["file_id"]
    assert c.native(_OPS + "view", **exact, known_file_id=first["file_id"], known_revision=first["revision"])["unchanged"]

    second_results = []

    def read_original(wire):
        return _tool(wire, "read_pages", {"file_id": first["file_id"], "expected_revision": first["revision"],
                                         "start_page": 2, "page_count": 1})

    def original_readback(wire):
        assert _result(wire)["pages"] == [_B]
        return _tool(wire, "inspect", {})

    def create_second(wire):
        inspected = _result(wire)
        assert inspected["active_file_id"] == first["file_id"]
        return _tool(wire, "create_file", {"selection_ref": inspected["selection_ref"], "format": "pptx",
                                          "title": "Fixture slides", "pages": [_C]})

    def append_second(wire):
        created = _result(wire, effect=True)
        file = created["file"]
        assert file["file_id"] != first["file_id"] and created["active_file_id"] == first["file_id"]
        return _tool(wire, "write_pages", {"file_id": file["file_id"], "expected_revision": file["revision"],
            "write_token": created["write_token"], "start_page": 2, "delete_count": 0, "pages": [_D]})

    def confirm_second(wire):
        second_results.append(_result(wire, effect=True))
        return _answer(wire)

    c.scripts.extend([read_original, original_readback, create_second, append_second, confirm_second])
    terminal, events = c.events(scope, c.start(scope, "Make slides in a separate file"), "turn.state")
    assert terminal["state"] == "completed" and not any(event["kind"] == "approval.requested" for event in events)
    still_first = c.native(_OPS + "view", **exact)
    assert still_first["file"] == first and len(still_first["entry"]["files"]) == 2
    second = c.native(_OPS + "select", **exact, file_id=second_results[0]["file"]["file_id"])["file"]
    assert second["format"] == "pptx" and second["revision"] == 2 and second["pages"] == [_C, _D]


def test_design_only_at_local_native_design_root(conversation):
    c = conversation
    uid = uuid4().hex
    ordinary = c.native("conversation.framework.session.create", project_id=None, title="Ordinary", mutation_id=uid)["session"]
    entry = c.native(_OPS + "create", title="Separate design", mutation_id=uid)["entry"]
    assert c.native(_OPS + "create", title="Separate design", mutation_id=uid)["entry"] == entry
    design = _target(entry)
    assert design["conversation_id"] != ordinary["session"]["conversation_id"]
    assert [item["session"]["conversation_id"] for item in c.native("conversation.framework.session.list")["sessions"]] == [
        ordinary["session"]["conversation_id"]]
    assert c.native(READ_SESSION_SIDEBAR, pins=[design])["pinned"] == []
    assert c.native(_OPS + "session", **design) == entry["session"]

    def answer(wire):
        assert not set(_NAMES.values()) & set(_tools(wire))
        assert "PowerPoint" not in wire["messages"][0]["content"]
        return _answer(wire)

    c.scripts.append(answer)
    scope = {"project_id": ordinary["project_id"], "conversation_id": ordinary["session"]["conversation_id"]}
    assert c.events(scope, c.start(scope, "Respond normally"), "turn.state")[0]["state"] == "completed"
    host = c.runtime._interactive_framework
    assert all(DESIGN_REFS.keys().isdisjoint(route.capability.allowed_tool_refs)
               for route in c.runtime._host._assembly.composition.route_registry._routes.values())
    source = {"project_id": design["project_id"], "conversation_id": design["conversation_id"]}
    with host.invocation({"owner_person_id": "person-id", "subject_id": "local-user", "workspace_id": "history-workspace",
                          "identity_epoch": "1", "operation": _OPS + "view", "payload": design}):
        assert DESIGN_REFS.keys().isdisjoint(host._visible_refs(host._actor(), tool=True))
        assert set(DESIGN_REFS) <= set(host.issue_binding(**source).tool_refs)
        with pytest.raises(FrameworkError, match="session_denied"):
            host.issue_binding(**source, _control_current=lambda: True)
        with pytest.raises(FrameworkError, match="session_denied"):
            host.beichen_control._target(host._actor(), None, Target(**design), "read", local_owner=True)


def test_design_turn_keeps_its_private_template_and_queued_turn_reads_at_activation(conversation):
    c = conversation
    exact = _target(c.native(_OPS + "create", title="Template timing", mutation_id=uuid4().hex)["entry"])
    scope = {key: exact[key] for key in ("project_id", "conversation_id")}
    initial = c.native(_OPS + "settings.get")["settings"]
    active = initial["active_template_id"]
    next_id = uuid4().hex
    first_marker, next_marker = "Private design template A93.", "Private design template B94."
    templates = [{**initial["templates"][0], "prompt": first_marker},
                 {"id": next_id, "name": "Alternate template", "prompt": next_marker}]
    saved = c.native(_OPS + "settings.save", expected_revision=initial["revision"], active_template_id=active,
                     templates=templates, view=initial["view"])["settings"]

    entered, release = Event(), Event()

    def check(wire, expected, other):
        system, *rest = wire["messages"]
        assert system["role"] == "system" and "PowerPoint" in system["content"]
        assert system["content"].count(expected) == 1 and other not in system["content"]
        assert all(marker not in repr(rest) for marker in (expected, other))

    def first(wire):
        try:
            check(wire, first_marker, next_marker)
        finally:
            entered.set()
        assert release.wait(timeout=15)
        return _tool(wire, "inspect", {})

    def followup(wire):
        check(wire, first_marker, next_marker)
        assert _result(wire)["files"] == []
        return _answer(wire)

    def after_activation(wire):
        check(wire, next_marker, first_marker)
        return _answer(wire)

    c.scripts.extend([first, followup, after_activation])
    started = c.start(scope, "Only inspect this design for now.")
    try:
        assert entered.wait(timeout=15)
        queued = c.native("llm.interactive.turn.queue", **scope, request_id=uuid4().hex,
                          text="Queued before the template switches.", model_option_ref=_MODEL)
        c.native(_OPS + "settings.save", expected_revision=saved["revision"], active_template_id=next_id,
                 templates=templates, view=saved["view"])
    finally:
        release.set()
    for turn_id in (started, queued["turn_id"]):
        terminal, events = c.events(scope, turn_id, "turn.state")
        assert terminal["state"] == "completed"
        assert all(marker not in repr(events) for marker in (first_marker, next_marker))
    assert len(c.wires) == 3

    def ordinary(wire):
        assert all(marker not in repr(wire["messages"]) for marker in (first_marker, next_marker))
        assert not set(_NAMES.values()) & set(_tools(wire))
        return _answer(wire)

    other_scope, _ = c.session("Ordinary template isolation")
    c.scripts.append(ordinary)
    assert c.events(other_scope, c.start(other_scope, "Answer with ordinary guidance."), "turn.state")[0]["state"] == "completed"
