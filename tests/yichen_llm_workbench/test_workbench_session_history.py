from contextlib import contextmanager
from types import SimpleNamespace

import pytest

from core.conversation_framework.native_host import NativeConversationHost
from core.conversation_framework.session_history import READ_SESSION_HISTORY
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
from core.yichen_llm_workbench.v2.agent_runtime.queue import empty_queue, queue_event
from core.yichen_llm_workbench.v2.conversations import history
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime

from .channel_fixture import beichen_roots
from .test_interactive_readonly_status import _CREATE, _NATIVE_IDENTITY, _create_payload, _id, _invoke, _scope


@pytest.fixture
def native_history(tmp_path):
    data, resources = tmp_path / "data", tmp_path / "resources"
    data.mkdir()
    resources.mkdir()
    roots = beichen_roots(tmp_path, data_root=data, resource_root=resources)
    gateway = SidecarHostGateway()
    sidecar = WorkbenchV2SidecarRuntime(roots, session_token="history-fixture", host_gateway=gateway)
    owner = None

    def open_owner():
        nonlocal owner
        if owner is not None:
            owner.close()

        def forbidden():
            pytest.fail("history view allocated execution material")

        owner = NativeConversationHost(roots=roots, gateway=gateway, model_options=forbidden,
                                       tool_options=forbidden, enable_plugin_mcp=False)
        sidecar._interactive_framework = owner
        return owner

    def create():
        response = _invoke(sidecar, _CREATE, _create_payload("Window fixture"))
        assert response.error is None
        session = response.payload["session"]
        return {**_scope(session), "owner_epoch": session["owner_epoch"]}

    def read(scope, mode, **kwargs):
        response = _invoke(sidecar, READ_SESSION_HISTORY, {**scope, "mode": mode, **kwargs})
        assert response.error is None
        return response.payload

    try:
        yield SimpleNamespace(owner=open_owner(), reopen=open_owner, create=create, read=read, sidecar=sidecar)
    finally:
        if owner is not None:
            owner.close()


def _seed(owner, scope, frames, *, fragment=b""):
    path = owner._history.root / scope["conversation_id"] / "events.jsonl"
    path.write_bytes(b"".join(history._encode_event({"version": 1, "sequence": seq,
        "event_id": _id(), "kind": kind, "payload": payload})
        for seq, (kind, payload) in enumerate(frames, 1)) + fragment)
    return path


def _io(monkeypatch):
    stats = {"read": 0, "readline": 0}
    original = history._open_events

    class Counted:
        def __init__(self, stream):
            self.stream = stream

        def __getattr__(self, name):
            return getattr(self.stream, name)

        def read(self, *args):
            data = self.stream.read(*args)
            stats["read"] += len(data)
            return data

        def readline(self, *args):
            stats["readline"] += 1
            return self.stream.readline(*args)

    @contextmanager
    def observe(*args, **kwargs):
        with original(*args, **kwargs) as stream:
            yield Counted(stream)

    monkeypatch.setattr(history, "_open_events", observe)
    return stats


