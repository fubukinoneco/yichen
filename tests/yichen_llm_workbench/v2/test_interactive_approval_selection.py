import json
from time import monotonic
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework.contracts import FrameworkActor, FrameworkError, ToolCapability
from core.conversation_framework.native_host import NATIVE_INVOKE
from core.conversation_framework.owner import ConversationFramework
from core.conversation_framework.tools import SIBLING_CREATE_DESCRIPTOR_REF
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired

from ..current_runtime.current_kernel_fixture import current_kernel_fixture
from ..test_conversation_framework import Host, MODEL, TOOL, pending_event, resolve, scope, start
from .test_sidecar_runtime import _call


def test_approval_selection_applies_only_at_the_next_user_submission(tmp_path, monkeypatch):
    requests = {
        "Initial request": "First approved sibling",
        "Use the selected mode": "Steered sibling",
        "Run the queued request": "Queued sibling",
        "Another new turn": "Next sibling",
    }
    created = []
    wires = []
    original_create = ConversationFramework.create_sibling

    def observe(host, binding, *, mutation_id, title):
        receipt = original_create(host, binding, mutation_id=mutation_id, title=title)
        created.append((title, receipt["session"]["permission_mode"]))
        return receipt

    monkeypatch.setattr(ConversationFramework, "create_sibling", observe)

    def respond(request):
        wire = json.loads(request.content)
        last = wire["messages"][-1]
        wires.append(last)
        title = requests.get(last["content"]) if last["role"] == "user" else None
        if last["role"] == "tool" and json.loads(last["content"])["result"]["title"] == requests["Initial request"]:
            title = "Sibling after changing only the selector"
        if title is None:
            return httpx.Response(200, json={"choices": [{"message": {"content": "Complete."}, "finish_reason": "stop"}]})
        [tool] = wire["tools"]
        return httpx.Response(200, json={"choices": [{"message": {"content": "", "tool_calls": [{
            "id": "call-" + uuid4().hex, "type": "function",
            "function": {"name": tool["function"]["name"], "arguments": json.dumps({"title": title})},
        }]}, "finish_reason": "tool_calls"}]})

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        host = fixture.sidecar._interactive_framework
        monkeypatch.setattr(host, "_tool_options", lambda: (SIBLING_CREATE_DESCRIPTOR_REF,))

        def native(operation, **payload):
            reply = _call(fixture.sidecar, NATIVE_INVOKE, {
                "owner_person_id": "local-person", "subject_id": "selector-fixture", "workspace_id": "workbench",
                "identity_epoch": "selector-test", "operation": operation, "payload": payload,
            })
            assert reply.failure is None, (operation, reply.failure)
            return reply.completed

        row = native("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=None,
                     title="Approval selector fixture", permission_mode="user_approval")["session"]
        target = scope(row)
        events, cursor = [], 0

        def read_until(kind, predicate):
            nonlocal cursor
            deadline = monotonic() + 12
            while monotonic() < deadline:
                if found := next((event["payload"] for event in events if event["kind"] == kind and predicate(event["payload"])), None):
                    return found
                page = native("llm.interactive.events.read", **target, after_sequence=cursor, wait_ms=500)
                events.extend(page["events"])
                cursor = page["next_sequence"]
                assert not page["tail_incomplete"]
                assert not any(event["kind"] == "turn.state" and event["payload"]["state"] in {"failed", "unknown", "interrupted"}
                               for event in page["events"]), events[-8:]
            raise AssertionError(events[-8:])

        def set_mode(mode):
            nonlocal row
            row = native("conversation.framework.session.policy.update", **target, mutation_id=uuid4().hex,
                         expected_revision=row["revision"], expected_owner_epoch=row["owner_epoch"], permission_mode=mode)["session"]
            assert row["permission_mode"] == mode

        def approve(approval):
            return native("conversation.framework.approval.resolve", **target, decision="approve",
                          **{key: approval[key] for key in ("approval_id", "action_sha256", "permission_revision")})["status"]

        def complete(turn):
            read_until("turn.state", lambda item: item["turn_id"] == turn["turn_id"] and item["state"] == "completed")

        turn = native("llm.interactive.turn.start", **target, request_id=uuid4().hex, text="Initial request")
        first = read_until("approval.requested", lambda _: True)
        set_mode("full")
        queue = native("llm.interactive.turn.queue", **target, request_id=uuid4().hex, text="Run the queued request")
        assert queue["disposition"] == "queued" and not created and len(wires) == 1
        assert approve(first) == "approved"

        second = read_until("approval.requested", lambda item: item["approval_id"] != first["approval_id"])
        assert second["mode"] == "user_approval"
        assert created == [(requests["Initial request"], "user_approval")]
        steer_payload = {**target, "request_id": uuid4().hex, "expected_turn_id": turn["turn_id"],
                        "expected_turn_epoch": turn["turn_epoch"], "text": "Use the selected mode"}
        steer = native("llm.interactive.turn.steer", **steer_payload)
        set_mode("user_approval")
        assert steer["disposition"] == "queued" and native("llm.interactive.turn.steer", **steer_payload) == steer
        assert approve(second) == "approved"
        complete(turn)
        complete(queue)
        assert created == [
            (requests["Initial request"], "user_approval"), ("Sibling after changing only the selector", "user_approval"),
            (requests["Use the selected mode"], "full"), (requests["Run the queued request"], "full"),
        ]

        next_turn = native("llm.interactive.turn.start", **target, request_id=uuid4().hex, text="Another new turn")
        third = read_until("approval.requested", lambda item: item["turn_id"] == next_turn["turn_id"])
        assert third["mode"] == "user_approval" and len(created) == 4
        assert approve(third) == "approved"
        complete(next_turn)
        assert created[-1] == (requests["Another new turn"], "user_approval")
        assert [event["payload"]["approval_id"] for event in events if event["kind"] == "approval.requested"] == [
            item["approval_id"] for item in (first, second, third)
        ]
        assert [event["payload"]["status"] for event in events if event["kind"] == "approval.resolved"] == [
            "approved", "consumed",
        ] * 3


