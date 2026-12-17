"""The authorized Beichen host uses the normal card owner, not a renderer approval."""

from concurrent.futures import Future

import pytest

from core.conversation_framework import FrameworkActor, FrameworkError, ToolCapability
from core.conversation_framework import owner as card_owner
from core.conversation_framework.local_history import local_history_ref
from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF
from core.yichen_llm_workbench.v2.agent_runtime.contracts import (
    QUEUE_RECEIPT, QUESTION_STALE, InteractiveError, InteractiveHardDenial, InteractiveReviewInputs,
    QuestionPrompt, QuestionReply, TurnRequest,
)
from core.yichen_llm_workbench.v2.agent_runtime.queue import queue_event
from core.yichen_llm_workbench.v2.conversations.history import HistoryWriteUnknown
from tests.conversation_framework import test_scope_grants as native_scope
from tests.conversation_framework.test_scope_grants import local as native
from tests.yichen_llm_workbench.test_conversation_framework import (
    MODEL, REVIEW_MODEL, TOOL, Host, pending_event, resolve, scope, start, uid,
)


def _target(host, row):
    return (host.actor, *host.owner._session(host.actor, **scope(row), right="read"))


def _decide(host, row, card_id, **values):
    return host.owner._resolve_beichen_approval(*_target(host, row), **{
        "card_id": card_id, "decision": "approve", "core": False, "reason": None,
        "fresh": lambda: True, "operation_id": uid(), **values,
    })


def _turn(row):
    return {key: row[key] for key in ("turn_id", "turn_epoch")}


def _promotion(saved, submitter, turn):
    record = {"entry_id": uid(), "turn_id": uid(), "turn_epoch": turn["turn_epoch"], "text": "queued instruction",
              "model_option_ref": None, "attachment_ids": [], "_owner": {"subject_id": saved.subject_id,
                  "owner_epoch": saved.owner_epoch, "revision": saved.authority_revision}}
    queue = saved.read_queue()
    saved.append_event(uid(), "queue.state", queue_event(queue, [*queue["entries"], record], paused=False, record=record))
    before = submitter.read_queue()
    receipt = {**turn, "request_id": uid(), "request_sha256": "b" * 64, "revision": before["revision"] + 1,
               "entry_id": record["entry_id"], "action": "queue.start", "disposition": "queued"}
    remaining = [item for item in before["entries"] if item["entry_id"] != record["entry_id"]]
    payload = queue_event(before, remaining, paused=before["paused"], receipt=receipt,
                          receipt_subject=submitter.subject_id, promotion=record)
    return payload, receipt, before, record["text"]


@pytest.fixture
def host(tmp_path):
    local = Host(tmp_path, tool_options=lambda: (TOOL, AGENT_DESCRIPTOR_REF), policy_capability=lambda *args:
        ToolCapability("approvable", preview={"target": args[-1]["target"], "effect": {"name": "read"}},
                       requires_human_approval=args[-1].get("needs_core", False)))
    try:
        yield local
    finally:
        local.owner.close()


