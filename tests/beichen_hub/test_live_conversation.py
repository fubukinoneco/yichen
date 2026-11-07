from __future__ import annotations

import threading
from types import SimpleNamespace

from core.beichen_hub.contracts import HubResponse, HubResponseKind, ResponseTextItem, ResponseStatusItem, SourceContext, ReplyTarget
from core.beichen_hub.live_conversation import LiveConversationProjection, LiveBodyPublisher
from core.beichen_hub.framework_channel import _has_live_response_body
from core.beichen_hub.contracts import ResponseErrorItem
from core.beichen_hub.run_repository import RunRecord
from core.beichen_hub.contracts import HubRunState

from .runtime_factories import message_event


def native_record():
    event = message_event("live")
    event = event.model_copy(update={
        "source":SourceContext(adapter="native_frontend",instance_id="native-default",metadata={
            "beichen_trusted_host_scope":{"owner_id":"owner","principal_id":"user-1","workspace_id":"workspace",
                "desktop_session_id":"session-1","desktop_worker_generation":1},
            "source":{"metadata":{"workspace_id":"workspace"}},
        }),
        "reply_target":ReplyTarget(adapter="native_frontend",instance_id="native-default",address={"session_id":"session-1"}),
    })
    return RunRecord(state=HubRunState(inbound_event_id=event.event_id),root_event=event,trigger_event=event,scheduling_key="key")


def test_live_response_is_text_only_error_and_external_qq_are_not_bodies():
    events = []
    projection = LiveConversationProjection(events.append)
    record = native_record()
    response = HubResponse(run_id=record.state.run_id,inbound_event_id=record.root_event.event_id,
        sequence=1,kind=HubResponseKind.FINAL,reply_target=record.root_event.reply_target,
        items=[ResponseTextItem(text="formal body"),ResponseStatusItem(status="progress", text="tool diagnostic")])
    projection.publish_response(record, response)
    assert events[0]["text"] == "formal body"
    assert "diagnostic" not in str(events)
    assert projection.barrier() == 1
    projection.publish_response(record, response.model_copy(update={"kind":HubResponseKind.ERROR}))
    projection.publish_response(record, response.model_copy(update={"reply_target":ReplyTarget(adapter="napcat.qq.main",instance_id="qq",address={"session_id":"qq"})}))
    assert projection.barrier() == 1


def test_no_history_no_waiter_no_reconnect_replay_and_active_waiter_gets_new_body():
    projection = LiveConversationProjection()
    projection.publish("personal_framework", "workspace", "peer", "old", "old text", "assistant")
    assert projection.poll("personal_framework", "workspace", "peer", "epoch1", 0)["event"] is None
    result = []
    thread = threading.Thread(target=lambda: result.append(projection.poll("personal_framework", "workspace", "peer", "epoch2", 2)))
    thread.start()
    # Use the producer barrier itself, not a timer or message timestamp.
    with projection._condition:
        projection._condition.wait_for(lambda: bool(projection._waiters), timeout=2)
    projection.publish("personal_framework", "other-workspace", "peer", "wrong", "wrong text", "assistant")
    projection.publish("personal_framework", "workspace", "peer", "new", "new body", "assistant")
    thread.join(3)
    assert result[0]["epoch"] == "epoch2"
    assert result[0]["event"]["message_id"] == "new"
    assert projection.poll("personal_framework", "workspace", "peer", "reconnect", 0)["event"] is None


def test_same_scope_timeout_removes_its_own_waiter():
    projection = LiveConversationProjection()
    result = []
    first = threading.Thread(target=lambda: result.append(projection.poll("native", "w", "s", "long", 2)))
    first.start()
    with projection._condition:
        projection._condition.wait_for(lambda: len(projection._waiters) == 1, timeout=2)
        first_waiter = projection._waiters[0]
    assert projection.poll("native", "w", "s", "short", 0)["event"] is None
    with projection._condition:
        assert projection._waiters == [first_waiter]
    projection.publish("native", "w", "s", "new", "body", "user", "owner")
    first.join(3)
    assert result[0]["event"]["author_id"] == "owner"


def test_outbound_reserved_before_online_does_not_replay_and_recovery_is_not_live():
    events = []
    projection = LiveConversationProjection(events.append)
    intent = SimpleNamespace(intent_id="out-1", connector_id="yichen.framework.main",
        physical_target={"transport":"personal","workspace_id":"w","conversation_id":"peer"},
        text="formal outbound", status=SimpleNamespace(value="acked"))
    projection.reserve_outbound(intent)
    result = []
    thread = threading.Thread(target=lambda: result.append(projection.poll("personal_framework", "w", "peer", "late", 0.1)))
    thread.start()
    with projection._condition:
        projection._condition.wait_for(lambda: bool(projection._waiters), timeout=2)
    projection.settle_outbound(intent)
    thread.join(2)
    assert result[0]["event"] is None
    count = len(events)
    projection.settle_outbound(intent)
    assert len(events) == count
    projection.settle_outbound(SimpleNamespace(**{**vars(intent), "intent_id":"recovered"}))
    assert len(events) == count


def test_current_reader_gets_new_outbound_only_after_confirmed_delivery():
    projection = LiveConversationProjection()
    result = []
    thread = threading.Thread(target=lambda: result.append(projection.poll("personal_framework", "w", "peer", "online", 2)))
    thread.start()
    with projection._condition:
        projection._condition.wait_for(lambda: bool(projection._waiters), timeout=2)
    intent = SimpleNamespace(intent_id="fresh", connector_id="yichen.framework.main",
        physical_target={"transport":"personal","workspace_id":"w","conversation_id":"peer"},
        text="new formal body", status=SimpleNamespace(value="acked"))
    projection.reserve_outbound(intent)
    assert result == []
    projection.settle_outbound(intent)
    thread.join(3)
    assert result[0]["event"]["text"] == "new formal body"


def test_native_publisher_drops_both_framework_channels_without_an_extra_ipc():
    sent = []
    publisher = LiveBodyPublisher(sent.append)
    publisher._started = True
    for channel in ("personal_framework", "server_framework"):
        publisher.enqueue({"channel": channel, "text": "committed conversation has its own owner"})
    assert publisher._queue.empty()
    assert sent == []
    publisher.enqueue({"channel": "native", "text": "native private body"})
    assert publisher._queue.get_nowait()["text"] == "native private body"
    assert publisher._queue.empty()


def test_framework_live_marker_uses_typed_response_body_not_status_error_or_empty():
    record = native_record()
    def response(kind, items):
        return HubResponse(run_id=record.state.run_id, inbound_event_id=record.root_event.event_id,
            sequence=1, kind=kind, reply_target=record.root_event.reply_target, items=items)
    assert _has_live_response_body(response(HubResponseKind.FINAL, [ResponseTextItem(text="real body")]))
    assert _has_live_response_body(response(HubResponseKind.PROGRESS, [ResponseTextItem(text="visible sentence")]))
    assert not _has_live_response_body(response(HubResponseKind.FINAL, [ResponseStatusItem(status="progress", text="system hint")]))
    assert not _has_live_response_body(response(HubResponseKind.FINAL, [ResponseTextItem(text=" ")]))
    assert not _has_live_response_body(response(HubResponseKind.ERROR, [ResponseTextItem(text="not a body")]))
    assert not _has_live_response_body(response(HubResponseKind.FINAL,
        [ResponseTextItem(text="not a clean body"), ResponseErrorItem(code="test.error", message="failure", retryable=False)]))
