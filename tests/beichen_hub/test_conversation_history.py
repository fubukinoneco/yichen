import sqlite3
from pathlib import Path

from core.beichen_hub.conversation_history import ConversationHistoryStore


def test_assistant_update_keeps_identity_and_newer_input_preview(tmp_path):
    store = ConversationHistoryStore(tmp_path / "person-a")
    row = dict(workspace_id="workspace-a", actor_id="person-a", session_id="session-a",
               message_id="request-a:assistant", request_id="request-a", role="assistant",
               attachments=[], created_at_unix_ms=1000)
    store.record_message(**row, text="first")
    store.record_message(**{**row, "created_at_unix_ms":2000}, text="first and second", update_existing=True)
    query = dict(workspace_id="workspace-a", actor_id="person-a", session_id="session-a")
    assert store.list_messages(**query)["messages"][0]["text"] == "first and second"
    assert store.list_messages(**query)["messages"][0]["created_at_unix_ms"] == 1000
    store.record_message(**{**row, "message_id":"request-b:user", "request_id":"request-b", "role":"user", "created_at_unix_ms":3000}, text="new input")
    store.record_message(**{**row, "created_at_unix_ms":4000}, text="complete", update_existing=True)
    store.record_message(**{**row, "session_id":"other-session"}, text="foreign", update_existing=True)
    messages = store.list_messages(**query)["messages"]
    assert [message["text"] for message in messages] == ["complete", "new input"]
    sessions = store.list_sessions(workspace_id="workspace-a", actor_id="person-a")["sessions"]
    session = next(item for item in sessions if item["session_id"] == "session-a")
    assert session["message_count"] == 2
    assert session["preview"] == "new input"
    assert session["updated_at_unix_ms"] == 3000


def test_outbound_assistant_message_is_idempotent_and_reopens_from_history(
    tmp_path: Path,
) -> None:
    store = ConversationHistoryStore(tmp_path / "person-a")
    message_id = store.record_outbound_assistant_message(
        workspace_id="workspace-a",
        actor_id="person-a",
        session_id="session-a",
        intent_id="out_0123456789abcdef0123456789abcdef",
        text="智能体任务已经完成。",
        created_at_unix_ms=1_234,
    )
    assert message_id == "out_0123456789abcdef0123456789abcdef:assistant"

    assert (
        store.record_outbound_assistant_message(
            workspace_id="workspace-a",
            actor_id="person-a",
            session_id="session-a",
            intent_id="out_0123456789abcdef0123456789abcdef",
            text="智能体任务已经完成。",
            created_at_unix_ms=1_234,
        )
        == message_id
    )
    sessions = store.list_sessions(
        workspace_id="workspace-a",
        actor_id="person-a",
    )["sessions"]
    messages = store.list_messages(
        workspace_id="workspace-a",
        actor_id="person-a",
        session_id="session-a",
    )["messages"]
    assert sessions[0]["message_count"] == 1
    assert sessions[0]["preview"] == "智能体任务已经完成。"
    assert messages == [
        {
            "message_id": message_id,
            "request_id": "out_0123456789abcdef0123456789abcdef",
            "session_id": "session-a",
            "role": "assistant",
            "text": "智能体任务已经完成。",
            "attachments": [],
            "progress": [],
            "blocks": [{"kind": "text", "text": "智能体任务已经完成。"}],
            "created_at_unix_ms": 1_234,
        }
    ]