def test_scope_core_gate_and_native_settlement_feedback(host):
    row, unrelated = host.create(), host.create()
    owner = host.owner
    binding = owner.issue_binding(**scope(row))
    turn = start(binding)
    ordinary_args = {"target": "ordinary", "hidden": "not in the owner preview"}
    gated_args = {"target": "restricted", "needs_core": True}
    ordinary = binding.authorize_tool_with_explanation(TOOL, ordinary_args, "Exact target only")
    gated = binding.authorize("tool", TOOL, gated_args)
    first, hard = owner._beichen_cards(*_target(host, row), core=False)
    assert _turn(first) == _turn(hard) == _turn(turn)
    assert first["kind"] == hard["kind"] == "approval"
    assert first["preview"] == {"target": "ordinary", "effect": {"name": "read"}, "model_explanation": "Exact target only"}
    assert not {"action_sha256", "permission_revision", "_beichen_operation_id"} & first.keys()
    assert first["can_decide"] and not first["requires_core"] and not hard["can_decide"] and hard["requires_core"]
    first["preview"]["effect"]["name"] = "mutated projection"
    assert owner._beichen_cards(*_target(host, row), core=True)[0]["preview"]["effect"] == {"name": "read"}
    assert owner._beichen_cards(*_target(host, row), core=True)[1]["can_decide"]

    with pytest.raises(FrameworkError, match=r"\.approval_denied$"):
        _decide(host, unrelated, first["card_id"])
    for decision in ("approve", "deny"):
        with pytest.raises(FrameworkError, match=r"\.beichen_control_core_approval_required$"):
            _decide(host, row, hard["card_id"], decision=decision)
    with pytest.raises(FrameworkError, match=r"\.beichen_control_denied$"):
        _decide(host, row, first["card_id"], fresh=lambda: False)
    with pytest.raises(FrameworkError, match=r"\.beichen_control_request_invalid$"):
        _decide(host, row, first["card_id"], reason="x" * 481)
    assert not ordinary.decision.done() and not gated.decision.done()

    approval_operation = uid()
    receipt = _decide(host, row, first["card_id"], reason="Check the output structure.", operation_id=approval_operation)
    assert receipt == {"card_id": first["card_id"], **_turn(turn), "status": "approved", "decision_source": "beichen"}
    feedback = ordinary.approval_feedback()
    assert ordinary.decision.result(1) is True and not ordinary.consume()
    assert feedback.text == "Beichen (not the human user): Check the output structure."
    feedback.sample_received()
    resampled = binding.authorize("tool", TOOL, ordinary_args)
    assert resampled.decision is ordinary.decision and resampled.consume() and not resampled.consume()

    denial_operation = uid()
    assert _decide(host, row, hard["card_id"], decision="deny", core=True, reason="Do not retry.",
                   operation_id=denial_operation)["status"] == "denied"
    assert gated.denial_feedback() == "Beichen (not the human user): Do not retry."
    assert gated.decision.result(1) is False and not gated.consume()
    assert isinstance(binding.authorize("tool", TOOL, gated_args), InteractiveHardDenial)
    with pytest.raises(FrameworkError, match=r"\.approval_denied$"):
        _decide(host, row, hard["card_id"], operation_id=denial_operation, core=True)
    assert not owner._beichen_cards(*_target(host, row), core=True)

    raw = owner._history.read(scope(row)["conversation_id"]).events
    settled = [event["payload"] for event in raw if event["kind"] == "approval.resolved"]
    assert [event["status"] for event in settled] == ["approved", "consumed", "denied"]
    assert [event.get("_beichen_operation_id") for event in settled] == [approval_operation, None, denial_operation]
    public = owner.read_events(**scope(row))["events"]
    assert all("_beichen_operation_id" not in event["payload"] for event in public)
    assert [event["payload"].get("decision_source") for event in public if event["kind"] == "approval.resolved"] == [
        "beichen", None, "beichen",
    ]


def test_child_approval_belongs_to_original_root_but_child_inherits_no_card_entry(host):
    row = host.create()
    owner = host.owner
    sponsor = owner.issue_binding(**scope(row), _control_current=lambda: True, _beichen_cards=True)
    root_turn = start(sponsor)
    launched = []

    def launch(child, request):
        receipt = {"request_id": request.request_id, "request_sha256": "c" * 64, "turn_id": uid(), "turn_epoch": uid(),
            "action": "start", "disposition": "accepted", "model_option_ref": MODEL, "text": request.text}
        child.append_event(uid(), "turn.command", receipt)
        child.transition(receipt["turn_id"], "queued")
        child.transition(receipt["turn_id"], "running")
        launched.append((child, receipt))
        return receipt

    owner.execute_agent_effect(sponsor, root_turn["turn_id"], uid(), {"action": "spawn", "text": "read fixture"}, launch=launch)
    [(child, child_turn)] = launched
    assert child.resolve_question_reply is None and child._queue_promotion is None
    approval = child.authorize("tool", TOOL, {"target": "child request", "needs_core": True})
    [card] = owner._beichen_cards(*_target(host, row), core=True)
    assert card["lane_agent_uid"] == child.agent_uid and card["parent_turn_id"] == root_turn["turn_id"]
    assert _turn(card) == _turn(child_turn)
    assert _decide(host, row, card["card_id"], core=True)["status"] == "approved"
    assert approval.approval_feedback() is None and approval.consume() and not approval.consume()


