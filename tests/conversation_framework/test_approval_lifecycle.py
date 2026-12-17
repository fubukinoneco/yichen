from __future__ import annotations

import json
from threading import Event
from time import monotonic

import httpx
import pytest

from core.conversation_framework import FrameworkActor, FrameworkError, ToolCapability
from core.conversation_framework import owner as approval_owner
from core.conversation_framework.native_host import NATIVE_INVOKE
from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF
from core.yichen_llm_workbench.v2.conversations.history import HistoryError
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.test_conversation_framework import Host, TOOL, pending_event, resolve, scope, start, uid
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


def _begin_approval(host, row):
    binding = host.owner.issue_binding(**scope(row))
    turn = start(binding)
    return binding, turn, binding.authorize("tool", TOOL, {})


@pytest.mark.parametrize(("end", "status", "reason"), [
    ("expired", "expired", "approval_expired"),
    ("revoked", "invalidated", "approval_invalidated"),
    ("cancelling", "invalidated", "approval_stopped"),
    ("terminal", "invalidated", "approval_stopped"),
])
def test_abandoned_approval_releases_capacity_and_only_exact_proof_gets_reason(tmp_path, monkeypatch, end, status, reason):
    clock = [monotonic()]
    monkeypatch.setattr(approval_owner, "monotonic", lambda: clock[0])
    monkeypatch.setattr(approval_owner, "_APPROVAL_LIMIT", 2)
    host = Host(tmp_path, tool_options=lambda: (TOOL,),
                policy_capability=lambda *_: ToolCapability("approvable", preview={"target": "original"}))

    try:
        row, unrelated = host.create(), host.create()
        actor = host.actor
        member = FrameworkActor("member", actor.workspace_id, features=frozenset({"session.read"}))
        grants = dict(**scope(row), subject_id=member.subject_id)
        revision = row["revision"]
        if end == "revoked":
            host.owner.set_grant(**grants, rights=frozenset({"read"}), expected_revision=revision,
                                 registered_actor=member)
        binding, turn, approval = _begin_approval(host, row)
        clock[0] += 1  # The unrelated approval stays live at the first one's cutoff.
        unrelated_binding, _, other_approval = _begin_approval(host, unrelated)
        original = pending_event(host, row)
        pending = host.owner._approvals[original["approval_id"]]
        timer = pending.timer
        locked_on_wake = []
        approval.decision.add_done_callback(lambda _: locked_on_wake.append(host.owner._guard._is_owned()))

        if end == "expired":
            clock[0] = pending.deadline
        elif end == "revoked":
            host.owner.set_grant(**grants, rights=frozenset(), expected_revision=revision + 1)
        elif end == "cancelling":
            binding.transition(turn["turn_id"], "cancelling")
        else:
            binding.append_event(uid(), "turn.state", {
                "turn_id": turn["turn_id"], "turn_epoch": turn["turn_epoch"], "state": "interrupted",
            })

        # For expiry and terminal history no timer, transition, or late resolve has run.
        if end in {"expired", "terminal"}:
            assert not approval.decision.done() and len(host.owner._approvals) == 2
        fresh_binding, _, fresh = _begin_approval(host, host.create())
        assert fresh_binding is not binding and not fresh.decision.done()
        assert locked_on_wake == [False]

        for change in ({"approval_id": uid()}, {"action_sha256": "0" * 64}, {"permission_revision": "0" * 64}):
            with pytest.raises(FrameworkError, match=r"\.approval_denied$"):
                resolve(host, row, original, **change)
        with pytest.raises(FrameworkError, match=r"\.approval_denied$"):
            resolve(host, unrelated, original)
        host.login(FrameworkActor("other-admin", actor.workspace_id, core_admin=True))
        with pytest.raises(FrameworkError, match=r"\.approval_denied$"):
            resolve(host, row, original)
        host.login(actor)

        for decision in ("approve", "deny"):
            with pytest.raises(FrameworkError, match=rf"\.{reason}$"):
                resolve(host, row, original, decision=decision,
                        **({"denial_feedback": "No longer current."} if decision == "deny" else {}))
        assert approval.decision.result(timeout=1) is False and not approval.consume()
        assert approval.denial_feedback() is None
        assert pending.timer is None and timer.finished.is_set()
        assert original["approval_id"] not in host.owner._approvals
        assert host.owner._history.pending_approval_events(scope(row)["conversation_id"]) == ()

        events = host.owner.read_events(**scope(row))["events"]
        [settlement] = [event["payload"] for event in events if event["kind"] == "approval.resolved"]
        for key in ("approval_id", "turn_id", "turn_epoch", "action_sha256", "permission_revision"):
            assert settlement[key] == original[key]
        assert settlement["status"] == status and settlement["reason_code"] == reason
        assert settlement["timing"][0]["outcome"] == status
        assert unrelated_binding.read_queue()["entries"] == []
        assert not other_approval.decision.done()
    finally:
        host.owner.close()