def test_permission_revocation_still_invalidates_an_approval_after_selection_changes(tmp_path):
    host = Host(tmp_path, tool_options=lambda: (TOOL,),
                policy_capability=lambda *_: ToolCapability("approvable", preview={"operation": "test"}))
    try:
        row = host.create()
        target = scope(row)
        owner = host.actor
        member = FrameworkActor("member", owner.workspace_id,
            features=frozenset({"session.read", "session.send", "session.approve", "tool.execute"}),
            model_refs=frozenset({MODEL}), tool_refs=frozenset({TOOL}))
        host.roster[member.subject_id, member.workspace_id] = member
        host.owner.set_grant(**target, subject_id=member.subject_id, rights=frozenset({"read", "send", "approve"}),
                             expected_revision=row["revision"])
        host.login(member)
        binding = host.owner.issue_binding(**target)
        turn = start(binding)
        approval = binding.authorize("tool", TOOL, {})
        assert isinstance(approval, InteractiveApprovalRequired) and not approval.decision.done()
        proof = pending_event(host, row)

        host.login(owner)
        updated = host.call("session.policy.update", **target, mutation_id=uuid4().hex,
            expected_revision=row["revision"] + 1, expected_owner_epoch=row["owner_epoch"], permission_mode="full")["session"]
        assert host.owner.validate_binding(binding) and not approval.decision.done()
        host.owner.set_grant(**target, subject_id=member.subject_id, rights=frozenset({"read", "approve"}),
                             expected_revision=updated["revision"])
        assert not host.owner.validate_binding(binding)
        assert approval.decision.result(1) is False and not approval.consume()
        assert approval.denial_reason() == "approval_invalidated"
        host.login(member)
        with pytest.raises(FrameworkError, match="approval_denied"):
            resolve(host, row, proof)
        assert turn["turn_id"] == proof["turn_id"]
    finally:
        host.owner.close()