def test_cold_preview_touches_only_the_bounded_suffix_then_follows_at_exact_cursor(native_history, monkeypatch):
    scope = native_history.create()
    request_id, missing = _id(), _id()
    turn = {"turn_id": _id(), "turn_epoch": _id()}
    receipt = {"action": "start", "disposition": "accepted", "request_id": request_id,
               "request_sha256": "a" * 64, "text": "one original send", "model_option_ref": "test-model", **turn}
    frames = [("turn.command", receipt), ("turn.state", {**turn, "state": "completed"})]
    for number in range(12_000):
        frames.append(("item.completed", {**turn, "item_id": _id(), "item_type": "assistant_message",
                                           "text": f"record {number} " + "x" * 95, "complete": True, "part_index": 0}))
    path = _seed(native_history.owner, scope, frames)
    owner = native_history.reopen()
    stats = _io(monkeypatch)
    preview = native_history.read(scope, "preview")
    assert preview["next_sequence"] == len(frames) and len(preview["events"]) == 50
    assert preview["events"][0]["sequence"] == len(frames) - 49
    assert preview["events"][-1]["payload"]["text"].startswith("record 11999 ")
    assert stats == {"read": history.MAX_PAGE_BYTES + history.MAX_EVENT_BYTES + 1, "readline": 0}
    assert path.stat().st_size > 4 * stats["read"]
    assert "window_state" not in preview and "queue" not in preview
    assert not owner._history._offsets and not owner._recovered

    current = native_history.read(scope, "current", receipt_ids=[request_id, missing])
    assert current["events"] == preview["events"] and not current["tail_incomplete"]
    facts = current["window_state"]
    assert facts["active_turns"] == [] and facts["terminal"]["payload"]["state"] == "completed"
    assert facts["receipts"] == [{"receipt": receipt, "missing": False, "request_id": request_id},
                                 {"receipt": None, "missing": True, "request_id": missing}]
    assert stats["readline"] >= len(frames)  # Exact cold recovery, not extra front-end history pages.

    before_io = stats["readline"]
    older = native_history.read(scope, "before", sequence=preview["events"][0]["sequence"])
    assert [event["sequence"] for event in older["events"]] == list(range(len(frames) - 99, len(frames) - 49))
    assert stats["readline"] - before_io < 128
    assert "window_state" not in older
    following = {"event_id": _id(), "kind": "item.completed", "expected_sequence": len(frames),
                 "payload": {**turn, "item_id": _id(), "item_type": "assistant_message", "text": "new", "complete": True, "part_index": 0}}
    owner._history.append(scope["conversation_id"], **following)
    forward = native_history.read(scope, "follow", sequence=preview["next_sequence"])
    assert [(event["sequence"], event["payload"]["text"]) for event in forward["events"]] == [(len(frames) + 1, "new")]


def test_bounded_byte_page_empty_truncated_and_scope_denial(native_history, monkeypatch):
    scope = native_history.create()
    empty = native_history.read(scope, "current")
    assert empty["events"] == [] and empty["next_sequence"] == 0 and empty["window_state"]["active_turns"] == []
    turn = {"turn_id": _id(), "turn_epoch": _id()}
    frames = [("item.completed", {**turn, "item_id": _id(), "item_type": "assistant_message",
                                 "text": "x" * 200_000, "complete": True, "part_index": 0})] * 8
    _seed(native_history.owner, scope, frames, fragment=b'{"incomplete"')
    owner = native_history.reopen()
    stats = _io(monkeypatch)
    peek = native_history.read(scope, "preview")
    assert peek["tail_incomplete"] and [event["sequence"] for event in peek["events"]] == [7, 8]
    assert stats["readline"] == 0 and stats["read"] <= history.MAX_PAGE_BYTES + history.MAX_EVENT_BYTES + 1
    truncated = native_history.read(scope, "current", receipt_ids=[_id()])
    assert truncated["tail_incomplete"] and "window_state" not in truncated
    older = native_history.read(scope, "before", sequence=7)
    assert older["tail_incomplete"] and [event["sequence"] for event in older["events"]] == [5, 6]

    for changed in ({"project_id": _id()}, {"owner_epoch": scope["owner_epoch"] + 1}):
        denied = _invoke(native_history.sidecar, READ_SESSION_HISTORY, {**scope, **changed, "mode": "preview"})
        assert denied.payload is None and denied.error == "conversation.framework.session_denied"
    denied = _invoke(native_history.sidecar, READ_SESSION_HISTORY, {**scope, "mode": "preview"},
                     identity={**_NATIVE_IDENTITY, "identity_epoch": "other-native-identity"})
    assert denied.payload is None and denied.error == "conversation.framework.native_identity_changed"
    with pytest.raises(Exception, match="native_operation_denied"):
        with owner.invocation({**_NATIVE_IDENTITY, "operation": READ_SESSION_HISTORY, "payload": scope}, _control_only=True):
            pytest.fail("desktop read window exposed through the control entry")


