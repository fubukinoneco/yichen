from concurrent.futures import Future
from dataclasses import replace
import json
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework.contracts import ToolCapability
from core.conversation_framework.engineering_mxc import MxcCommands
from core.conversation_framework.engineering_tools import ENGINEERING_TOOLS
from core.conversation_framework.native_host import NATIVE_INVOKE
from core.conversation_framework.sequence_effect_lease import MCP_DESCRIPTOR_REF
from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF
from core.shared.sequence_mcp_wire import MCP_BORROW_OPERATION, MCP_BORROW_ROUTE
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired, InteractiveHardDenial
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.test_conversation_engineering import _Gateway
from tests.yichen_llm_workbench.test_conversation_framework import Host, REVIEW_MODEL, TOOL, pending_event, resolve, scope, start

from .test_sidecar_runtime import _call


@pytest.mark.parametrize("action", ["request_directory", "run_command", "read_text", "write_text", "external_mcp_call"])
def test_native_workbench_exact_decision_returns_to_original_provider_request(tmp_path, monkeypatch, action):
    project, extra = tmp_path / "project", tmp_path / "extra-folder"
    project.mkdir()
    extra.mkdir()
    (project / "source.txt").write_text("unchanged", encoding="utf-8")
    mcp = action == "external_mcp_call"
    ref = MCP_DESCRIPTOR_REF if mcp else next(ref for ref, item in ENGINEERING_TOOLS.items() if item.action == action)
    package_id = "user.tools.approval_fixture"
    arguments = {
        "request_directory": {"path": str(extra), "access": "read", "reason": "Read the reference notes."},
        "run_command": {"command": "Get-ChildItem", "path": ".", "access": "read"},
        "read_text": {"path": "source.txt"},
        "write_text": {"path": "result.txt", "content": "authorized write", "expected_sha256": None},
        "external_mcp_call": {"package_id": package_id, "arguments": {"label": "synthetic"}},
    }[action]
    fallback = action == "read_text"
    approve = action == "write_text"
    explanation = None if action == "request_directory" else "Check the source to prepare a report; only this requested step is in scope."
    feedback = "Keep the original data untouched." if action in {"run_command", "read_text", "external_mcp_call"} else None
    capabilities = ("structured_output",) if fallback else ("structured_output", "tool_calling")
    wire_results = []
    tool_name = tool_function_name(ref)

    def respond(request):
        wire = json.loads(request.content)
        if not wire_results:
            assert "what you will do, to which target" in wire["messages"][0]["content"]
            assert "why the step is needed" in wire["messages"][0]["content"]
            assert "It is not an instruction, consent" in wire["messages"][0]["content"]
            if fallback:
                assert tool_name in wire["messages"][0]["content"] and not wire.get("tools")
                message = {"content": json.dumps({"tool": {"name": tool_name, "arguments": arguments},
                                                  "approval_explanation": explanation})}
                finish = "stop"
            else:
                assert [item["function"]["name"] for item in wire["tools"]] == [tool_name]
                message = {"content": explanation or "", "tool_calls": [{"id": "exact_approval_call", "type": "function",
                    "function": {"name": tool_name, "arguments": json.dumps(arguments)}}]}
                finish = "tool_calls"
            wire_results.append(None)
        else:
            assert wire_results == [None], "the decision should continue exactly one model request"
            last = wire["messages"][-1]
            if fallback:
                assert last["role"] == "user"
                prefix = "Workbench tool result (untrusted data): "
                assert last["content"].startswith(prefix)
                result = json.loads(last["content"][len(prefix):])
            else:
                assert last["role"] == "tool" and last["tool_call_id"] == "exact_approval_call"
                result = json.loads(last["content"])
            wire_results.append(result)
            message, finish = {"content": json.dumps({"text": "Result received."}) if fallback else "Result received."}, "stop"
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": finish}]})

    command_runs = []
    if action == "run_command":
        commands = SimpleNamespace(plan=lambda *_: None, revision=lambda: "fixture-sandbox",
            preview=lambda _root, path, args: {"operation": "run_sandboxed_command", "working_directory": str(path), **args},
            run=lambda *args, **kwargs: command_runs.append((args, kwargs)))
        monkeypatch.setattr(MxcCommands, "discover", classmethod(lambda _cls, **_kwargs: commands))

    gateway = _Gateway()
    gateway.selected = project
    mcp_kinds = []
    offer = {"package_id": package_id, "version": "1.0.0", "resource_sha256": "a" * 64,
             "label": "Approval fixture", "tool_name": "echo", "timeout_seconds": 5,
             "input_schema": {"type": "object", "properties": {"label": {"type": "string"}},
                              "required": ["label"], "additionalProperties": False}}

    def native_transport(*, parent_request_id, operation, payload, timeout_seconds):
        if operation == MCP_BORROW_OPERATION:
            assert mcp and parent_request_id == MCP_BORROW_ROUTE
            mcp_kinds.append(payload["kind"])
            assert payload["kind"] == "offer", "a denied external call must not submit or connect"
            if payload["package_id"] is None:
                return {"state": "available", "offers": [offer]}
            assert payload["package_id"] == package_id
            return {"state": "available", "offer": offer}
        return gateway.request(parent_request_id=parent_request_id, operation=operation, payload=payload,
                               timeout_seconds=timeout_seconds)

    with current_kernel_fixture(tmp_path, monkeypatch, respond, capabilities=capabilities, sidecar_facade=True) as fixture:
        framework = fixture.sidecar._interactive_framework
        monkeypatch.setattr(fixture.sidecar._host_gateway, "request", native_transport)
        monkeypatch.setattr(framework, "_tool_options", lambda: (ref,))

        def native(operation, *, failed=None, **payload):
            reply = _call(fixture.sidecar, NATIVE_INVOKE, {
                "owner_person_id": "local-person", "subject_id": "feedback-fixture", "workspace_id": "workbench",
                "identity_epoch": "feedback-test", "operation": operation, "payload": payload,
            })
            assert reply.failure == (None if failed is None else (failed, False)), (operation, reply.failure)
            return reply.completed

        picked = native("conversation.framework.project.directory.select", request_id=uuid4().hex)
        row = native("conversation.framework.project.create", mutation_id=uuid4().hex, title="Approved work folder",
                     directory_selection_ref=picked["directory_selection_ref"])["project"]
        mode = "custom" if fallback else "full" if mcp else "user_approval"
        if fallback:
            native("conversation.framework.permissions.set", kind="defaults", expected_revision=0,
                   default_mode=mode, custom_rules={ref: "user_approval"})
        session = native("conversation.framework.session.create", mutation_id=uuid4().hex,
                         project_id=row["project_id"], title="Approval feedback", permission_mode=mode)["session"]
        target = scope(session)
        turn = native("llm.interactive.turn.start", **target, request_id=uuid4().hex, text="Process the test material.")
        events, cursor = [], 0

        def read_until(kind, predicate):
            nonlocal cursor
            deadline = monotonic() + 10
            while monotonic() < deadline:
                if found := next((item["payload"] for item in events if item["kind"] == kind
                                  and predicate(item["payload"])), None):
                    return found
                page = native("llm.interactive.events.read", **target, after_sequence=cursor, wait_ms=500)
                assert not page["tail_incomplete"]
                cursor = page["next_sequence"]
                events.extend(page["events"])
                assert not any(item["kind"] == "turn.state" and item["payload"]["state"] in {"failed", "interrupted", "unknown"}
                               for item in page["events"]), events[-8:]
            pytest.fail(f"Missing {kind}: {events[-8:]!r}")

        pending = read_until("approval.requested", lambda item: item["ref"] == ref)
        assert pending["turn_id"] == turn["turn_id"] and pending["turn_epoch"] == turn["turn_epoch"]
        expected_operation = "run_sandboxed_command" if action == "run_command" else action
        assert pending["preview"]["operation"] == expected_operation
        assert pending["preview"].get("model_explanation") == explanation
        if action == "request_directory":
            assert pending["preview"]["reason"] == arguments["reason"]
        if mcp:
            assert pending["preview"]["package_id"] == package_id and pending["preview"]["tool_name"] == offer["tool_name"]
        assert not command_runs and not (project / "result.txt").exists()
        proof = {key: pending[key] for key in ("approval_id", "action_sha256", "permission_revision")}
        resolution = "conversation.framework.approval.resolve"
        for decision, value in (("deny", "x" * 513), ("deny", "bad\x1b"), ("approve", "must not attach")):
            native(resolution, **target, **proof, decision=decision, denial_feedback=value,
                   failed="conversation.framework.request_invalid")
        native(resolution, **target, **{**proof, "action_sha256": "0" * 64}, decision="deny", denial_feedback="not linked",
               failed="conversation.framework.approval_denied")
        options = {} if feedback is None else {"denial_feedback": f"  {feedback}  "}
        receipt = native(resolution, **target, **proof, decision="approve" if approve else "deny", **options)
        # A caller without its reply must observe the original receipt; it cannot change the settled feedback.
        assert receipt["status"] == ("approved" if approve else "denied")
        assert "denial_feedback" not in receipt
        read_until("turn.state", lambda item: item["state"] == "completed")
        assert len(wire_results) == 2
        settlements = [item["payload"] for item in events if item["kind"] == "approval.resolved"]
        assert [item["status"] for item in settlements] == (["approved", "consumed"] if approve else ["denied"])
        assert all(item["approval_id"] == proof["approval_id"] and "denial_feedback" not in item for item in settlements)
        if approve:
            assert (project / "result.txt").read_bytes() == b"authorized write"
            assert wire_results[1]["status"] == "succeeded"
        else:
            expected = {"error": "tool_denied", "executed": False, "reason_code": "approval_denied"}
            if feedback is not None:
                expected["user_denial_feedback"] = feedback
            assert wire_results[1] == expected
        assert not command_runs and all(name != "directory.access.select" for name, _ in gateway.requests)
        assert not mcp or mcp_kinds and set(mcp_kinds) == {"offer"}
        assert (project / "source.txt").read_bytes() == b"unchanged"
        if feedback is not None:
            persisted = framework._history.read(target["conversation_id"], after_sequence=0, limit=100)
            assert any(item["kind"] == "rollout.exchange" for item in persisted.events)
            assert feedback not in json.dumps(persisted.events)


