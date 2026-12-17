"""Native wire through the real conversation owner and a loopback chat provider."""

import json

import pytest

from core.conversation_framework.contracts import FrameworkError
from core.conversation_framework.workbench_conversation_control import WorkbenchConversationControl
from core.shared.workbench_control_wire import BEICHEN_CONTROL_CURRENT, BEICHEN_CONTROL_INVOKE
from tests.beichen_hub.test_workbench_control import _assert_visible_completion
from tests.conversation_framework.test_workbench_questions import _ask, _OPTIONS
from tests.yichen_llm_workbench.v2.test_native_schedule_dispatch import (
    _SCHEDULE, _SCOPE, _START, _pending_schedule_test_approval, _workbench_control_current, _workbench_tool_call,
    clock, directory, existing, production, result, uid,
)


def _controls(p):
    scope = directory(p.pipe.call)
    target = {**scope, "owner_epoch": 0}
    request_id = None

    def current(frame, initial):
        if frame["operation"] == BEICHEN_CONTROL_CURRENT:
            return request_id is not None and frame["parent_request_id"] == request_id and frame["payload"] == {}
        return _workbench_control_current(frame, initial)

    p.pipe.callback_override = current

    def invoke(verb, *, trusted=None, operation=None, local=True, **arguments):
        nonlocal request_id
        request_id = "beichen-control-" + uid()
        try:
            return result(p.pipe.call(BEICHEN_CONTROL_INVOKE, {
                **_SCOPE, "beichen_session": "active-owner", "local_owner_access": local, **(trusted or {}),
                "command": {"action": verb, "arguments": {**target, **arguments}, "operation_id": operation or uid()},
            }, native=False, request_id=request_id))
        finally:
            request_id = None

    return scope, invoke


@pytest.mark.parametrize("reply,expected", [({"option_id": "b"}, _OPTIONS[1]), ({"text": "A CSV."}, "A CSV.")])
def test_answer_exact_card_and_observe_progress_without_replaying(production, reply, expected):
    p = production
    scope, call = _controls(p)
    def ask(wire):
        choice = _ask(wire).json()["choices"][0]
        return choice["message"], choice["finish_reason"]

    p.scripted.append(ask)
    sent = call("send", text="Ask me for the output format.")
    _assert_visible_completion(p.pipe, scope, sent["receipt"])
    [card] = call("cards")["cards"]
    assert not card["can_decide"] and card["kind"] == "question"
    assert call("cards", trusted={"card_write_access": True})["cards"][0]["can_decide"]
    assert call("cards", local=False)["status"] == "rejected"
    assert call("answer", card_id=card["card_id"], option_id="a", text="substitute")["status"] == "rejected"
    assert call("answer", card_id=uid(), **reply)["code"] == "llm.interactive.question_stale"
    before = call("progress", limit=4)
    assert 0 < len(before["events"]) <= 4 and not before["has_more"]
    previous = call("progress", before_sequence=before["previous_before_sequence"])
    assert previous["events"][-1]["sequence"] == before["events"][0]["sequence"] - 1
    operation = uid()
    answered = call("answer", operation=operation, card_id=card["card_id"], **reply)
    assert answered["status"] == "observed", answered
    assert answered["receipt"]["card_id"] == card["card_id"]
    _assert_visible_completion(p.pipe, scope, answered["receipt"])
    assert p.seen[-1]["messages"][-1]["content"] == expected
    assert call("receipt", action="answer", operation_id=operation)["receipt"] == answered["receipt"]
    assert call("receipt", action="send", operation_id=operation)["receipt"] is None
    assert call("answer", operation=operation, card_id=card["card_id"], **reply)["receipt"] == answered["receipt"]
    assert call("answer", card_id=card["card_id"], **reply)["code"] == "llm.interactive.question_stale"
    assert call("cards")["cards"] == [] and len(p.seen) == 2
    events = call("progress", after_sequence=before["next_sequence"], limit=24)["events"]
    assert any(e.get("answer_source") == "beichen" and e.get("question_id") == card["card_id"] for e in events)
    assert any(e["kind"] == "model.usage" and "cached_input_tokens" in e for e in events)
    assert expected not in json.dumps(events) and all("payload" not in e for e in events)