def test_history_is_scoped_and_pages_sessions_and_messages_by_thirty(
    tmp_path: Path,
) -> None:
    store = ConversationHistoryStore(tmp_path / "person-a")
    for session_index in range(35):
        session_id = f"session-{session_index:02d}"
        store.record_message(
            workspace_id="workspace-a",
            actor_id="person-a",
            session_id=session_id,
            message_id=f"request-session-{session_index}:user",
            request_id=f"request-session-{session_index}",
            role="user",
            text=f"第 {session_index} 个会话的首条消息",
            attachments=[],
            created_at_unix_ms=1_000 + session_index,
        )

    first_sessions = store.list_sessions(
        workspace_id="workspace-a",
        actor_id="person-a",
    )
    assert len(first_sessions["sessions"]) == 30
    assert first_sessions["next_cursor"] is not None
    second_sessions = store.list_sessions(
        workspace_id="workspace-a",
        actor_id="person-a",
        cursor=first_sessions["next_cursor"],
    )
    assert len(second_sessions["sessions"]) == 5
    assert second_sessions["next_cursor"] is None
    assert first_sessions["sessions"][-1]["title"] == "第 5 个会话的首条消息"
    assert (
        store.list_sessions(
            workspace_id="workspace-b",
            actor_id="person-a",
        )["sessions"]
        == []
    )
    assert (
        store.list_sessions(
            workspace_id="workspace-a",
            actor_id="person-b",
        )["sessions"]
        == []
    )

    for message_index in range(64):
        store.record_message(
            workspace_id="workspace-a",
            actor_id="person-a",
            session_id="session-34",
            message_id=f"request-message-{message_index}:user",
            request_id=f"request-message-{message_index}",
            role="user",
            text=f"消息 {message_index}",
            attachments=[],
            created_at_unix_ms=2_000 + message_index,
        )

    first_messages = store.list_messages(
        workspace_id="workspace-a",
        actor_id="person-a",
        session_id="session-34",
    )
    assert len(first_messages["messages"]) == 30
    assert first_messages["messages"][0]["text"] == "消息 34"
    second_messages = store.list_messages(
        workspace_id="workspace-a",
        actor_id="person-a",
        session_id="session-34",
        cursor=first_messages["next_cursor"],
    )
    assert len(second_messages["messages"]) == 30
    third_messages = store.list_messages(
        workspace_id="workspace-a",
        actor_id="person-a",
        session_id="session-34",
        cursor=second_messages["next_cursor"],
    )
    assert len(third_messages["messages"]) == 5
    assert third_messages["messages"][0]["text"] == "第 34 个会话的首条消息"


def test_session_title_is_never_replaced_by_later_messages(tmp_path: Path) -> None:
    store = ConversationHistoryStore(tmp_path / "person-a")
    store.record_message(
        workspace_id="workspace-a",
        actor_id="person-a",
        session_id="session-a",
        message_id="request-a:user",
        request_id="request-a",
        role="user",
        text="这是首条用户消息",
        attachments=[],
    )
    store.record_message(
        workspace_id="workspace-a",
        actor_id="person-a",
        session_id="session-a",
        message_id="request-a:assistant",
        request_id="request-a",
        role="assistant",
        text="这是后续回复",
        attachments=[],
        progress=[
            {
                "item_id": "call-01",
                "kind": "tool_result",
                "state": "completed",
                "label": "工具已完成：test_echo",
                "detail": "test_echo",
            }
        ],
    )

    session = store.list_sessions(
        workspace_id="workspace-a",
        actor_id="person-a",
    )["sessions"][0]
    assert session["title"] == "这是首条用户消息"
    assert session["preview"] == "这是后续回复"
    messages = store.list_messages(
        workspace_id="workspace-a",
        actor_id="person-a",
        session_id="session-a",
    )["messages"]
    assert messages[-1]["progress"] == [
        {
            "item_id": "call-01",
            "kind": "tool_result",
            "state": "completed",
            "label": "工具已完成：test_echo",
            "detail": "test_echo",
        }
    ]


def test_existing_history_database_is_migrated_for_progress(tmp_path: Path) -> None:
    data_root = tmp_path / "person-a"
    state_dir = data_root / "runtime_state" / "beichen_hub"
    state_dir.mkdir(parents=True)
    database = state_dir / "conversation_history.sqlite3"
    with sqlite3.connect(database) as connection:
        connection.execute(
            """
            CREATE TABLE conversation_messages (
                sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                message_id TEXT NOT NULL UNIQUE,
                workspace_id TEXT NOT NULL,
                actor_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                request_id TEXT NOT NULL,
                role TEXT NOT NULL,
                text TEXT NOT NULL,
                attachments_json TEXT NOT NULL,
                created_at_unix_ms INTEGER NOT NULL
            )
            """
        )

    ConversationHistoryStore(data_root)

    with sqlite3.connect(database) as connection:
        columns = {
            row[1]
            for row in connection.execute(
                "PRAGMA table_info(conversation_messages)"
            ).fetchall()
        }
    assert "progress_json" in columns