def test_late_current_verification_does_not_disclose_revoked_scope(native_history, monkeypatch):
    scope = native_history.create()
    owner = native_history.reopen()
    locate = owner._history.locate
    session = owner._session
    current = True

    def verify(*args, **kwargs):
        nonlocal current
        current = False
        return locate(*args, **kwargs)

    def authorized(*args, **kwargs):
        if not current:
            from core.conversation_framework import FrameworkError
            raise FrameworkError("session_denied")
        return session(*args, **kwargs)

    monkeypatch.setattr(owner._history, "locate", verify)
    monkeypatch.setattr(owner, "_session", authorized)
    result = _invoke(native_history.sidecar, READ_SESSION_HISTORY, {**scope, "mode": "current"})
    assert result.payload is None and result.error == "conversation.framework.session_denied"
    assert scope["conversation_id"] not in owner._recovered


@pytest.mark.parametrize("development_v1", [False, True], ids=["mixed-production", "development-v1"])
def test_cold_window_reads_exact_queue_and_compaction_receipts(native_history, development_v1):
    scope = native_history.create()
    uid = scope["conversation_id"]
    owner = native_history.owner
    subject = _NATIVE_IDENTITY["subject_id"]
    turn = {"turn_id": _id(), "turn_epoch": _id()}
    compaction = {**turn, "turn_id": _id(), "request_id": _id(), "request_sha256": "c" * 64,
                  "action": "context.compact", "disposition": "accepted"}
    body = "Queued body not included in the original model turn."
    entry = {"entry_id": _id(), **turn, "turn_id": _id(), "text": body, "_question_ui": True,
             "model_option_ref": None, "attachment_ids": [],
             "_owner": {"subject_id": subject, "owner_epoch": scope["owner_epoch"], "revision": None}}
    queued = queue_event(empty_queue(), [entry], paused=False, record=entry)
    receipt = {**turn, "request_id": _id(), "request_sha256": "b" * 64, "revision": 2, "entry_id": entry["entry_id"],
               "action": "queue.start", "disposition": "queued"}
    promoted = queue_event(queued, [], paused=False, receipt=receipt, receipt_subject=subject, promotion=entry)
    frames = [
        ("turn.command", {**turn, "request_id": _id(), "action": "start", "disposition": "accepted"}),
        ("queue.state", queued),
        ("queue.state", promoted),
        ("turn.state", {**turn, "state": "completed"}),
        ("turn.command", {**compaction, "_receipt_subject": subject}),
        ("turn.state", {"turn_id": compaction["turn_id"], "turn_epoch": compaction["turn_epoch"], "state": "completed"}),
    ]
    path = owner._history.root / uid / "events.jsonl"
    if development_v1:
        _seed(owner, scope, frames)
    else:
        for sequence, (kind, payload) in enumerate(frames):
            owner._history.append(uid, event_id=_id(), kind=kind, payload=payload, expected_sequence=sequence)
    before = path.read_bytes()
    owner = native_history.reopen()
    raw = owner._history.read(uid).events
    assert [frame["version"] for frame in raw] == ([1] * len(frames) if development_v1 else [1, 2, 2, 1, 1, 1])
    retry = owner._history.append(uid, event_id=raw[1]["event_id"], kind="queue.state",
                                  payload=queued, expected_sequence=1)
    assert retry == raw[1]  # Never append a second frame or rewrite a v1 retry to v2.
    with pytest.raises(history.HistoryError, match="conversation.event_id_conflict"):
        owner._history.append(uid, event_id=raw[1]["event_id"], kind="queue.state",
                              payload={**queued, "paused": True}, expected_sequence=1)
    assert owner._history.queue_snapshot(uid, preview=False) == {"revision": 2, "paused": False, "entries": []}

    ids = [receipt["request_id"], compaction["request_id"]]
    preview = native_history.read(scope, "preview")
    assert all(event["version"] == 1 for event in preview["events"])
    current = native_history.read(scope, "current", receipt_ids=ids)
    assert current["events"] == preview["events"]
    assert current["window_state"]["receipts"] == [
        {"request_id": ids[0], "receipt": {**receipt, "promotion": {"text": body, "status": "not_included"}}, "missing": False},
        {"request_id": ids[1], "receipt": compaction, "missing": False},
    ]
    assert not current["window_state"]["compacting"]
    assert path.read_bytes() == before