def test_owner_decision_and_feedback_are_observable_but_not_user_approval(production, clock):
    p = production
    scope, call = _controls(p)
    # A normal Workbench tool supplies a real waiting approval, never a manufactured row.
    definition = {"title": "Fixture", "prompt": "never run", "target": existing(scope),
                  "timing": {"kind": "once", "at_unix_ms": clock.wall + 60_000}, "missed_policy": "latest"}
    p.scripted.append(_workbench_tool_call("workbench.common.schedule-create.v1", {"definition": definition}))
    turn = result(p.pipe.call(_START, {**scope, "text": "Propose this one action.", "request_id": uid()}))
    pending = _pending_schedule_test_approval(p, scope, turn)
    trusted = {"card_approval": "beichen_core"}
    [card] = call("cards", trusted={**trusted, "card_write_access": True})["cards"]
    assert card["card_id"] == pending["approval_id"] and card["can_decide"] and card["kind"] == "approval"
    assert "action_sha256" not in card and "permission_revision" not in card
    args = {"decision": "deny", "card_id": card["card_id"], "reason": "Retain the current setup."}
    assert call("decide", **args, card_approval="beichen_core")["status"] == "rejected"
    assert call("decide", **args, trusted={"card_approval": "human_core"})["status"] == "rejected"
    decision = call("decide", **args, trusted=trusted)
    assert decision["decision"]["status"] == "denied" and decision["decision"]["decision_source"] == "beichen"
    _assert_visible_completion(p.pipe, scope, turn)
    assert args["reason"] in json.dumps(p.seen[-1]["messages"])
    assert call("decide", **args, trusted=trusted)["status"] == "rejected"
    events = call("progress", limit=24)["events"]
    assert call("receipt", action="decide", operation_id=decision["operation_id"])["receipt"] == decision["decision"]
    assert call("receipt", action="decide", operation_id=uid())["receipt"] is None
    assert any(e.get("approval_id") == card["card_id"] and e.get("decision_source") == "beichen"
               and e["status"] == "denied" for e in events)
    assert result(p.pipe.call(_SCHEDULE + "list"))["schedules"] == []


def test_queue_revision_and_exact_receipts_across_control_and_normal_turn(production):
    p = production
    scope, call = _controls(p)
    start = call("send", text="hold physical run")
    p.pipe.service_until(p.started)
    try:
        for text in ("First", "Second"):
            assert call("queue", text=text)["status"] == "observed"
        rows = call("queue_list", limit=1)
        first = rows["next_after"]
        [second] = call("queue_list", after=first)["entries"]
        assert rows["entries"][0]["entry_id"] == first and "_owner" not in second
        revision = rows["revision"]
        for verb, args in (
            ("queue_update", {"entry_id": first, "text": "Updated"}),
            ("queue_reorder", {"entry_ids": [second["entry_id"], first]}),
            ("queue_remove", {"entry_id": second["entry_id"]}),
        ):
            operation = uid()
            response = call(verb, operation=operation, expected_revision=revision, **args)
            assert response["status"] == "observed", response
            assert call("receipt", action=verb, operation_id=operation)["receipt"] == response["receipt"]
            revision += 1
        rows = call("queue_list")
        assert rows["revision"] == revision and [e["text"] for e in rows["entries"]] == ["Updated"]
        assert call("queue_remove", entry_id=first, expected_revision=revision - 1)["status"] == "rejected"
        assert call("resume_queue", expected_revision=revision, entry_id=first,
                    expected_turn_id=start["receipt"]["turn_id"])["status"] == "rejected"
        assert call("queue_remove", expected_revision=revision, entry_id=first)["status"] == "observed"
        assert not call("queue_list")["entries"]
    finally:
        p.release.set()
    _assert_visible_completion(p.pipe, scope, start["receipt"])
    assert len(p.seen) == 1


def test_workbench_runtime_does_not_accept_beichen_arguments_or_cards():
    target = {"project_id": uid(), "conversation_id": uid(), "owner_epoch": 0}
    control = WorkbenchConversationControl(None)
    for action, fields in (("send", {"text": "x", "attachment_ids": [uid()]}),
                           ("receipt", {"action": "answer", "operation_id": uid()}),
                           ("cards", {}), ("answer", {"text": "A", "card_id": uid()}),
                           ("decide", {"decision": "approve", "card_id": uid()})):
        with pytest.raises(FrameworkError):
            control._arguments(action, {**target, **fields})
