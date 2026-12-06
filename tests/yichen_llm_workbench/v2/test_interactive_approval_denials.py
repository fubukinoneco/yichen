from concurrent.futures import Future
from dataclasses import replace
import json
from time import monotonic
from uuid import uuid4

import httpx

from core.conversation_framework.contracts import ToolCapability
from core.conversation_framework.native_host import NATIVE_INVOKE
from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired, InteractiveHardDenial
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.test_conversation_framework import Host, REVIEW_MODEL, TOOL, pending_event, resolve, scope, start

from .test_sidecar_runtime import _call


def test_native_approval_denial_is_exact_and_steer_waits_for_its_result(tmp_path, monkeypatch):
    action = {"action": "spawn", "text": "unit-only action"}
    wires = []
    expected = [None, "approval_expired", "approval_denied", "approval_denied", None, "approval_denied"]

    def respond(request):
        wire = json.loads(request.content)
        step = len(wires)
        wires.append(wire)
        last = wire["messages"][-1]
        if step not in {0, 4}:
            result = next(message for message in reversed(wire["messages"]) if message["role"] == "tool")
            assert json.loads(result["content"]) == {"error": "tool_denied", "executed": False, "reason_code": expected[step]}
        if step == 1:
            assert last == {"role": "user", "content": "wait for this input"}
            assert wire["messages"][-2]["role"] == "tool"
        if step == 4:
            assert last == {"role": "user", "content": "independent queued turn"}
        if step in {3, 5}:
            return httpx.Response(200, json={"choices": [{"message": {"content": "No action taken."}, "finish_reason": "stop"}]})
        [tool] = wire["tools"]
        return httpx.Response(200, json={"choices": [{"message": {"content": "", "tool_calls": [{
            "id": f"approval_call_{step}", "type": "function", "function": {
                "name": tool["function"]["name"], "arguments": json.dumps(action),
            },
        }]}, "finish_reason": "tool_calls"}]})

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        framework = fixture.sidecar._interactive_framework
        monkeypatch.setattr(framework, "_tool_options", lambda: (AGENT_DESCRIPTOR_REF,))

        def native(operation, **payload):
            reply = _call(fixture.sidecar, NATIVE_INVOKE, {
                "owner_person_id": "local-person", "subject_id": "denial-fixture", "workspace_id": "workbench",
                "identity_epoch": "denial-test", "operation": operation, "payload": payload,
            })
            assert reply.failure is None, (operation, reply.failure)
            return reply.completed

        row = native("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=None,
                     title="Exact human decision", permission_mode="user_approval")["session"]
        target = scope(row)
        events, cursor = [], 0

        def read_until(kind, predicate):
            nonlocal cursor
            deadline = monotonic() + 10
            while monotonic() < deadline:
                if found := next((event["payload"] for event in events if event["kind"] == kind
                                  and predicate(event["payload"])), None):
                    return found
                page = native("llm.interactive.events.read", **target, after_sequence=cursor, wait_ms=1000)
                events.extend(page["events"])
                cursor = page["next_sequence"]
                assert not page["tail_incomplete"]
                assert not any(event["kind"] == "turn.state" and event["payload"]["state"] in {"failed", "unknown", "interrupted"}
                               for event in page["events"]), events[-8:]
            raise AssertionError(events[-8:])

        def deny(approval):
            response = native("conversation.framework.approval.resolve", **target, decision="deny",
                              **{key: approval[key] for key in ("approval_id", "action_sha256", "permission_revision")})
            assert response["status"] == "denied"

        turn = native("llm.interactive.turn.start", **target, request_id=uuid4().hex, text="original request")
        first = read_until("approval.requested", lambda _: True)
        steer = native("llm.interactive.turn.steer", **target, request_id=uuid4().hex,
                       expected_turn_id=turn["turn_id"], expected_turn_epoch=turn["turn_epoch"], text="wait for this input")
        queued = native("llm.interactive.turn.queue", **target, request_id=uuid4().hex, text="independent queued turn")
        native("llm.interactive.events.read", **target, after_sequence=cursor)
        assert steer["disposition"] == queued["disposition"] == "queued" and len(wires) == 1
        framework._expire_approval(framework._approvals[first["approval_id"]])
        second = read_until("approval.requested", lambda item: item["approval_id"] != first["approval_id"])
        assert second["action_sha256"] == first["action_sha256"] and second["turn_epoch"] == first["turn_epoch"]
        deny(second)

        third = read_until("approval.requested", lambda item: item["turn_id"] != turn["turn_id"])
        assert third["approval_id"] not in {first["approval_id"], second["approval_id"]}
        assert third["action_sha256"] == second["action_sha256"] and third["turn_id"] != second["turn_id"]
        deny(third)
        read_until("turn.state", lambda item: item["turn_id"] == third["turn_id"] and item["state"] == "completed")
        assert len(wires) == 6
        assert [event["payload"]["approval_id"] for event in events if event["kind"] == "approval.requested"] == [
            first["approval_id"], second["approval_id"], third["approval_id"],
        ]
        assert [event["payload"]["status"] for event in events if event["kind"] == "approval.resolved"] == [
            "expired", "denied", "denied",
        ]
        tool_events = [event["payload"] for event in events if event["kind"] == "tool.state"]
        assert {item["state"] for item in tool_events} == {"waiting_approval", "denied"}
        assert [item["reason_code"] for item in tool_events if item["state"] == "denied"] == [
            "approval_expired", "approval_denied", "approval_denied", "approval_denied",
        ]
        assert all("arguments" not in item and "preview" not in item for item in tool_events)