def test_approval_capacity_does_not_reclaim_unavailable_history(tmp_path, monkeypatch):
    monkeypatch.setattr(approval_owner, "_APPROVAL_LIMIT", 1)
    host = Host(tmp_path, tool_options=lambda: (TOOL,),
                policy_capability=lambda *_: ToolCapability("approvable", preview={"target": "original"}))
    try:
        row, contender = host.create(), host.create()
        binding, _, approval = _begin_approval(host, row)
        original = pending_event(host, row)
        history_id = scope(row)["conversation_id"]
        unresolved_turns = host.owner._history.unresolved_turns

        def temporarily_unavailable(candidate):
            if candidate == history_id:
                raise HistoryError("conversation.history_incomplete")
            return unresolved_turns(candidate)

        with monkeypatch.context() as patch:
            patch.setattr(host.owner._history, "unresolved_turns", temporarily_unavailable)
            with pytest.raises(FrameworkError, match=r"\.approval_capacity$"):
                _begin_approval(host, contender)

        assert host.owner.validate_binding(binding) and not approval.decision.done()
        assert resolve(host, row, original)["status"] == "approved"
        assert approval.consume()
    finally:
        host.owner.close()


def test_stopping_pending_approval_preserves_queue_and_releases_original_turn(tmp_path, monkeypatch):
    original_text = "Original paused request"
    edited_text = "Edited paused request"

    def provider(request):
        wire = json.loads(request.content)
        if wire["messages"][-1]["content"] == edited_text:
            message = {"content": "Queue resumed exactly once."}
            finish = "stop"
        else:
            [tool] = wire["tools"]
            message = {"content": "", "tool_calls": [{"id": "original_pending_call", "type": "function",
                "function": {"name": tool["function"]["name"],
                             "arguments": json.dumps({"action": "spawn", "text": "Do not dispatch."})}}]}
            finish = "tool_calls"
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": finish}]})

    with current_kernel_fixture(tmp_path, monkeypatch, provider, sidecar_facade=True) as fixture:
        framework = fixture.sidecar._interactive_framework
        monkeypatch.setattr(framework, "_tool_options", lambda: (AGENT_DESCRIPTOR_REF,))
        target = {}

        def native(operation, *, rejected=None, **payload):
            reply = _call(fixture.sidecar, NATIVE_INVOKE, {
                "owner_person_id": "local-person", "subject_id": "approval-fixture", "workspace_id": "workbench",
                "identity_epoch": "approval-test", "operation": operation, "payload": {**target, **payload},
            })
            assert reply.failure == ((rejected, False) if rejected is not None else None), (operation, reply.failure)
            return reply.completed

        target.update(scope(native("conversation.framework.session.create", mutation_id=uid(), project_id=None,
                                   title="Approval stop fixture", permission_mode="user_approval")["session"]))
        events, cursor = [], 0

        def read_until(kind, **fields):
            nonlocal cursor
            deadline = monotonic() + 10
            while monotonic() < deadline:
                for event in events:
                    if event["kind"] == kind and all(event["payload"].get(key) == value for key, value in fields.items()):
                        return event["payload"]
                page = native("llm.interactive.events.read", after_sequence=cursor, wait_ms=500)
                assert not page["tail_incomplete"]
                cursor = page["next_sequence"]
                events.extend(page["events"])
            pytest.fail(f"Missing {kind}: {fields!r}; last events: {events[-8:]!r}")

        turn = native("llm.interactive.turn.start", request_id=uid(), text="Request an approval")
        original = read_until("approval.requested", turn_id=turn["turn_id"])
        read_until("tool.state", turn_id=turn["turn_id"], state="waiting_approval")
        queued = native("llm.interactive.turn.queue", request_id=uid(), text=original_text)

        # Wait for the original runtime's own retirement callback, not just its terminal event.
        runtime = fixture.kernel._interactive_runtime
        retired = Event()
        with runtime._lock:
            [active] = [item for item in runtime._agents.values() if item.turn_id == turn["turn_id"]]
            active.future.add_done_callback(lambda _: retired.set())
        native("llm.interactive.turn.interrupt", request_id=uid(), expected_turn_id=turn["turn_id"],
               expected_turn_epoch=turn["turn_epoch"])
        assert retired.wait(10)
        read_until("turn.state", turn_id=turn["turn_id"], state="interrupted")
        read_until("approval.resolved", approval_id=original["approval_id"], reason_code="approval_stopped")
        native("conversation.framework.approval.resolve", rejected="conversation.framework.approval_stopped",
               decision="approve", **{key: original[key] for key in ("approval_id", "action_sha256", "permission_revision")})

        paused = native("llm.interactive.queue.list")
        assert paused["paused"] and [item["entry_id"] for item in paused["entries"]] == [queued["entry_id"]]
        updated = native("llm.interactive.queue.update", request_id=uid(), expected_revision=paused["revision"],
                         entry_id=queued["entry_id"], text=edited_text)
        assert native("llm.interactive.queue.list") == {"revision": updated["revision"], "paused": True,
            "entries": [{**paused["entries"][0], "text": edited_text}]}
        resume = dict(request_id=uid(), expected_revision=updated["revision"], entry_id=queued["entry_id"])
        started = native("llm.interactive.queue.start", **resume)
        assert started["turn_epoch"] == queued["turn_epoch"] and started["turn_id"] == queued["turn_id"]
        assert native("llm.interactive.queue.start", **resume) == started
        read_until("turn.state", turn_id=started["turn_id"], state="completed")
        assert [json.loads(call.content)["messages"][-1]["content"] for call in fixture.calls] == [
            "Request an approval", edited_text]
        queue = native("llm.interactive.queue.list")
        assert queue["entries"] == [] and not queue["paused"]
        assert len(fixture.calls) == 2
        assert [event["payload"]["state"] for event in events if event["kind"] == "tool.state"] == ["waiting_approval"]
