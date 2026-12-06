from contextlib import closing
import json
from pathlib import Path
import shutil
import subprocess
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework import project_archive_chats
from core.conversation_framework.native_host import NATIVE_INVOKE, NativeConversationHost
from core.conversation_framework.project_archive import BASE, validate
from core.conversation_framework.project_archive_codec import decode, encode, navigation
from core.conversation_framework.storage import canonical
from core.yichen_llm_workbench.sidecar_protocol import SidecarRequest
from core.yichen_llm_workbench.v2.agent_runtime.contracts import READ_EVENTS
from core.yichen_llm_workbench.v2.conversations.history import ConversationHistory
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime


def _value():
    return {"format": "yichen.project-chat-text.v1", "children": ["Storyboard"], "sessions": [
        {"project": 0, "title": "Empty", "messages": []},
        {"project": 1, "title": "Review", "messages": [
            {"role": "user", "channel": None, "text": "Look at the cover", "turn": 0, "confirmed": False},
            {"role": "assistant", "channel": "final_answer", "text": "Reviewed", "turn": 0, "confirmed": True}]}]}


def _use_legacy_seed(monkeypatch):
    seed = project_archive_chats._seed

    def legacy(rows):
        return tuple((uid, kind, {**p, "final_item_ids": [p["final_item_id"]]}
                      if kind == "turn.state" and "final_item_ids" not in p else p) for uid, kind, p in seed(rows))

    monkeypatch.setattr(project_archive_chats, "_seed", legacy)


@pytest.mark.parametrize("case", ["mismatch", "wrong-turn", "wrong-epoch", "missing-item", "commentary", "incomplete",
                                  "duplicate-item", "duplicate-terminal", "unexpected-field"])
def test_legacy_singleton_does_not_project_ambiguous_history(tmp_path, monkeypatch, case):
    _use_legacy_seed(monkeypatch)
    rows = list(project_archive_chats._seed(_value()["sessions"][1]["messages"]))
    terminal, final = rows[-1][2], rows[1][2]
    if case == "mismatch":
        terminal["final_item_ids"] = [uuid4().hex]
    elif case in {"wrong-turn", "wrong-epoch"}:
        final["turn_id" if case == "wrong-turn" else "turn_epoch"] = uuid4().hex
    elif case == "missing-item":
        rows.pop(1)
    elif case == "commentary":
        final["channel"] = "commentary"
    elif case == "incomplete":
        final.update(text="x" * project_archive_chats._PART_CHARS, complete=False)
    elif case == "duplicate-item":
        rows.insert(2, (uuid4().hex, "item.completed", dict(final)))
    elif case == "duplicate-terminal":
        rows.append((uuid4().hex, "turn.state", dict(terminal)))
    elif case == "unexpected-field":
        terminal["code"] = "unknown"
    history, cid = ConversationHistory(tmp_path / "history"), uuid4().hex
    history.ensure_seeded(cid, history.encode_seed(tuple(rows)))
    first_terminal = len(rows) - (case == "duplicate-terminal")
    page = history.read(cid, after_sequence=first_terminal - 1, limit=1)
    assert project_archive_chats.project_legacy_singletons(history, cid, page) == page.events


@pytest.mark.parametrize("change", [
    {"role": "tool"}, {"tool_ref": "run"}, {"turn": True}, {"channel": "analysis"}, {"confirmed": True}])
def test_chat_archive_rejects_non_text_records(change):
    value = _value()
    value["sessions"][1]["messages"][0].update(change)
    with pytest.raises(FrameworkError):
        validate("chats", canonical(value))


