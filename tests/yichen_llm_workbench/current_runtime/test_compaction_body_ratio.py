from dataclasses import replace
import json
import logging
import re

import pytest

from core.yichen_llm_workbench.v2.agent_runtime.context import RolloutCheckpoint, estimate_context
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveError
from core.yichen_llm_workbench.v2.agent_runtime.runtime import InteractiveAgentRuntime
from core.yichen_llm_workbench.v2.agent_runtime.window_note import with_window_note
from tests.yichen_llm_workbench.v2.test_interactive_context import (
    FIXED, Journal, archive, checkpoint, coding_limits, compaction_diagnostics, direct_context_driver,
    exchange, journal, plan_for, prepare, rolling_source, uid, verified_limits,
)


def _body_bytes(value):
    return len(value.strip().encode("utf-8"))


def _compact_json(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def _first_hint(request):
    match = re.search(r"Aim for at most (\d+) UTF-8 bytes", request[0][-1]["content"])
    assert match is not None
    return int(match[1])


def test_direct_body_hint_ignores_fixed_inputs_and_keeps_improving_above_target(tmp_path):
    limits = verified_limits(48_000)
    user = ' \nUse destination B, not A. ' + '\u8def\u5f84"\\\n' * 810 + ' \n'
    prior = ' \nNo execution receipt. ' + '\u672a\u77e5\t"\\' * 110 + ' \n'
    kept = "Keep this original bounded instruction verbatim."
    handoff = (
        "Current destination is B, not A. No permission to replay the unresolved action. "
        + "Preserve the qualified finding without claiming an effect. " * 38
    ).strip()
    source_bytes = _body_bytes(user) + _body_bytes(prior)
    soft_target = source_bytes * 15 // 100
    assert soft_target < _body_bytes(handoff) < source_bytes
    inputs = (
        ("base", "Fixed host instruction.", {}, ""),
        ("tools", "Fixed host instruction. " + "S" * 3000, {"tools": [{"type": "function", "function": {
            "name": "schema_canary", "parameters": {"type": "object", "description": "X" * 2400},
        }}]}, ""),
        ("note", "Fixed host instruction.", {}, "note-canary " * 70),
    )
    starts, sources = [], []
    for name, system, parameters, note in inputs:
        opened = Journal(tmp_path / name)
        try:
            old, running = (uid(), uid()), (uid(), uid())
            user_seq = opened.msg(old, "user", user)
            kept_seq = opened.msg(old, "user", kept)
            assistant_seq = opened.msg(old, "assistant", prior)
            opened.event(running, "turn.state", {"state": "running"})
            original, snapshot = opened.raw, opened.snapshot()
            runtime, turn, requests, events = direct_context_driver(opened, running, limits, summary=" \n" + handoff + "\n ")
            turn.spec.codec.native = False
            turn.spec.codec.start = lambda: (system, parameters)
            note_state = "present" if note else "empty"
            turn.binding = replace(turn.binding, read_rollout=lambda: replace(opened.snapshot(),
                window_note=note, window_note_state=note_state))
            fixed = with_window_note([{"role": "system", "content": system}], note_state, note, can_write=False)
            before = estimate_context([*fixed, *snapshot.messages()], parameters, limits=limits).admission_tokens

            with pytest.raises(StopIteration) as completed:
                next(runtime._drive_manual_compaction(turn))

            assert completed.value.value == ("completed", None)
            (request,) = requests  # A missed soft preference is not a retry reason.
            assert _first_hint(request) == soft_target
            records = rolling_source(request)
            assert {row["sequence"]: row["message"]["content"] for row in records} == {
                user_seq: user, kept_seq: kept, assistant_seq: prior,
            }
            wire = _compact_json(request[0])
            assert not any(marker in wire for marker in ("Fixed host instruction", "schema_canary", "note-canary"))
            retained_hint = re.search(r"remain verbatim:\s*(\[[0-9, ]+\])", request[0][-1]["content"])
            assert retained_hint and json.loads(retained_hint[1]) == [kept_seq]
            final = opened.snapshot()
            assert final.checkpoint.payload["summary"] == handoff
            assert final.checkpoint.payload["retained_user_sequences"] == [kept_seq]
            assert opened.raw.startswith(original)
            opened.reopen()
            assert opened.snapshot() == final
            after = estimate_context([*fixed, *final.messages()], parameters, limits=limits).admission_tokens
            assert after < before <= limits.input_limit_tokens
            (done,) = [event for kind, event in events if kind == "compaction.state" and event["state"] == "completed"]
            assert (done["before_tokens"], done["after_tokens"]) == (before, after)
            starts.append(before)
            sources.append(records)
        finally:
            opened.close()

    assert min(starts[1:]) > starts[0]
    assert sources[0] == sources[1] == sources[2]


def test_direct_body_counts_previous_handoff_and_selected_exchange_once(journal):
    limits = verified_limits(20_000)
    old, first_turn, running = (uid(), uid()), (uid(), uid()), (uid(), uid())
    kept = "Original user wording kept exactly, not part of the handoff."
    kept_seq = journal.msg(old, "user", kept)
    journal.msg(old, "assistant", "Superseded initial history. " * 160)
    old_handoff = "Still true from the first checkpoint: \u672a\u77e5. " * 12
    commit = checkpoint(plan_for(journal.snapshot(), limits=limits), old_handoff.strip())
    journal.event(first_turn, "rollout.compacted", commit)
    assert journal.snapshot().checkpoint.payload["retained_user_sequences"] == [kept_seq]

    covered = ' \nSelected detail: ' + '"\\' * 1030 + ' \n'
    covered_seq = journal.msg(old, "assistant", covered)
    commentary = '  Search result requires a check. \u8def\u5f84 \n '
    arguments = {"status": "business-filter", "result_ref": 'literal "\\\u76ee\u5f55', "limit": 5}
    result = {"status": "business-status", "error": "A literal business field", "path": "\u76ee\u5f55\\a"}
    error = {"code": "review_required", "message": "\u9700\u68c0\u67e5\nStop."}
    commentary_item = uid()
    journal.msg(old, "assistant", commentary, item=commentary_item)
    call, answer = exchange("host-call-canary", text=commentary)
    call["tool_calls"][0]["function"]["arguments"] = json.dumps(arguments, indent=4)
    answer["content"] = json.dumps({"surface": "model", "result_ref": "host-result-canary", "status": "failed",
        "disposition": "error", "executed": True, "effect": "read", "outcome_known": True,
        "result": result, "error": error}, indent=4)
    exchange_seq = archive(journal, old, [call, answer], replacements=(commentary_item,))
    tail = "Eligible but not selected by the summary input budget: " + '"\\' * (limits.input_limit_tokens // 10)
    tail_seq = journal.msg(old, "assistant", tail)
    journal.event(running, "turn.state", {"state": "running"})
    runtime, turn, requests, _ = direct_context_driver(journal, running, limits)
    original, source = journal.raw, journal.snapshot()

    final, history, _, changed = prepare(runtime, turn, source, FIXED, [], {}, manual=True)

    assert changed
    (request,) = requests
    records = rolling_source(request)
    assert [row["sequence"] for row in records if "sequence" in row] == [kept_seq, covered_seq, exchange_seq]
    (previous,) = [row for row in records if row["kind"] == "previous_checkpoint"]
    assert previous["summary"] == old_handoff.strip()
    assert records[-1]["exchange"]["result"]["result_ref"] == "host-result-canary"
    expected = sum(map(_body_bytes, (covered, old_handoff, commentary, *map(_compact_json, (arguments, result, error)))))
    assert _first_hint(request) == expected * 15 // 100
    assert final.checkpoint.payload["previous_checkpoint_id"] == commit["checkpoint_id"]
    assert final.checkpoint.payload["covered_sequences"] == [covered_seq, exchange_seq]
    assert final.checkpoint.payload["retained_user_sequences"] == [kept_seq]
    assert final.entries[-1].sequence == tail_seq and history[-1]["content"] == tail
    assert journal.raw.startswith(original)


def test_direct_wire_no_gain_is_not_committed_when_body_and_wire_bytes_shrink(journal, caplog):
    caplog.set_level(logging.DEBUG, logger=InteractiveAgentRuntime.__module__)
    limits = coding_limits()
    # Compare the same assembled wire in bytes and in the conservative three-byte unit.
    byte_limits = replace(limits, route_window_tokens=limits.planning_window_tokens)
    running = uid(), uid()
    earlier = "A" * 1200
    journal.msg((uid(), uid()), "assistant", earlier)
    journal.event(running, "turn.state", {"state": "running"})
    original, source = journal.raw, journal.snapshot()

    def assembled(fixed, history, estimator):
        return estimate_context([*fixed, *history], {}, limits=estimator).admission_tokens

    def projected(text):
        return [RolloutCheckpoint(0, {"summary": text}).message()]

    body = "A" * (assembled((), source.messages(), byte_limits) - assembled((), projected(""), byte_limits) - 1)
    assert 0 < _body_bytes(body) < _body_bytes(earlier)
    assert assembled((), projected(body), byte_limits) + 1 == assembled((), source.messages(), byte_limits)
    varied_padding = ([{"role": "system", "content": "System" + "x" * n}] for n in range(3))
    fixed = next(candidate for candidate in varied_padding
        if assembled(candidate, source.messages(), limits) == assembled(candidate, projected(body), limits))
    runtime, turn, requests, events = direct_context_driver(journal, running, limits, summary=body)

    with pytest.raises(InteractiveError, match="compaction_failed"):
        prepare(runtime, turn, source, fixed, [], {}, manual=True)

    assert len(requests) == 2 and requests[0][0][:2] == requests[1][0][:2]
    rejected = [row for row in compaction_diagnostics(caplog) if row["phase"] == "candidate_rejected"]
    assert len(rejected) == 2 and all(row["no_net_gain"] and not row["ceiling_exceeded"] for row in rejected)
    assert not any(kind == "rollout.compacted" for kind, _ in events)
    assert journal.raw.startswith(original) and journal.snapshot().checkpoint is None


def test_direct_checkpoint_byte_limit_rewrites_without_truncating_candidate(journal, caplog):
    caplog.set_level(logging.DEBUG, logger=InteractiveAgentRuntime.__module__)
    old, running = (uid(), uid()), (uid(), uid())
    for index in range(3):
        journal.msg(old, "assistant", f"Prior detail {index}. " + "x" * 14_000)
    journal.event(running, "turn.state", {"state": "running"})
    limits = verified_limits(64_000)
    oversized = "r" * (32 * 1024 + 1)
    final_text = "\u672a\u6279\u51c6: Do not replay the unresolved action; verified route is B."
    original, source = journal.raw, journal.snapshot()
    would_be = RolloutCheckpoint(0, {"summary": oversized}).message()
    assert estimate_context([*FIXED, would_be], {}, limits=limits).admission_tokens < estimate_context(
        [*FIXED, *source.messages()], {}, limits=limits).admission_tokens < limits.input_limit_tokens
    replies = iter((oversized, " \n" + final_text + "\n "))
    runtime, turn, requests, _ = direct_context_driver(journal, running, limits, summary=lambda _: next(replies))

    final, _, _, changed = prepare(runtime, turn, source, FIXED, [], {}, manual=True)

    assert changed and len(requests) == 2 and requests[0][0][:2] == requests[1][0][:2]
    (rejected,) = [row for row in compaction_diagnostics(caplog) if row["phase"] == "candidate_rejected"]
    assert rejected["reason"] == "summary_byte_limit" and rejected["candidate_summary_bytes"] == 32 * 1024 + 1
    assert final.checkpoint.payload["summary"] == final_text and journal.raw.startswith(original)