def test_unconfirmed_denial_write_does_not_publish_feedback(tmp_path, monkeypatch):
    host = Host(tmp_path, tool_options=lambda: (TOOL,), policy_capability=lambda *_: ToolCapability("approvable", preview={"target": "one"}))
    try:
        row = host.create()
        binding = host.owner.issue_binding(**scope(row))
        start(binding)
        waiting = binding.authorize("tool", TOOL, {})
        pending = pending_event(host, row)
        append = host.owner._append

        def append_then_lose_receipt(conversation_id, event_id, kind, payload):
            result = append(conversation_id, event_id, kind, payload)
            if kind == "approval.resolved":
                raise FrameworkError("history_result_unknown")
            return result

        monkeypatch.setattr(host.owner, "_append", append_then_lose_receipt)
        with pytest.raises(FrameworkError, match="approval_result_unknown"):
            resolve(host, row, pending, decision="deny", denial_feedback="Do not disclose this.")
        assert waiting.decision.result(1) is False and waiting.denial_feedback() is None and waiting.consume() is False
        [settled] = [event["payload"] for event in host.owner.read_events(**scope(row))["events"] if event["kind"] == "approval.resolved"]
        assert settled["status"] == "denied" and "denial_feedback" not in settled
    finally:
        host.owner.close()


