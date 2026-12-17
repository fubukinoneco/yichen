"""Exercise private clarifications across the native Workbench and provider wire."""

import json
from time import monotonic, sleep
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework import FrameworkActor
from core.conversation_framework.native_host import NATIVE_INVOKE
from core.conversation_framework.session_history import READ_SESSION_HISTORY, SessionHistory, SessionHistoryRequest
from core.yichen_llm_workbench.v2.agent_runtime.codec import InteractiveCodec
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveError, QUESTION_STALE, QuestionPrompt, QuestionReply
from tests.conversation_framework.test_local_history import _MODEL, conversation
from tests.yichen_llm_workbench.test_conversation_framework import Host, WORKSPACE, scope as session_scope, start
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


_START = "llm.interactive.turn.start"
_ASK = "workbench_ask_user"
_QUESTION = "Which output format should I prepare?"
_OPTIONS = ["Plain text", "Go ahead with Markdown"]


def _answer(text="I have enough information."):
    return httpx.Response(200, json={"choices": [{"message": {"content": text}, "finish_reason": "stop"}]})


def _ask(wire):
    arguments = {"prompt": _QUESTION, "options": _OPTIONS}
    if not wire.get("tools"):
        assert wire["response_format"] == {"type": "json_object"}
        assert _ASK in wire["messages"][0]["content"]
        return _answer(json.dumps({"tool": {"name": _ASK, "arguments": arguments}}))
    [function] = [tool["function"] for tool in wire["tools"] if tool["function"]["name"] == _ASK]
    assert function["parameters"]["properties"]["options"]["maxItems"] == 3
    return httpx.Response(200, json={"choices": [{"message": {"content": "", "tool_calls": [{
        "id": "clarification", "type": "function", "function": {"name": _ASK,
        "arguments": json.dumps(arguments)},
    }]}, "finish_reason": "tool_calls"}]})


def _native_start(c, scope, *, request_id=None, **payload):
    return _call(c.runtime, NATIVE_INVOKE, {
        "owner_person_id": "person-id", "subject_id": "local-user", "workspace_id": "history-workspace", "identity_epoch": "1",
        "operation": _START, "payload": {**scope, "request_id": request_id or uuid4().hex, "model_option_ref": _MODEL, **payload},
    })


def _wait_start(c, scope, *, request_id, **payload):
    # A completed event can precede the worker's brief final release. A busy
    # rejection is known not to have accepted this exact command.
    deadline = monotonic() + 3
    while True:
        reply = _native_start(c, scope, request_id=request_id, **payload)
        if reply.failure is None or reply.failure[0] != "llm.interactive.turn_busy" or monotonic() >= deadline:
            return reply
        sleep(0.01)