@pytest.mark.parametrize("end", ["expired", "lost-acknowledgement"])
def test_stale_and_uncertain_approval_fail_closed(host, monkeypatch, end):
    row = host.create()
    owner = host.owner
    binding = owner.issue_binding(**scope(row))
    start(binding)
    approval = binding.authorize("tool", TOOL, {"target": "exact"})
    request = pending_event(host, row)
    card_id, operation_id = request["approval_id"], uid()
    if end == "expired":
        pending = owner._approvals[card_id]
        monkeypatch.setattr(card_owner, "monotonic", lambda: pending.deadline + 1)
        with pytest.raises(FrameworkError, match=r"\.approval_expired$"):
            _decide(host, row, card_id, operation_id=operation_id)
        with pytest.raises(FrameworkError, match=r"\.approval_expired$"):
            resolve(host, row, request)
    else:
        append = owner._history.append

        def lose_after_publish(conversation_id, **event):
            result = append(conversation_id, **event)
            if event["kind"] == "approval.resolved":
                raise HistoryWriteUnknown(conversation_id, result["sequence"], event["event_id"])
            return result

        monkeypatch.setattr(owner._history, "append", lose_after_publish)
        with pytest.raises(FrameworkError, match=r"\.approval_result_unknown$"):
            _decide(host, row, card_id, operation_id=operation_id)
        with pytest.raises(FrameworkError, match=r"\.history_result_unknown$"):
            _decide(host, row, card_id, operation_id=operation_id)
    assert approval.decision.result(1) is False and not approval.consume()
    [event] = [item["payload"] for item in owner._history.read(scope(row)["conversation_id"]).events
               if item["kind"] == "approval.resolved"]
    assert event.get("_beichen_operation_id") == (operation_id if end != "expired" else None)


def test_auto_review_only_enters_private_card_projection_after_escalation(tmp_path):
    reviewer = Future()
    host = Host(tmp_path, tool_options=lambda: (TOOL,), policy_capability=lambda *_:
                ToolCapability("approvable", preview={"target": "automatic"}, review_risk="medium"),
                approval_model_ref=lambda *_: REVIEW_MODEL, review_action=lambda *_: reviewer)
    try:
        row = host.create(mode="auto_review")
        owner = host.owner
        binding = owner.issue_binding(**scope(row))
        start(binding)
        approval = binding.authorize("tool", TOOL, {})
        original = pending_event(host, row)
        assert not owner._beichen_cards(*_target(host, row), core=True)
        with pytest.raises(FrameworkError, match=r"\.approval_denied$"):
            _decide(host, row, original["approval_id"], core=True)
        reviewer.set_result(False)
        [escalated] = owner._beichen_cards(*_target(host, row), core=False)
        assert escalated["card_id"] == original["approval_id"] and escalated["reason_code"] == "review_escalated"
        assert escalated["can_decide"] and not escalated["requires_core"]
        assert _decide(host, row, escalated["card_id"])["status"] == "approved" and approval.consume()
    finally:
        host.owner.close()