def test_only_human_denial_of_the_same_live_effect_is_reused(tmp_path):
    policy = ToolCapability("approvable", preview={"target": "one"}, effect_revision="v1",
                            review_risk="medium", review_risk_reason="fixture_effect")
    reviewer, reviews = REVIEW_MODEL, []

    def review(model, pending):
        reviews.append((model, pending))
        result = Future()
        result.set_result(False)
        return result

    host = Host(tmp_path, tool_options=lambda: (TOOL,), policy_capability=lambda *_: policy,
                approval_model_ref=lambda *_: reviewer, review_action=review)
    try:
        row = host.create(mode="auto_review")
        binding = host.owner.issue_binding(**scope(row))
        start(binding)
        args = {"target": "one"}
        first = binding.authorize("tool", TOOL, args)
        assert isinstance(first, InteractiveApprovalRequired) and not first.decision.done()
        assert first.denial_reason() is None
        original = pending_event(host, row)
        resolve(host, row, original, decision="deny")
        assert first.decision.result(1) is False and first.denial_reason() == "approval_denied"

        reviewer = "changed-reviewer"
        # Reissuing an equal live binding is not a new permission/effect revision.
        binding = host.owner.issue_binding(**scope(row))
        assert binding.authorize("tool", TOOL, dict(args)) == InteractiveHardDenial("approval_denied")
        assert len(reviews) == 1
        assert isinstance(binding.authorize("tool", TOOL, {"target": "different"}), InteractiveApprovalRequired)
        policy = replace(policy, effect_revision="v2")
        second = binding.authorize("tool", TOOL, args)
        assert isinstance(second, InteractiveApprovalRequired) and len(reviews) == 3
        proof = reviews[-1][1]
        resolve(host, row, {key: getattr(proof, key)
                            for key in ("approval_id", "action_sha256", "permission_revision")})
        policy = replace(policy, effect_revision="v3")
        assert second.decision.result(1) is True and second.consume() is False
        assert second.denial_reason() == "approval_invalidated"
        policy = replace(policy, effect_revision="v2")
        retry = binding.authorize("tool", TOOL, args)
        assert isinstance(retry, InteractiveApprovalRequired) and retry.decision is not second.decision

        policy = replace(policy, effect_revision="v1")
        host.login(replace(host.actor, permission_revision=1))
        rebound = host.owner.issue_binding(**scope(row))
        assert isinstance(rebound.authorize("tool", TOOL, args), InteractiveApprovalRequired)
    finally:
        host.owner.close()