@pytest.mark.parametrize(("conversation", "selected"), [
    pytest.param(("tool_calling",), True, id="native-option"),
    pytest.param(("structured_output",), False, id="queued-structured-free"),
], indirect=["conversation"])
def test_clarification_is_a_completed_turn_and_resolved_answer_is_one_user_turn(conversation, selected):
    c = conversation
    scope, owner_scope = c.session("Clarification")
    c.scripts.append(_ask)
    # Exercise both the ordinary sender and the queue's original binding.
    operation = _START if selected else "llm.interactive.turn.queue"
    initial = c.native(operation, **scope, request_id=uuid4().hex, model_option_ref=_MODEL,
                       text="Prepare a result", question_ui=True)
    terminal, events = c.events(scope, initial["turn_id"], "turn.state")
    assert terminal["state"] == "completed"
    question = terminal["workbench_question"]
    assert question == {"question_id": terminal["final_item_id"], "prompt": _QUESTION,
                        "options": [{"option_id": key, "label": label} for key, label in zip("ab", _OPTIONS)]}
    assert "_question_owner" not in terminal
    assert not any(event["kind"] in {"approval.requested", "rollout.exchange"} for event in events)
    assert [event["payload"]["text"] for event in events if event["kind"] == "item.completed"
            and event["payload"].get("item_type") == "assistant_message"] == [_QUESTION]
    # A freshly opened, minimal suffix still carries the owner-fenced question.
    state = c.native(READ_SESSION_HISTORY, **owner_scope, mode="current", limit=1)["window_state"]
    assert state["terminal"]["payload"]["workbench_question"] == question
    ref = {"question_id": question["question_id"], "turn_id": terminal["turn_id"], "turn_epoch": terminal["turn_epoch"]}
    supplied = "" if selected else "Make a small HTML file instead."
    if selected:
        ref["option_id"] = "b"
    expected = _OPTIONS[1] if selected else supplied

    wrong, _ = c.session("Different conversation")
    stale = _native_start(c, wrong, text=supplied, question_reply=ref)
    assert stale.failure and stale.failure[0] == QUESTION_STALE
    for field in ("question_id", "turn_id", "turn_epoch"):
        stale = _native_start(c, scope, text=supplied, question_reply={**ref, field: uuid4().hex})
        assert stale.failure and stale.failure[0] in {QUESTION_STALE, "llm.interactive.turn_busy"}
    if selected:
        for payload in ({"text": "substitute this", "question_reply": ref},
                        {"text": "", "question_reply": {**ref, "option_id": "c"}}):
            invalid = _wait_start(c, scope, request_id=uuid4().hex, **payload)
            assert invalid.failure is not None

    def confirm_answer(wire):
        messages = wire["messages"]
        assert any(item["role"] == "assistant" and item["content"] == _QUESTION for item in messages)
        assert messages[-1] == {"role": "user", "content": expected}
        assert "not as a tool approval" in messages[0]["content"]
        assert not any("tool_calls" in item or item["role"] == "tool" for item in messages)
        return _answer() if selected else _answer(json.dumps({"text": "I have enough information."}))

    c.scripts.append(confirm_answer)
    request = uuid4().hex
    reply = _wait_start(c, scope, request_id=request, text=supplied, question_reply=ref)
    assert reply.failure is None, reply.failure
    receipt = reply.completed
    assert receipt["text"] == expected and receipt["question_reply"] == ref
    assert _native_start(c, scope, request_id=request, text=supplied, question_reply=ref).completed == receipt
    conflict = _native_start(c, scope, request_id=request, text="another answer", question_reply={
        key: value for key, value in ref.items() if key != "option_id"})
    assert conflict.failure and conflict.failure[0] == "llm.interactive.request_conflict"
    rejected = _native_start(c, scope, text=supplied, question_reply=ref)
    assert rejected.failure and rejected.failure[0] == QUESTION_STALE
    terminal, events = c.events(scope, receipt["turn_id"], "turn.state")
    assert terminal["state"] == "completed" and "workbench_question" not in terminal
    assert not any(event["kind"] == "approval.requested" for event in events)
    assert all(event["version"] == 1 for event in events)
    assert len(c.wires) == 2
    state = c.native(READ_SESSION_HISTORY, **owner_scope, mode="current", limit=1, receipt_ids=[request])["window_state"]
    assert state["receipts"][0]["receipt"] == receipt
    raw = c.runtime._interactive_framework._history.read(scope["conversation_id"]).events
    written_question, written_answer = [
        event for event in raw if {"workbench_question", "question_reply"} & event["payload"].keys()
    ]
    assert written_question["payload"]["workbench_question"] == question
    assert written_answer["payload"]["question_reply"] == ref
    assert written_question["version"] == written_answer["version"] == 2
    assert written_question["payload"]["_question_owner"] == written_answer["payload"]["_question_owner"]


def test_ordinary_legacy_turn_does_not_enable_new_model_function(conversation):
    c = conversation
    scope, _ = c.session("Legacy")

    def legacy(wire):
        assert _ASK not in {tool["function"]["name"] for tool in wire.get("tools", [])}
        return _answer()

    c.scripts.append(legacy)
    assert c.events(scope, c.start(scope, "ordinary question"), "turn.state")[0]["state"] == "completed"


