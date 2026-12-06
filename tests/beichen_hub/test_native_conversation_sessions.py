from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
import sqlite3
import threading
import time

import pytest

from core.beichen_hub.conversation_history import (
    ConversationHistoryStore,
    DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID,
)
from core.beichen_hub.bootstrap_contracts import BootstrapEffectsGate
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.sidecar_protocol import SidecarRequest


OWNER = {"source_workspace_id": "workspace-a", "actor_id": "owner-a"}
HISTORY = {"workspace_id": DESKTOP_CONVERSATION_HISTORY_WORKSPACE_ID, "actor_id": "owner-a"}


def _create(store, mutation_id="a" * 32, title=" First chat ", **owner):
    return store.mutate_native_session(
        **(OWNER | owner), operation="create",
        request={"mutation_id": mutation_id, "target": {"kind": "beichen"}, "title": title},
    )


def _list(store, *, state="open", cursor=None, **owner):
    return store.list_native_sessions(**(OWNER | owner), request={"state": state, "cursor": cursor})


def _change(store, operation, mutation_id, session, expected_revision, **request):
    return store.mutate_native_session(
        **OWNER, operation=operation, request={
            "mutation_id": mutation_id, "session": session, "expected_revision": expected_revision, **request,
        },
    )


def _record(store, session_id, request_id, role, text):
    store.record_message(
        **HISTORY, session_id=session_id, request_id=request_id, message_id=f"{request_id}:{role}",
        role=role, text=text, attachments=[],
    )


def test_native_directory_empty_chat_owner_fences_and_history_read(tmp_path):
    store = ConversationHistoryStore(tmp_path)
    _record(store, "desktop-conversation", "old-message", "user", "Old raw record")
    original = store.list_messages(**HISTORY, session_id="desktop-conversation")
    assert _list(store)["sessions"] == []
    receipt = _create(store)
    summary = receipt["session"]
    session = summary["session"]
    session_id = session["conversation_id"]
    assert session["authority"] == "native"
    assert session["source_workspace_id"] == OWNER["source_workspace_id"]
    assert summary["title"] == "First chat" and summary["revision"] == 1
    assert _list(store)["sessions"] == [summary]
    assert store.list_messages(**HISTORY, session_id=session_id)["messages"] == []
    assert _list(store, actor_id="other-owner")["sessions"] == []
    assert _list(store, source_workspace_id="other-workspace")["sessions"] == []
    with pytest.raises(ValueError, match="conversation_session_denied"):
        _change(store, "close", "b" * 32, session | {"source_workspace_id": "forged"}, 1)
    with pytest.raises(ValueError, match="conversation_session_denied"):
        store.require_open_native_session(**(OWNER | {"source_workspace_id": "wrong"}), session_id=session_id)
    with pytest.raises(ValueError, match="conversation_session_not_found"):
        store.require_open_native_session(**(OWNER | {"actor_id": "wrong"}), session_id=session_id)
    with pytest.raises(ValueError, match="conversation_session_closed"):
        store.require_open_native_session(**OWNER, session_id="desktop-conversation")
    assert store.list_messages(**HISTORY, session_id="desktop-conversation") == original


def test_native_directory_close_and_late_settlement_replay_after_restart(tmp_path):
    store = ConversationHistoryStore(tmp_path)
    original = _create(store)
    session = original["session"]["session"]
    session_id = session["conversation_id"]
    rename = _change(store, "rename", "b" * 32, session, 1, title=" Explicit alias ")
    store.require_open_native_session(**OWNER, session_id=session_id)
    _record(store, session_id, "accepted", "user", "Not the display title")
    with pytest.raises(ValueError, match="conversation_session_revision_conflict"):
        _change(store, "close", "c" * 32, session, 1)
    closed = _change(store, "close", "c" * 32, session, 2)
    _record(store, session_id, "accepted", "assistant", "Late answer")
    with pytest.raises(ValueError, match="conversation_session_closed"):
        store.require_open_native_session(**OWNER, session_id=session_id)

    restarted = ConversationHistoryStore(tmp_path)
    assert _list(restarted)["sessions"] == []
    assert _list(restarted, state="closed")["sessions"] == [closed["session"]]
    assert closed["session"]["title"] == "Explicit alias" and closed["session"]["revision"] == 3
    assert closed["session"]["capabilities"] == {"send": False, "rename": False, "close": False}
    assert _create(restarted, title="First chat") == original
    assert _change(restarted, "rename", "b" * 32, session, 1, title="Explicit alias") == rename
    assert _change(restarted, "close", "c" * 32, session, 2) == closed
    assert [row["text"] for row in restarted.list_messages(**HISTORY, session_id=session_id)["messages"]] == [
        "Not the display title", "Late answer",
    ]
    with pytest.raises(ValueError, match="conversation_session_mutation_conflict"):
        _create(restarted, title="Different")
    with pytest.raises(ValueError, match="conversation_session_mutation_conflict"):
        _change(restarted, "rename", "c" * 32, session, 3, title="Different operation")


