from types import SimpleNamespace
from uuid import uuid4
from concurrent.futures import Future

import pytest

from core.conversation_framework.native_host import NativeConversationHost
from core.shared.sequence_tool_groups import BROWSER_PACKAGE_ID, BROWSER_PACKAGE_SHA256, BROWSER_PACKAGE_VERSION
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.tools.web import WEB_OPEN_DESCRIPTOR_REF, WEB_SEARCH_DESCRIPTOR_REF


BROWSER_OPEN_REF = "tool-package:" + canonical_sha256([
    BROWSER_PACKAGE_ID, BROWSER_PACKAGE_VERSION, BROWSER_PACKAGE_SHA256, "browser_service.open",
])


def wire(operation, payload):
    return {"owner_person_id": "local-person", "subject_id": "native-principal", "workspace_id": "local-workspace",
            "identity_epoch": "identity-session", "operation": "conversation.framework." + operation, "payload": payload}


@pytest.mark.parametrize("mode,custom,expected", [
    ("full", None, True), ("custom", None, False), ("user_approval", None, "human"),
    ("auto_review", None, "human"), ("custom", "allow", "human"), ("custom", "auto_review", "human"),
])
def test_public_web_uses_conversation_policy_without_unrelated_authority(tmp_path, mode, custom, expected):
    reviews = []
    refs = (WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF, BROWSER_OPEN_REF)

    def review(model, request):
        reviews.append((model, request))
        decision = Future()
        decision.set_result(True)
        return decision

    host = NativeConversationHost(roots=SimpleNamespace(data_root=tmp_path), model_options=lambda: (),
        tool_options=lambda: refs, gateway=object(), approval_model_ref=lambda actor, scope: "approval-model", review_action=review)
    try:
        with host.invocation(wire("permissions.set", {"kind": "defaults", "expected_revision": 0,
                "default_mode": mode, "custom_rules": {} if custom is None else dict.fromkeys(refs, custom),
                "review_risk_rules": {"medium": "allow", "high": "allow"}})) as incoming:
            host.dispatch(incoming.operation, incoming.payload)
        with host.invocation(wire("session.create", {"mutation_id": uuid4().hex, "project_id": None,
                "title": "Web", "permission_mode": mode})) as incoming:
            session = host.dispatch(incoming.operation, incoming.payload)["session"]
            binding = host.issue_binding(session["project_id"], session["session"]["conversation_id"])
        command = {"request_id": uuid4().hex, "request_sha256": "a" * 64, "turn_id": uuid4().hex,
                   "turn_epoch": uuid4().hex, "action": "start", "disposition": "accepted",
                   "model_option_ref": "test-model", "text": "test"}
        binding.append_event(uuid4().hex, "turn.command", command)
        binding.transition(command["turn_id"], "queued")
        binding.transition(command["turn_id"], "running")
        binding.append_event(uuid4().hex, "turn.state", {"turn_id": command["turn_id"],
                             "turn_epoch": command["turn_epoch"], "state": "running"})
        for ref, args in ((WEB_SEARCH_DESCRIPTOR_REF, {"query": "public documentation"}),
                          (WEB_OPEN_DESCRIPTOR_REF, {"url": "https://example.com/docs"}),
                          (BROWSER_OPEN_REF, {"destination": "https://example.com/docs"})):
            result = binding.authorize("tool", ref, args)
            if expected == "human":
                assert isinstance(result, InteractiveApprovalRequired)
                assert not result.decision.done()
            else:
                assert result is expected
        assert not reviews
        assert binding.authorize("tool", "beichen.channels.apply", {}) is False
        assert binding.authorize("tool", WEB_OPEN_DESCRIPTOR_REF, {"url": "http://127.0.0.1/private"}) is False
    finally:
        host.close()


@pytest.mark.parametrize("url", ["file:///C:/private", "http://localhost/", "http://[::1]/", "http://10.0.0.1/",
    "https://username:password@example.com/", "https://example.com:\n/", None, 123])
def test_web_approval_never_turns_local_or_invalid_targets_into_public_reads(tmp_path, url):
    host = NativeConversationHost(roots=SimpleNamespace(data_root=tmp_path), model_options=lambda: (),
        tool_options=lambda: (WEB_OPEN_DESCRIPTOR_REF,), gateway=object())
    try:
        with host.invocation(wire("session.create", {"mutation_id": uuid4().hex, "project_id": None,
                "title": "Invalid web target", "permission_mode": "full"})) as incoming:
            session = host.dispatch(incoming.operation, incoming.payload)["session"]
            binding = host.issue_binding(session["project_id"], session["session"]["conversation_id"])
        assert binding.authorize("tool", WEB_OPEN_DESCRIPTOR_REF, {"url": url}) is False
    finally:
        host.close()