def test_cold_question_and_answer_receipt_remain_owned_by_original_subject(tmp_path):
    host = Host(tmp_path)
    requester = host.actor
    other = FrameworkActor("other-reader", WORKSPACE, features=frozenset({"session.read", "session.send"}))
    try:
        row = host.create()
        target = session_scope(row)
        host.owner.set_grant(**target, subject_id=other.subject_id, rights=frozenset({"read", "send"}),
                             expected_revision=row["revision"], registered_actor=other)
        binding = host.owner.issue_binding(**target)
        started = start(binding)
        turn = {key: started[key] for key in ("turn_id", "turn_epoch")}
        item_id = uuid4().hex
        question = QuestionPrompt(prompt=_QUESTION, options=_OPTIONS).notice(item_id)
        binding.append_event(uuid4().hex, "item.completed", {**turn, "item_id": item_id,
            "item_type": "assistant_message", "text": _QUESTION})
        binding.transition(turn["turn_id"], "completed")
        binding.append_event(uuid4().hex, "turn.state", {
            **turn, "state": "completed", "final_item_id": item_id, "workbench_question": question,
        })
        ref = QuestionReply(question_id=item_id, option_id="b", **turn)
        host.owner.close()
        host.reopen()

        def window(*ids):
            return SessionHistory(host.owner).read(SessionHistoryRequest(
                **target, owner_epoch=row["owner_epoch"], mode="current", receipt_ids=list(ids)))["window_state"]

        assert window()["terminal"]["payload"]["workbench_question"] == question
        host.login(other)
        assert "workbench_question" not in window()["terminal"]["payload"]
        assert host.owner.issue_binding(**target).resolve_question_reply is None
        host.login(requester)
        binding = host.owner.issue_binding(**target)
        assert binding.resolve_question_reply(ref, "") == _OPTIONS[1]
        answer = {"request_id": uuid4().hex, "request_sha256": "b" * 64, "turn_id": uuid4().hex,
                  "turn_epoch": uuid4().hex, "action": "start", "disposition": "accepted",
                  "question_reply": ref.model_dump(), "text": _OPTIONS[1]}
        binding.append_event(uuid4().hex, "turn.command", answer)
        assert window(answer["request_id"])["receipts"][0]["receipt"] == answer
        host.login(other)
        assert window(answer["request_id"])["receipts"][0] == {
            "request_id": answer["request_id"], "receipt": None, "missing": False,
        }
    finally:
        host.owner.close()


def test_question_codec_requires_a_complete_single_proposal_and_keeps_plain_routes():
    question = {"prompt": _QUESTION, "options": _OPTIONS}
    proposal = {"tool": {"name": _ASK, "arguments": question}}
    codec = InteractiveCodec((), native=False, responses=False, structured=True)
    codec.enable_questions()
    system, parameters = codec.start()
    assert _ASK in system and parameters["response_format"] == "json_object"
    reply = codec.decode({"text": json.dumps(proposal)})
    assert reply.question.prompt == _QUESTION and reply.text == _QUESTION and reply.tool is None
    proposal["tool"]["arguments"] = {**question, "approval": "yes"}
    with pytest.raises(InteractiveError, match="question_arguments"):
        codec.decode({"text": json.dumps(proposal)})
    assert codec.decode({"text": json.dumps(proposal), "finish_reason": "length"}).question is None
    proposal["tool"]["arguments"] = {**question, "options": ["hidden\x7fcontrol"]}
    with pytest.raises(InteractiveError, match="question_arguments"):
        codec.decode({"text": json.dumps(proposal)})

    plain = InteractiveCodec((), native=False, responses=False, structured=False)
    plain.enable_questions()
    assert plain.start()[1] == {} and plain.decode({"text": "still plain"}).text == "still plain"