@pytest.mark.parametrize("option_id", ["b", None], ids=["choice", "free-text"])
def test_question_is_current_owner_only_and_checked_twice(host, option_id):
    row = host.create()
    owner = host.owner
    native_current = [True]
    control = {"_control_current": lambda: native_current[0]}
    binding = owner.issue_binding(**scope(row), **control, _beichen_cards=True)
    standard = owner.issue_binding(**scope(row))
    assert standard.resolve_question_reply is not None
    assert owner.issue_binding(**scope(row), **control).resolve_question_reply is None
    with pytest.raises(FrameworkError, match=r"\.beichen_control_denied$"):
        owner.issue_binding(**scope(row), _beichen_cards=True)

    original = start(binding)
    question = QuestionPrompt(prompt="What should the output contain?", options=["Report", "Checklist"]).notice(uid())
    binding.transition(original["turn_id"], "completed")
    binding.append_event(uid(), "turn.state", {**_turn(original), "state": "completed",
        "final_item_id": question["question_id"], "workbench_question": question})
    [card] = owner._beichen_cards(*_target(host, row), core=False)
    assert card == {"kind": "question", "card_id": question["question_id"], **_turn(original), "can_decide": True,
        "requires_core": False, "prompt": question["prompt"], "options": question["options"]}
    actor, project, current = _target(host, row)
    with pytest.raises(FrameworkError, match=r"\.session_denied$"):
        owner._beichen_cards(actor, project, current.model_copy(update={"owner_epoch": current.owner_epoch + 1}), core=True)
    host.login(FrameworkActor("not-the-owner", actor.workspace_id, core_admin=True))
    with pytest.raises(FrameworkError, match=r"\.session_denied$"):
        owner._beichen_cards(*_target(host, row), core=True)
    host.login(actor)

    reply = QuestionReply(question_id=card["card_id"], **_turn(card), option_id=option_id)
    supplied = "" if option_id else "A list of open questions"
    expected = "Checklist" if option_id else supplied
    with pytest.raises(InteractiveError, match=QUESTION_STALE):
        binding.resolve_question_reply(reply.model_copy(update={"turn_epoch": uid()}), supplied)
    assert binding.resolve_question_reply(reply, supplied) == expected
    answer = {"request_id": uid(), "request_sha256": "b" * 64, "turn_id": uid(), "turn_epoch": uid(),
              "action": "start", "disposition": "accepted", "question_reply": reply.model_dump(exclude_none=True),
              "text": expected}
    with pytest.raises(FrameworkError, match=r"\.event_invalid$"):
        standard.append_event(uid(), "turn.command", {**answer, "answer_source": "beichen"})
    if option_id:
        with pytest.raises(InteractiveError, match=QUESTION_STALE):
            binding.append_event(uid(), "turn.command", {**answer, "text": "not the selected label"})
    native_current[0] = False
    with pytest.raises(InteractiveError, match=QUESTION_STALE):
        binding.append_event(uid(), "turn.command", answer)
    assert binding.lookup_receipt(answer["request_id"]) is None
    native_current[0] = True
    binding.append_event(uid(), "turn.command", answer)
    assert binding.lookup_receipt(answer["request_id"]) == {**answer, "answer_source": "beichen"}
    assert not owner._beichen_cards(*_target(host, row), core=False)
    with pytest.raises(InteractiveError, match=QUESTION_STALE):
        standard.resolve_question_reply(reply, supplied)