def test_chat_roundtrip_via_original_owner_is_inert(tmp_path, monkeypatch):
    roots = SimpleNamespace(data_root=tmp_path/"data", resource_root=tmp_path/"resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()
    source, output = tmp_path/"source.zip", tmp_path/"export.zip"
    chats = canonical(_value())
    source.write_bytes(encode(navigation("Novel", "Write", 1, False), {"chats.json": chats,
                              "skill.json": canonical({"summary": "Local", "navigation": "Reference"})}))
    with closing(NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (),
                                        gateway=None, enable_plugin_mcp=False)) as host:
        def call(op, **payload):
            frame = {"owner_person_id": "local", "subject_id": "person", "workspace_id": "space",
                     "identity_epoch": "epoch", "operation": BASE+op, "payload": payload}
            with host.invocation(frame):
                return host.dispatch(frame["operation"], payload)

        def native(op, **kw):
            if op == "bind":
                path = tmp_path / uuid4().hex
                path.mkdir()
                return {"path": str(path)}
            return {"open": {"path": str(source)}, "save": {"path": str(output)},
                    "current": {"current": True}, "confirm": {"approved": True}}[op]

        monkeypatch.setattr(host._project_archive, "native", native)

        def install():
            preview = call("preview_import")
            result = call("import", preview_ref=preview["preview_ref"], destination="bind")
            root = host._catalog.state.projects[result["project_id"]]
            child, = (p for p in host._catalog.state.projects.values() if p.parent_project_id == root.project_id)
            assert child.title == "Storyboard" and not child.directory_grants()
            session, = (s for s in host._catalog.state.sessions.values() if s.project_id == child.project_id)
            empty, = (s for s in host._catalog.state.sessions.values() if s.project_id == root.project_id)
            assert not host._history.read(empty.conversation_id).events
            assert session.title == "Review" and session.state == "open" and session.permission_mode == "user_approval"
            assert not session.grants and not session.additional_directories
            agent = host._agents.owner_record(session.agent_uid)
            assert agent.subject_id == "person" and agent.turn_id is None and agent.project_id == child.project_id
            events = host._history.read(session.conversation_id).events
            assert [e["kind"] for e in events] == ["item.completed", "item.completed", "turn.state"]
            assert [e["payload"]["text"] for e in events[:2]] == ["Look at the cover", "Reviewed"]
            assert events[-1]["payload"]["final_item_id"] == events[1]["payload"]["item_id"]
            assert "final_item_ids" not in events[-1]["payload"]
            assert not host._history.unresolved_turns(session.conversation_id)
            return root, session, events

        root, src, before = install()
        # A second project sharing the same owner must not be included.
        source.write_bytes(encode(navigation("Unrelated", "Check isolation", 1, False), {"chats.json": chats}))
        _, other, _ = install()
        assert other.project_id != src.project_id
        for session, kind, payload in (
                (src, "turn.command", {"action": "start", "text": "secret-command"}),
                (src, "approval.requested", {"secret": "do-not-export"}),
                (other, "message", {"role": "user", "message_id": uuid4().hex, "text": "private-unrelated"})):
            count = host._history.read(session.conversation_id).next_sequence
            host._history.append(session.conversation_id, event_id=uuid4().hex, kind=kind, expected_sequence=count,
                                 payload={**payload, "turn_id": uuid4().hex, "turn_epoch": uuid4().hex})
        preview = call("preview_export", project_id=root.project_id, expected_revision=root.revision)
        assert preview["parts"]["chats"]["size_bytes"] == len(chats)
        call("export", preview_ref=preview["preview_ref"], include_chats=True, include_skill=False, include_folders=False)
        assert decode(output.read_bytes(), validate)[1] == {"chats.json": chats}
        source = output
        new, restored, after = install()
        assert new.project_id != root.project_id and restored.project_id != src.project_id
        assert restored.conversation_id != src.conversation_id and restored.agent_uid != src.agent_uid
        for a, b in zip(before, after, strict=True):
            assert a["event_id"] != b["event_id"] and a["payload"]["turn_id"] != b["payload"]["turn_id"]


@pytest.mark.parametrize("shape", ["single-final", "multiple-finals", "legacy-singleton"])
def test_imported_chat_reaches_public_desktop_event_parser(tmp_path, monkeypatch, shape):
    repo = Path(__file__).resolve().parents[2]
    node = shutil.which("node")
    if not node or not (repo / "node_modules" / "esbuild" / "package.json").is_file():
        pytest.skip("desktop contract integration requires Node and the repo's esbuild dependency")

    roots = SimpleNamespace(data_root=tmp_path / "data", resource_root=tmp_path / "resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()
    bound = tmp_path / "bound"
    bound.mkdir()
    source = tmp_path / "source.zip"
    value = _value()
    messages = value["sessions"][1]["messages"]
    if shape == "multiple-finals":
        messages.append({**messages[-1], "text": "Second final"})
    elif shape == "legacy-singleton":
        _use_legacy_seed(monkeypatch)
    source.write_bytes(encode(navigation("Novel", "Write", 1, False), {"chats.json": canonical(value)}))

    with closing(NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (),
                                        gateway=None, enable_plugin_mcp=False)) as host:
        monkeypatch.setattr(host._project_archive, "native", lambda action, **payload: {
            "open": {"path": str(source)}, "bind": {"path": str(bound)},
            "confirm": {"approved": True}, "current": {"current": True},
        }[action])

        # Use the real configuration-only native invoke path, without activating a model runtime.
        runtime = WorkbenchV2SidecarRuntime.__new__(WorkbenchV2SidecarRuntime)
        runtime._interactive_framework = host

        def call(operation, **payload):
            frame = {"owner_person_id": "local", "subject_id": "person", "workspace_id": "space",
                     "identity_epoch": "epoch", "operation": operation, "payload": payload}
            results, failures = [], []
            responder = SimpleNamespace(complete=results.append, fail=failures.append)
            runtime.handle(SidecarRequest(uuid4().hex, NATIVE_INVOKE, {}, frame, 1024 * 1024), responder, None)
            assert not failures, failures
            return results[0]

        preview = call(BASE + "preview_import")
        call(BASE + "import", preview_ref=preview["preview_ref"], destination="bind")
        session, = (row for row in host._catalog.state.sessions.values() if row.title == "Review")
        page = call(READ_EVENTS, project_id=session.project_id, conversation_id=session.conversation_id)

    result = subprocess.run([node, str(repo / "tests" / "conversation_framework" / "project_archive_public_page.mjs")],
                            input=canonical(page), capture_output=True, timeout=15, check=False)
    assert result.returncode == 0, result.stderr.decode("utf-8", errors="replace")
    assert json.loads(result.stdout) == {
        "messages": [row["text"] for row in messages], "finalCount": 2 if shape == "multiple-finals" else 1,
    }
