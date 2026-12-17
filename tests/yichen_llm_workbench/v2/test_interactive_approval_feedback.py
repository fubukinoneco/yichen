from concurrent.futures import Future
import json
from time import monotonic
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework import FrameworkActor, FrameworkError
from core.conversation_framework.contracts import ToolCapability
from core.conversation_framework.engineering_tools import ENGINEERING_TOOLS
from core.conversation_framework.native_host import NATIVE_INVOKE
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.test_conversation_engineering import _Gateway
from tests.yichen_llm_workbench.test_conversation_framework import Host, TOOL, WORKSPACE, pending_event, resolve, scope, start

from .test_sidecar_runtime import _call


@pytest.mark.parametrize("followup", ["exact", "adjusted", "different_target"])
def test_annotated_approval_reaches_provider_before_the_one_approved_effect(tmp_path, monkeypatch, followup):
    project = tmp_path / "project"
    project.mkdir()
    result = project / "result.txt"
    different = project / "different.txt"
    ref = next(ref for ref, item in ENGINEERING_TOOLS.items() if item.action == "write_text")
    name = tool_function_name(ref)
    original = {"path": result.name, "content": "original", "expected_sha256": None}
    next_args = dict(original)
    if followup == "adjusted":
        next_args["content"] = "adjusted"
    if followup == "different_target":
        next_args["path"] = different.name
    note = "Only this file. Use the revised title if appropriate."
    samples = []

    def tool_call(index, arguments):
        return {"content": "Write the user's requested content to the named file.", "tool_calls": [
            {"id": f"approval_feedback_{index}", "type": "function",
             "function": {"name": name, "arguments": json.dumps(arguments)}}]}, "tool_calls"

    def respond(request):
        wire = json.loads(request.content)
        samples.append((wire["messages"], result.exists(), different.exists()))
        if len(samples) == 1:
            message, stop = tool_call(1, original)
        elif len(samples) == 2:
            message, stop = tool_call(2, next_args)
        else:
            message, stop = {"content": "Result received."}, "stop"
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": stop}]})

    gateway = _Gateway()
    gateway.selected = project
    with current_kernel_fixture(tmp_path, monkeypatch, respond,
            capabilities=("structured_output", "tool_calling"), sidecar_facade=True) as fixture:
        framework = fixture.sidecar._interactive_framework
        monkeypatch.setattr(fixture.sidecar._host_gateway, "request", gateway.request)
        monkeypatch.setattr(framework, "_tool_options", lambda: (ref,))

        def native(operation, *, failed=None, **payload):
            reply = _call(fixture.sidecar, NATIVE_INVOKE, {
                "owner_person_id": "local-person", "subject_id": "annotation-fixture", "workspace_id": "workbench",
                "identity_epoch": "annotation-test", "operation": operation, "payload": payload,
            })
            assert reply.failure == (None if failed is None else (failed, False)), (operation, reply.failure)
            return reply.completed

        picked = native("conversation.framework.project.directory.select", request_id=uuid4().hex)
        row = native("conversation.framework.project.create", mutation_id=uuid4().hex, title="Approved test folder",
                     directory_selection_ref=picked["directory_selection_ref"])["project"]
        target = scope(native("conversation.framework.session.create", mutation_id=uuid4().hex,
                              project_id=row["project_id"], title="Approval note", permission_mode="user_approval")["session"])
        native("llm.interactive.turn.start", **target, request_id=uuid4().hex, text="Write the result file.")
        events, cursor = [], 0

        def read_until(kind, predicate):
            nonlocal cursor
            deadline = monotonic() + 10
            while monotonic() < deadline:
                found = next((item["payload"] for item in events if item["kind"] == kind
                              and predicate(item["payload"])), None)
                if found is not None:
                    return found
                page = native("llm.interactive.events.read", **target, after_sequence=cursor, wait_ms=500)
                assert not page["tail_incomplete"]
                cursor = page["next_sequence"]
                events.extend(page["events"])
                assert not any(item["kind"] == "turn.state" and item["payload"]["state"] in {
                    "failed", "interrupted", "unknown"} for item in page["events"]), events[-8:]
            pytest.fail(f"Missing {kind}: {events[-8:]!r}")

        first = read_until("approval.requested", lambda item: item["ref"] == ref)
        proof = {key: first[key] for key in ("approval_id", "action_sha256", "permission_revision")}
        resolution = "conversation.framework.approval.resolve"
        for decision, invalid in (("deny", note), ("approve", "x" * 513), ("approve", "bad\x1b")):
            native(resolution, **target, **proof, decision=decision, approval_feedback=invalid,
                   failed="conversation.framework.request_invalid")
        native(resolution, **target, **{**proof, "action_sha256": "0" * 64}, decision="approve", approval_feedback=note,
               failed="conversation.framework.approval_denied")
        receipt = native(resolution, **target, **proof, decision="approve", approval_feedback=f" {note}  ")
        assert receipt["status"] == "approved" and "approval_feedback" not in receipt

        if followup == "different_target":
            second = read_until("approval.requested", lambda item: item["approval_id"] != first["approval_id"])
            assert not result.exists() and not different.exists()
            native(resolution, **target, **{key: second[key] for key in proof}, decision="deny")
        read_until("turn.state", lambda item: item["state"] == "completed")
        assert len(samples) == 3
        messages, result_exists, outside_exists = samples[1]
        assert not result_exists and not outside_exists
        assert messages[-1]["role"] == "tool" and messages[-1]["tool_call_id"] == "approval_feedback_1"
        assert json.loads(messages[-1]["content"]) == {
            "status": "approval_feedback_pending", "executed": False, "user_approval_feedback": note}
        assert note not in json.dumps(samples[2][0])
        assert not different.exists()
        tool_states = [item["payload"] for item in events if item["kind"] == "tool.state"]
        assert tool_states[1]["state"] == "approval_feedback_pending" and "reason_code" not in tool_states[1]
        settlements = [item["payload"] for item in events if item["kind"] == "approval.resolved"]
        assert settlements[0]["feedback_pending"] is True
        assert settlements[0]["approval_id"] == first["approval_id"]
        assert len([item for item in events if item["kind"] == "approval.requested"]) == (
            2 if followup == "different_target" else 1)
        events_for_original = [item["status"] for item in settlements if item["approval_id"] == first["approval_id"]]
        if followup == "different_target":
            assert not result.exists()
            assert "consumed" not in events_for_original
        else:
            assert events_for_original == ["approved", "consumed"]
            assert result.read_text(encoding="utf-8") == next_args["content"]
        persisted = framework._history.read(target["conversation_id"], after_sequence=0, limit=100)
        assert note not in json.dumps(persisted.events)
        extended = [event for event in persisted.events if event["payload"].get("feedback_pending") is True
                    or event["payload"].get("status") == "approval_feedback_pending"
                    or event["payload"].get("state") == "approval_feedback_pending"]
        assert {event["kind"] for event in extended} == {"approval.resolved", "item.completed", "tool.state"}
        assert all(event["version"] == 2 for event in extended)