def test_queue_promotion_reuses_owner_receipt_but_not_direct_user_intent(host):
    row = host.create()
    owner = host.owner
    scope_args = scope(row)
    direct = owner.issue_binding(**scope_args)
    turn = _turn(start(direct))
    current = [True]
    controls = {"_control_current": lambda: current[0]}
    saved = owner.issue_binding(**scope_args, **controls, _beichen_cards=True)
    submitter = owner.issue_binding(**scope_args, **controls, _beichen_cards=True)
    unqualified = owner.issue_binding(**scope_args, **controls)
    assert unqualified._queue_promotion is None
    promotion, receipt, before, queued_text = _promotion(saved, submitter, turn)

    with pytest.raises(InteractiveError, match=r"\.scope_denied$"):
        submitter._queue_promotion(direct, unqualified, **turn, model_ref=MODEL, write=None)
    with pytest.raises(InteractiveError, match=r"\.queue_steer_policy_changed$"):
        submitter._queue_promotion(direct, saved, **turn, model_ref="other-route", write=None)
    current[0] = False
    for action in ("queue.start", "queue.update", "queue.remove", "queue.reorder"):
        assert submitter.authorize(action, None, None) is False and direct.authorize(action, None, None) is True
    with pytest.raises(FrameworkError, match=r"\.beichen_control_denied$"):
        submitter._queue_promotion(direct, saved, **turn, model_ref=MODEL, write=(uid(), promotion))
    assert submitter.read_queue() == before
    current[0] = True
    assert submitter._queue_promotion(direct, saved, **turn, model_ref=MODEL, write=(uid(), promotion)) > 0
    assert submitter._queue_promotion(direct, saved, **turn, model_ref=MODEL, write=None) is True
    observed = owner.read_operation_receipt(QUEUE_RECEIPT, TurnRequest(**scope_args, request_id=receipt["request_id"]))
    assert observed == {**receipt, "promotion": {"text": queued_text, "status": "pending"}}
    assert owner._scope_grant_steers[direct.agent_uid] == turn["turn_id"]
    evidence = InteractiveReviewInputs(**turn, messages=((direct, "human text"), (saved, queued_text)), complete=True)
    assert owner._review_user_intent(owner._issued[direct], evidence, **turn).messages == ("human text",)
    assert owner._review_user_intent(owner._issued[saved], evidence, **turn) is None


@pytest.mark.parametrize("direct_only_tool", [True, False], ids=["unequal-ceilings", "delegated-fences"])
def test_native_queue_promotion_preserves_original_tool_caps_and_fences_delegated_text(native, tmp_path, direct_only_tool):
    gateway, open_host = native
    archive = native_scope.archive_in(tmp_path / "remembered")
    scoped_tool = native_scope.REFS["list_zip"]
    with open_host() as owner:
        # Test the host-command authorization fence without a command runner.
        owner._engineering.host_commands = object()
        owner._tool_options = lambda: (scoped_tool, local_history_ref()) if direct_only_tool else (scoped_tool,)
        target, direct = native_scope.session(owner, native_scope.project(owner)["project_id"])
        native_scope.grant(owner, gateway, target, archive.parent)
        with owner.invocation(native_scope.packet("llm.interactive.model_options", target)):
            beichen = owner.issue_binding(**target, _control_current=lambda: True, _beichen_cards=True)
        turn = _turn(start(direct))
        args = {"path": str(archive)}
        assert direct.authorize("tool", scoped_tool, args) is True
        assert beichen.authorize("tool", scoped_tool, args) is False
        direct_context = owner._issued[direct]
        assert owner._local_host_command_context(direct_context)
        assert not owner._local_host_command_context(owner._issued[beichen])

        if direct_only_tool:
            assert set(beichen.tool_refs) < set(direct.tool_refs)
            payload, _, _, _ = _promotion(direct, beichen, turn)
            assert beichen._queue_promotion(direct, direct, **turn, model_ref=MODEL, write=(uid(), payload)) > 0
            payload, _, before, _ = _promotion(beichen, beichen, turn)
            with pytest.raises(InteractiveError, match=r"\.queue_steer_policy_changed$"):
                beichen._queue_promotion(direct, beichen, **turn, model_ref=MODEL, write=(uid(), payload))
            assert beichen.read_queue() == before and direct.authorize("tool", scoped_tool, args) is True
            assert owner._host_command_steering_clear(direct_context)
        else:
            assert beichen.tool_refs == direct.tool_refs
            payload, _, _, _ = _promotion(beichen, beichen, turn)
            assert beichen._queue_promotion(direct, beichen, **turn, model_ref=MODEL, write=(uid(), payload)) > 0
            assert direct.authorize("tool", scoped_tool, args) is False
            assert not owner._host_command_steering_clear(direct_context)
