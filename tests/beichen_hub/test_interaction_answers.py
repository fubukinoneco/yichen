from __future__ import annotations

import pytest
from pydantic import ValidationError

from core.beichen_hub.capabilities.approval_followup import approved_followup_hashes
from core.beichen_hub.contracts import (
    InteractionDecision, InteractionKind, InteractionResponsePayload, canonical_json_hash, new_run_id, new_wait_id,
)
from core.beichen_hub.information_control.adapters import LegacyInboundEventAdapter
from core.beichen_hub.interaction_answers import parse_confirmation_reply, resolve_input_reply

from .runtime_factories import interaction_event


@pytest.mark.parametrize(("answer", "decision", "feedback"), [
    ("好的。", "accepted", None), ("YES", "accepted", None),
    ("批准，发给原收件人时缩成三点", "accepted", "发给原收件人时缩成三点"),
    ("选A：请把『标题：示例』放在第一行", "accepted", "请把『标题：示例』放在第一行"),
    ("拒绝\n先看实际的费用", "rejected", "先看实际的费用"),
    ("/reject: not today", "rejected", "not today"),
    ("取消", "cancelled", None),
])
def test_exact_confirmation_word_and_optional_annotation(answer, decision, feedback):
    parsed = parse_confirmation_reply(answer)
    assert parsed is not None
    assert parsed.decision == InteractionDecision(decision)
    assert parsed.feedback == feedback


@pytest.mark.parametrize("answer", ["我可能会同意", "请回复同意", "好像可以", "好的？", "旧请求我同意",
                                     "A是第一个", "允许吗？", "同意:", "取消：文字", "approve:" + "x" * 1025])
def test_ambiguous_or_invalid_confirmation_is_not_consumed(answer):
    assert parse_confirmation_reply(answer) is None


def test_answer_options_never_block_free_text():
    options = ["Use the first file", "Leave it pending", "Review later"]
    assert resolve_input_reply("A", options) == options[0]
    assert resolve_input_reply("选 b。", options) == options[1]
    assert resolve_input_reply("C", options[:2]) == "C"
    assert resolve_input_reply("A and B", options) == "A and B"
    assert resolve_input_reply("B", []) == "B"


@pytest.mark.parametrize("raw", ["#1234abcd B", "#1234abcd additional input", "B"])
def test_resolved_supplement_does_not_repeat_the_raw_channel_command(raw):
    event = interaction_event("input:reply", run_id=new_run_id(), interaction_id=new_wait_id(),
                              interaction_kind=InteractionKind.INPUT)
    event = event.model_copy(update={"payload": event.payload.model_copy(update={"reply_text": raw})})
    [part] = LegacyInboundEventAdapter().adapt(event).content
    assert part.text == "additional input" and event.payload.reply_text == raw


def test_normalized_information_keeps_real_answer_and_typed_outcome():
    run_id, interaction_id = new_run_id(), new_wait_id()
    event = interaction_event("approval:reply", run_id=run_id, interaction_id=interaction_id,
                              interaction_kind=InteractionKind.CONFIRMATION)
    payload = InteractionResponsePayload(run_id=run_id, interaction_id=interaction_id,
        interaction_kind=InteractionKind.CONFIRMATION, decision=InteractionDecision.REJECTED,
        decision_feedback=" Not the right file ", reply_text="B：Not the right file")
    normalized = LegacyInboundEventAdapter().adapt(event.model_copy(update={"payload": payload}))
    assert normalized.content[0].text == "B：Not the right file"
    assert normalized.content[1].data["decision"] == "rejected"
    assert normalized.content[1].data["decision_feedback"] == "Not the right file"
    with pytest.raises(ValidationError):
        InteractionResponsePayload(run_id=run_id, interaction_id=interaction_id,
            interaction_kind=InteractionKind.CONFIRMATION, decision=InteractionDecision.CANCELLED,
            decision_feedback="not permitted")


def test_typed_approval_continuation_has_no_generic_hash_bypass():
    original = {"format": "docx", "expected_revision": 6}
    allowed = approved_followup_hashes("beichen.notes.set_default", original, exact_host_plan=False)
    assert tuple(map(canonical_json_hash, [original, {**original, "format": "ycnote"}])) == allowed
    assert canonical_json_hash({**original, "expected_revision": 7}) not in allowed
    assert canonical_json_hash({**original, "workspace": "other"}) not in allowed
    assert approved_followup_hashes("unknown.tool", original, exact_host_plan=False) == ()
    assert approved_followup_hashes("beichen.yichen.invoke_tool", original, exact_host_plan=False) == (
        canonical_json_hash(original),
    )
    raw = {"path": "x", "text": "original"}
    assert approved_followup_hashes("engineering.fs.write_text", raw, exact_host_plan=False) == (canonical_json_hash(raw),)