@pytest.mark.parametrize("expire", [False, True])
def test_original_capability_cannot_dispatch_after_feedback_and_reuse_is_one_use(tmp_path, expire):
    host = Host(tmp_path, tool_options=lambda: (TOOL,),
                policy_capability=lambda *_: ToolCapability("approvable", preview={"target": "one"}))
    try:
        row = host.create()
        binding = host.owner.issue_binding(**scope(row))
        start(binding)
        original = binding.authorize("tool", TOOL, {})
        assert isinstance(original, InteractiveApprovalRequired)
        pending = pending_event(host, row)
        assert resolve(host, row, pending, approval_feedback="Consider one target only.")["status"] == "approved"
        with pytest.raises(FrameworkError, match="approval_denied"):
            resolve(host, row, pending, approval_feedback="This duplicate cannot replace the note.")
        assert isinstance(original.decision, Future) and original.decision.result(timeout=1) is True
        assert not original.consume()
        continuation = original.approval_feedback()
        assert continuation.text == "Consider one target only."
        before_sample = binding.authorize("tool", TOOL, {})
        assert not before_sample.consume()
        if expire:
            with host.owner._guard:
                host.owner._approvals[pending["approval_id"]].deadline = monotonic() - 1
        continuation.sample_received()
        assert not original.consume() and not before_sample.consume()
        after_sample = binding.authorize("tool", TOOL, {})
        if expire:
            assert not after_sample.decision.done() and not after_sample.consume()
        else:
            assert after_sample.approval_feedback() is None
            assert after_sample.consume() and not after_sample.consume()
    finally:
        host.owner.close()


def test_cold_approval_preview_respects_requester_and_note_never_revives_authority(tmp_path):
    host = Host(tmp_path, tool_options=lambda: (TOOL,),
                policy_capability=lambda *_: ToolCapability("approvable", preview={"target": "one"}))
    requester = host.actor
    reader = FrameworkActor("another-approver", WORKSPACE, features=frozenset({"session.read", "session.approve"}))
    note = "Unstored approval note"
    explanation = "Review the named file for this request."
    try:
        row = host.create()
        target = scope(row)
        host.owner.set_grant(**target, subject_id=reader.subject_id, rights=frozenset({"read", "approve"}),
                             expected_revision=row["revision"], registered_actor=reader)
        binding = host.owner.issue_binding(**target)
        start(binding)
        original = binding.authorize_tool_with_explanation(TOOL, {}, explanation)
        approval = pending_event(host, row)
        assert approval["preview"]["model_explanation"] == explanation
        assert resolve(host, row, approval, approval_feedback=note)["status"] == "approved"
        assert not original.consume()
        raw = host.owner._history.read(target["conversation_id"]).events
        saved, = [event for event in raw if event["kind"] == "approval.requested"]
        assert saved["version"] == 2 and saved["payload"]["_approval_preview_subject"] == requester.subject_id
        assert note not in json.dumps(raw)

        host.owner.close()
        host.reopen()
        host.login(reader)
        readback = host.owner.read_events(**target)
        other_preview, = [event for event in readback["events"] if event["kind"] == "approval.requested"]
        assert other_preview["version"] == 1 and other_preview["payload"]["preview"] == {}
        assert "_approval_preview_subject" not in other_preview["payload"]
        host.login(requester)
        allowed = host.owner.read_events(**target)
        prior_request, = [event for event in allowed["events"] if event["kind"] == "approval.requested"]
        assert prior_request["payload"]["preview"]["model_explanation"] == explanation
        assert any(event["kind"] == "turn.state" and event["payload"]["state"] == "unknown"
                   and event["payload"]["code"] == "conversation.framework.reopened_without_execution"
                   for event in allowed["events"])
        assert note not in json.dumps(allowed) and "_approval_preview_subject" not in json.dumps(allowed)
        with pytest.raises(FrameworkError, match="approval_denied"):
            resolve(host, row, approval, approval_feedback=note)
    finally:
        host.owner.close()