def test_native_message_attachment_admission_is_exact_and_dies_with_close(tmp_path):
    store = ConversationHistoryStore(tmp_path)
    session = _create(store)["session"]["session"]
    other = _create(store, mutation_id="b" * 32)["session"]["session"]
    attachment = {"attachment_id": "att_file", "display_name": "report.html",
                  "mime_type": "text/html", "media_kind": "file", "size_bytes": 4}
    target = OWNER | {"session_id": session["conversation_id"], "request_id": "request-a", "attachment_id": "att_file"}
    store.record_message(**HISTORY, session_id=target["session_id"], request_id=target["request_id"],
                         message_id="request-a:user", role="user", text="", attachments=[attachment])
    store.require_native_message_attachment(**target)
    for wrong in ({"session_id": other["conversation_id"]}, {"request_id": "request-b"},
                  {"attachment_id": "att_other"}, {"source_workspace_id": "foreign"}, {"actor_id": "visitor"}):
        with pytest.raises(ValueError, match="conversation_session_(denied|not_found)"):
            store.require_native_message_attachment(**(target | wrong))
    _change(store, "close", "c" * 32, session, 1)
    with pytest.raises(ValueError, match="conversation_session_closed"):
        store.require_native_message_attachment(**target)


def test_timestamp_collision_skips_legacy_and_closed_ids_and_replay_is_atomic(tmp_path, monkeypatch):
    instant = datetime(2026, 11, 8, 9, 10, 11).timestamp()
    monkeypatch.setattr(time, "time", lambda: instant)
    store = ConversationHistoryStore(tmp_path)
    _record(store, "261108091011", "old-timestamp", "user", "Preserved")
    with ThreadPoolExecutor(max_workers=4) as pool:
        concurrent = list(pool.map(lambda _: _create(store), range(8)))
    assert all(receipt == concurrent[0] for receipt in concurrent)
    first = concurrent[0]["session"]["session"]
    assert first["conversation_id"] == "261108091011-1"
    _change(store, "close", "b" * 32, first, 1)
    assert _create(store, "c" * 32)["session"]["session"]["conversation_id"] == "261108091011-2"
    assert _create(store, actor_id="another")["session"]["session"]["conversation_id"] == "261108091011"
    assert store.list_messages(**HISTORY, session_id="261108091011")["messages"][0]["text"] == "Preserved"


def test_failed_receipt_insert_rolls_back_metadata_and_directory_paginates(tmp_path):
    store = ConversationHistoryStore(tmp_path)
    database = tmp_path / "runtime_state" / "beichen_hub" / "conversation_history.sqlite3"
    with sqlite3.connect(database) as connection:
        connection.execute("""CREATE TRIGGER reject_receipt BEFORE INSERT
            ON conversation_native_session_mutations BEGIN SELECT RAISE(ABORT, 'fixture failure'); END""")
    with pytest.raises(RuntimeError):
        _create(store)
    assert _list(store)["sessions"] == []
    with sqlite3.connect(database) as connection:
        assert connection.execute("SELECT count(*) FROM conversation_sessions").fetchone() == (0,)
        connection.execute("DROP TRIGGER reject_receipt")
    for i in range(33):
        _create(store, f"{i:032x}")
    first = _list(store)
    assert first["next_cursor"] is not None
    second = _list(store, cursor=first["next_cursor"])
    assert second["next_cursor"] is None
    assert len(first["sessions"]) == 30 and len(second["sessions"]) == 3
    assert len({row["session"]["conversation_id"] for row in first["sessions"] + second["sessions"]}) == 33


def test_native_sidecar_dispatch_checks_effects_and_worker_generation(tmp_path):
    class Responder:
        result = None
        failure = None

        def complete(self, result):
            self.result = result

        def fail(self, code, *, retryable=False):
            self.failure = code

    runtime = SidecarApplicationRuntime(SidecarRoots(tmp_path / "data", tmp_path / "resources"))
    runtime.conversation_history = ConversationHistoryStore(runtime.roots.data_root)
    runtime._bootstrap_effects_gate = gate = BootstrapEffectsGate(3)
    payload = {**OWNER, "worker_generation": 3, "request": {
        "mutation_id": "a" * 32, "target": {"kind": "beichen"}, "title": "Native chat",
    }}

    def create(payload):
        responder = Responder()
        runtime.handle(SidecarRequest(
            request_id="native-session-test", operation="conversation.session_create",
            trace={"trace_id": "a" * 32, "span_id": "b" * 16}, payload=payload, max_output_bytes=4096,
        ), responder, threading.Event())
        return responder

    assert create(payload).failure == "beichen.conversation_session_source_unavailable"
    gate.grant("c" * 64)
    assert create(payload | {"worker_generation": 2}).failure == "beichen.conversation_session_denied"
    assert create(payload | {"actor_id": "wrong", "untrusted_owner": True}).failure == "beichen.conversation_session_denied"
    assert _list(runtime.conversation_history)["sessions"] == []
    assert create(payload).result["session"]["title"] == "Native chat"