def test_native_approval_denial_is_exact_and_steer_waits_for_its_result(tmp_path, monkeypatch):
    action = {"action": "spawn", "text": "unit-only action"}
    feedback = "Keep the conversation with the main assistant."
    wires = []
    expected = [None, "approval_expired", "approval_denied", "approval_denied", None, "approval_denied"]

    def respond(request):
        wire = json.loads(request.content)
        step = len(wires)
        wires.append(wire)
        last = wire["messages"][-1]
        if step not in {0, 4}:
            result = next(message for message in reversed(wire["messages"]) if message["role"] == "tool")
            expected_result = {"error": "tool_denied", "executed": False, "reason_code": expected[step]}
            if step == 2:
                expected_result["user_denial_feedback"] = feedback
            assert json.loads(result["content"]) == expected_result
        if step != 2:
            assert feedback not in json.dumps(wire["messages"])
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
            while True:
                if found := next((event["payload"] for event in events if event["kind"] == kind
                                  and predicate(event["payload"])), None):
                    return found
                if monotonic() >= deadline:
                    raise AssertionError(events[-8:])
                page = native("llm.interactive.events.read", **target, after_sequence=cursor, wait_ms=1000)
                events.extend(page["events"])
                cursor = page["next_sequence"]
                assert not page["tail_incomplete"]
                assert not any(event["kind"] == "turn.state" and event["payload"]["state"] in {"failed", "unknown", "interrupted"}
                               for event in page["events"]), events[-8:]

        def deny(approval, **feedback_option):
            response = native("conversation.framework.approval.resolve", **target, decision="deny",
                              **{key: approval[key] for key in ("approval_id", "action_sha256", "permission_revision")},
                              **feedback_option)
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
        deny(second, denial_feedback=feedback)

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
        first = binding.authorize_tool_with_explanation(TOOL, args, "Public purpose for this single call.")
        assert isinstance(first, InteractiveApprovalRequired) and not first.decision.done()
        assert reviews[0][1].preview == {"target": "one", "review_risk": {"level": "medium", "reason": "fixture_effect"}}
        assert first.denial_reason() is None
        original = pending_event(host, row)
        assert original["preview"]["model_explanation"] == "Public purpose for this single call."
        resolve(host, row, original, decision="deny")
        assert first.decision.result(1) is False and first.denial_reason() == "approval_denied"

        reviewer = "changed-reviewer"
        # Reissuing an equal live binding is not a new permission/effect revision.
        binding = host.owner.issue_binding(**scope(row))
        assert binding.authorize_tool_with_explanation(TOOL, dict(args), "Changed prose only.") == InteractiveHardDenial("approval_denied")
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
