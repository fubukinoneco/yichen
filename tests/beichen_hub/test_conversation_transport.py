from dataclasses import replace
from datetime import datetime, timedelta, timezone
import threading

from core.beichen_hub.contracts import (
    HubResponse, HubResponseKind, HubRunState, HubRunStatus, ReplyTarget,
    ResponseDelivery, ResponseDeliveryStatus, ResponseTextItem,
)
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.sidecar import SidecarRoots
from .test_sidecar_application import (
    CaptureResponder, conversation_request, resource_fixture,
    _pin_test_primary_chat, _start_with_trusted_activity_host,
)


def test_short_submit_keeps_authority_and_bounded_poll_preserves_all_paragraphs(tmp_path, monkeypatch):
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    _pin_test_primary_chat(roots)
    sidecar = SidecarApplicationRuntime(roots)
    _start_with_trusted_activity_host(sidecar)
    states, deliveries, acks, cancelled, archive = {}, {}, [], [], {}

    def submit(**kwargs):
        index = len(states) + 1
        run_id = f"run_{index:032x}"
        states[run_id] = HubRunState.create(inbound_event_id=f"evt_{index:032x}", run_id=run_id)
        deliveries[run_id] = []
        return {"accepted": True, "run_id": run_id, "event_id": f"evt_{index:032x}", "current_status": "queued"}

    class Runtime:
        def get_run(self, run_id):
            return states[run_id]

        def claim_responses(self, *, run_id, **_kwargs):
            return [deliveries[run_id].pop(0)] if deliveries[run_id] else []

        def ack_response(self, response_id, **_kwargs):
            acks.append(response_id)

        def inspect_run_responses(self, run_id):
            return archive.get(run_id, [])

        def inspect_response(self, response_id):
            return next(
                delivery for rows in archive.values() for delivery in rows
                if delivery.response.response_id == response_id
            )

        def cancel_run(self, run_id, **_kwargs):
            cancelled.append(run_id)

    def call(request_id, operation, *, original=None, cancel=False):
        base = conversation_request(request_id)
        request = replace(base, operation=operation)
        if original is not None:
            request = replace(request, payload={"request_id": original, "cancelled": cancel})
        responder = CaptureResponder()
        sidecar.handle(request, responder, threading.Event())
        return responder

    try:
        with monkeypatch.context() as patch:
            patch.setattr(sidecar.adapter, "submit_message", submit)
            patch.setattr(sidecar.application, "runtime", Runtime())
            first = call("input-a", "conversation.submit")
            run_a = first.result["run_id"]
            assert first.result["accepted"] and not first.events
            assert sidecar.yichen_bridge._active_parent is None
            assert sidecar.yichen_bridge._run_parents[run_a][0] == "input-a"
            waiting = call("poll-a-1", "conversation.poll", original="input-a")
            assert waiting.result["status"] == "pending"
            assert waiting.result["current_status"] == "queued"
            assert not waiting.events
            second = call("input-c", "conversation.submit")
            run_c = second.result["run_id"]
            assert run_c != run_a and sidecar.yichen_bridge._run_parents[run_a][0] == "input-a"
            states[run_a] = states[run_a].transition(HubRunStatus.RUNNING)
            for index, text in enumerate(("First full paragraph.", "Second full paragraph.", "Final answer.")):
                response = HubResponse(run_id=run_a, inbound_event_id=states[run_a].inbound_event_id,
                    sequence=index + 1, kind=HubResponseKind.FINAL if index == 2 else HubResponseKind.PROGRESS,
                    reply_target=ReplyTarget(adapter="native_frontend", instance_id="native-default",
                        address={"session_id": "session-01"}), items=[ResponseTextItem(text=text)])
                deliveries[run_a].append(ResponseDelivery(response=response, emission_key=f"output-{index}",
                    status=ResponseDeliveryStatus.LEASED, attempt_count=1, consumer_id="fixture",
                    lease_id=f"lease-{index}", lease_expires_at=datetime.now(timezone.utc) + timedelta(seconds=5)))
            visible = []
            for index in range(3):
                result = call(f"poll-a-{index + 2}", "conversation.poll", original="input-a")
                assert result.failure is None
                visible.extend(payload["text"] for event, payload in result.events if event == "delta")
                assert result.result["status"] == ("completed" if index == 2 else "pending")
            expected = "First full paragraph.\n\nSecond full paragraph.\n\nFinal answer."
            assert "".join(visible) == expected
            history = sidecar.conversation_history.list_messages(workspace_id="workspace-01",
                actor_id="person-01", session_id="session-01")
            assert next(row for row in history["messages"] if row["message_id"] == "input-a:assistant")["text"] == expected
            assert len(acks) == len(set(acks)) == 3
            assert run_a not in sidecar.yichen_bridge._run_parents
            assert run_c in sidecar.yichen_bridge._run_parents
            # Replaying the durable request must not overwrite multi-stage history with only final.
            from types import SimpleNamespace
            archive[run_a] = [SimpleNamespace(status=ResponseDeliveryStatus.DELIVERED,
                response=HubResponse(run_id=run_a, inbound_event_id=states[run_a].inbound_event_id,
                    sequence=index + 1, kind=HubResponseKind.FINAL if index == 2 else HubResponseKind.PROGRESS,
                    reply_target=ReplyTarget(adapter="native_frontend", instance_id="native-default",
                        address={"session_id": "session-01"}), items=[ResponseTextItem(text=text)]))
                for index, text in enumerate(("First full paragraph.", "Second full paragraph.", "Final answer."))]
            patch.setattr(sidecar.adapter, "submit_message", lambda **_: {
                "accepted": True, "duplicate": True, "run_id": run_a, "current_status": "completed"})
            assert call("input-a", "conversation.submit").result["duplicate"]
            replay = call("replay-a", "conversation.poll", original="input-a")
            assert "".join(value["text"] for event, value in replay.events if event == "delta") == expected
            assert len(acks) == 3
            replay_history = sidecar.conversation_history.list_messages(workspace_id="workspace-01",
                actor_id="person-01", session_id="session-01")
            assert next(row for row in replay_history["messages"] if row["message_id"] == "input-a:assistant")["text"] == expected
            # A queued consumer keeps only its own pre-existing authority alive.
            bridge = sidecar.yichen_bridge
            bridge._run_parents[run_c] = ("input-c", 1.0)
            assert call("renew-c", "conversation.poll", original="input-c").result["status"] == "pending"
            assert bridge._run_parents[run_c][1] > 1.0
            stopped = call("cancel-c", "conversation.poll", original="input-c", cancel=True)
            assert stopped.failure == ("sidecar.request_cancelled", False)
            assert cancelled == [run_c]
            assert not sidecar._conversations
            patch.setattr(sidecar.adapter, "submit_message", submit)
            handoff = call("input-handoff", "conversation.submit").result["run_id"]
            states[handoff] = states[handoff].transition(HubRunStatus.RUNNING)
            published = HubResponse(run_id=handoff, inbound_event_id=states[handoff].inbound_event_id,
                sequence=1, kind=HubResponseKind.PROGRESS,
                reply_target=ReplyTarget(adapter="native_frontend", instance_id="native-default",
                    address={"session_id": "session-01"}), items=[ResponseTextItem(text="Already public.")])
            deliveries[handoff].append(ResponseDelivery(response=published, emission_key="handoff-public",
                status=ResponseDeliveryStatus.LEASED, attempt_count=1, consumer_id="fixture",
                lease_id="lease-handoff", lease_expires_at=datetime.now(timezone.utc) + timedelta(seconds=5)))
            assert call("poll-before-handoff", "conversation.poll", original="input-handoff").result["status"] == "pending"
            archive[handoff] = [SimpleNamespace(status=ResponseDeliveryStatus.DELIVERED, response=published)]
            states[handoff] = states[handoff].transition(
                HubRunStatus.COMPLETED, completion_reason="later_same_path_input")
            completed = call("poll-handoff", "conversation.poll", original="input-handoff")
            assert completed.result["completion_reason"] == "later_same_path_input"
            assert not any(event == "delta" for event, _ in completed.events)
            history = sidecar.conversation_history.list_messages(workspace_id="workspace-01",
                actor_id="person-01", session_id="session-01")
            entry = next(row for row in history["messages"] if row["message_id"] == "input-handoff:assistant")
            assert entry["text"] == "Already public."
            assert any(item["item_id"] == "input-handoff:handoff" and item["label"] == "已接续"
                for item in entry["progress"])
            patch.setattr(sidecar.adapter, "submit_message", lambda **_: {
                "accepted": True, "duplicate": True, "run_id": handoff, "current_status": "completed"})
            call("input-handoff", "conversation.submit")
            replay = call("replay-handoff", "conversation.poll", original="input-handoff")
            assert replay.result["completion_reason"] == "later_same_path_input"
            assert "".join(value["text"] for event, value in replay.events if event == "delta") == "Already public."
            history = sidecar.conversation_history.list_messages(workspace_id="workspace-01",
                actor_id="person-01", session_id="session-01")
            assert next(row for row in history["messages"] if row["message_id"] == "input-handoff:assistant")["text"] == "Already public."
    finally:
        sidecar.stop()
