"""Original MCP disclosure and private failure evidence at model dispatch."""

import gc
import json
from threading import RLock
from time import monotonic
from types import SimpleNamespace
from weakref import ref

import httpx
import pytest

from core.conversation_framework import native_host, owner
from core.conversation_framework.sequence_effect_lease import MCP_DESCRIPTOR_REF
from core.shared.sequence_mcp_wire import MCP_BORROW_OPERATION, MCP_BORROW_ROUTE
from core.yichen_llm_workbench.providers import ProviderExecutionError
from core.yichen_llm_workbench.v2 import sequence_mcp_transport
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from core.yichen_llm_workbench.v2.agent_runtime.runtime import InteractiveAgentRuntime
from core.yichen_llm_workbench.v2.sequence_skill_transport import SkillUnavailable
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.test_conversation_engineering import native
from tests.yichen_llm_workbench.test_conversation_framework import scope, start, uid
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


_PACKAGE = "user.tools.catalog_lifetime_fixture"
_CALL_ID = "original_mcp_call"
_ARGS = {"package_id": _PACKAGE, "arguments": {"label": "test"}}
_EXACT_OFFER = {"package_id": _PACKAGE, "version": "1.0.0", "resource_sha256": "a" * 64,
    "label": "Synthetic fixture", "tool_name": "echo", "timeout_seconds": 5,
    "input_schema": {"type": "object", "properties": {"label": {"type": "string"}},
                     "required": ["label"], "additionalProperties": False}}
_CATALOG_CODE = "llm.interactive.sequence_catalog_changed"
_SKILL_CODE = "llm.interactive.sequence_skill_unavailable"


class _CatalogPeer:
    def __init__(self):
        self.rows = [_EXACT_OFFER]
        self.requests = []

    def request(self, *, parent_request_id, operation, payload, timeout_seconds):
        assert (parent_request_id, operation) == (MCP_BORROW_ROUTE, MCP_BORROW_OPERATION)
        self.requests.append(payload)
        assert payload["kind"] == "offer", "The unapproved call must never submit or connect"
        package = payload["package_id"]
        if package is None:
            return {"state": "available", "offers": self.rows}
        return {"state": "available", "offer": next((row for row in self.rows if row["package_id"] == package), None)}


@pytest.mark.parametrize("revoked", [False, True], ids=["unchanged", "revoked"])
def test_after_a_long_approval_wait_mcp_rechecks_before_the_original_turn_resumes(tmp_path, monkeypatch, revoked):
    offset = [0.0]

    def clock():
        return monotonic() + offset[0]

    monkeypatch.setattr(owner, "monotonic", clock)
    monkeypatch.setattr(sequence_mcp_transport, "monotonic", clock, raising=False)  # The old transport had its own clock.
    peer = _CatalogPeer()
    wires = []

    def respond(request):
        wire = json.loads(request.content)
        wires.append(wire)
        assert _PACKAGE in json.dumps(wire)
        if len(wires) == 1:
            tool = tool_function_name(MCP_DESCRIPTOR_REF)
            assert tool in {item["function"]["name"] for item in wire["tools"]}
            message, reason = {"content": "", "tool_calls": [{"id": _CALL_ID, "type": "function",
                "function": {"name": tool, "arguments": json.dumps(_ARGS)}}]}, "tool_calls"
        else:
            message, reason = {"content": "The external call was not executed."}, "stop"
        return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": reason}]})

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        sidecar = fixture.sidecar
        framework = sidecar._interactive_framework
        original_request = sidecar._host_gateway.request

        def request(**kwargs):
            call = peer.request if kwargs["operation"] == MCP_BORROW_OPERATION else original_request
            return call(**kwargs)

        monkeypatch.setattr(sidecar._host_gateway, "request", request)
        monkeypatch.setattr(framework, "_tool_options", lambda: (MCP_DESCRIPTOR_REF,))

        def invoke(operation, *, failure=None, **payload):
            reply = _call(sidecar, native_host.NATIVE_INVOKE, {"owner_person_id": "local-person",
                "subject_id": "mcp-lifetime-fixture", "workspace_id": "workbench", "identity_epoch": "fixture",
                "operation": operation, "payload": payload})
            assert reply.failure == (None if failure is None else (failure, False)), (operation, reply.failure)
            return reply.completed

        target = scope(invoke("conversation.framework.session.create", mutation_id=uid(), project_id=None,
            title="Synthetic MCP lifetime", permission_mode="full")["session"])
        original = invoke("llm.interactive.turn.start", **target, request_id=uid(), text="Ask before calling the fixture.")
        turn_id = original["turn_id"]
        events, cursor = [], 0

        def read_until(kind, **fields):
            nonlocal cursor
            deadline = monotonic() + 10
            while monotonic() < deadline:
                for event in events:
                    if event["kind"] == kind and all(event["payload"].get(k) == v for k, v in fields.items()):
                        return event["payload"]
                page = invoke("llm.interactive.events.read", **target, after_sequence=cursor, wait_ms=500)
                assert not page["tail_incomplete"]
                cursor = page["next_sequence"]
                events.extend(page["events"])
            pytest.fail(f"Missing {kind} {fields}: {events[-8:]!r}")

        prompt = read_until("approval.requested", turn_id=turn_id)
        read_until("tool.state", turn_id=turn_id, state="waiting_approval")
        assert len(wires) == 1 and prompt["mode"] == "user_approval"
        pending = framework._approvals[prompt["approval_id"]]
        proof = {key: prompt[key] for key in ("approval_id", "action_sha256", "permission_revision")}
        before = len(peer.requests)
        if revoked:
            peer.rows = []
        assert pending.deadline - monotonic() > 300
        offset[0] = pending.deadline - monotonic() + 1
        framework._expire_approval(pending, pending.deadline)
        invoke("conversation.framework.approval.resolve", **target, **proof, decision="approve",
               failure="conversation.framework.approval_expired")
        terminal = read_until("turn.state", turn_id=turn_id, state="failed" if revoked else "completed")
        assert terminal["turn_epoch"] == original["turn_epoch"]
        [settlement] = [event["payload"] for event in events if event["kind"] == "approval.resolved"]
        assert settlement["status"] == "expired" and settlement["approval_id"] == prompt["approval_id"]
        [native_recheck] = peer.requests[before:]
        assert native_recheck["package_id"] is None and native_recheck["scope"]["conversation_id"] == target["conversation_id"]
        assert len(wires) == (1 if revoked else 2)
        if revoked:
            assert terminal["code"] == _CATALOG_CODE and terminal["sequence_failure_source"] == "mcp"
        else:
            [result] = [m for m in wires[1]["messages"] if m.get("tool_call_id") == _CALL_ID]
            assert json.loads(result["content"]) == {"error": "tool_denied", "executed": False, "reason_code": "approval_expired"}
            assert "sequence_failure_source" not in terminal
        assert turn_id not in framework._shared_mcp._offers


def test_mcp_disclosures_never_evict_live_pins_or_follow_a_replacement_binding(native, monkeypatch):
    framework, gateway, invoke, session = native
    peer = _CatalogPeer()
    gateway.extra_tool_refs = (MCP_DESCRIPTOR_REF,)
    monkeypatch.setattr(gateway, "request", peer.request)
    monkeypatch.setattr(sequence_mcp_transport, "_MAX_DISCLOSURES", 2)
    target, first = session(None)
    _, second = session(None)
    _, newcomer = session(None)
    first_turn, second_turn, next_turn = (start(binding)["turn_id"] for binding in (first, second, newcomer))
    discover, current = framework.discover_shared_sequence_mcp, framework.shared_sequence_mcp_disclosure_current
    assert discover(first, first_turn) and discover(second, second_turn) and not discover(newcomer, next_turn)
    assert current(first, first_turn) and current(second, second_turn)
    other_binding = invoke("llm.interactive.model_options", **target)
    assert not current(other_binding, first_turn) and not current(first, second_turn)
    native_scope = framework.native_sequence_scope(first)
    live = framework._shared_mcp.policy
    assert live(first, first_turn, native_scope, _ARGS).requires_human_approval
    added = {**_EXACT_OFFER, "package_id": "user.tools.another_fixture"}
    peer.rows = [_EXACT_OFFER, added]
    assert current(first, first_turn)  # An added package doesn't alter an original pin.
    assert live(first, first_turn, native_scope, {**_ARGS, "package_id": added["package_id"]}).disposition == "denied"
    peer.rows = [{**_EXACT_OFFER, "resource_sha256": "b" * 64}]
    assert not discover(first, first_turn) and not current(first, first_turn)
    assert live(first, first_turn, native_scope, _ARGS).disposition == "denied"

    first.transition(first_turn, "cancelling")
    assert first_turn not in framework._shared_mcp._offers and not current(first, first_turn)
    weak_binding = ref(second)
    del second
    gc.collect()
    assert weak_binding() is None
    assert discover(newcomer, next_turn)
    assert set(framework._shared_mcp._offers) == {next_turn}
    framework.close()
    assert not framework._shared_mcp._offers and not current(newcomer, next_turn)


def test_mcp_discovery_cannot_keep_a_late_registration_after_retirement(native, monkeypatch):
    framework, gateway, _, session = native
    peer = _CatalogPeer()
    monkeypatch.setattr(gateway, "request", peer.request)
    _, binding = session(None)
    turn_id = start(binding)["turn_id"]
    transport = framework._shared_mcp
    scope = transport._turn_scope

    def retire_in_flight(*args):
        if turn_id in transport._offers:
            binding.transition(turn_id, "cancelling")
        return scope(*args)

    monkeypatch.setattr(transport, "_turn_scope", retire_in_flight)
    assert not framework.discover_shared_sequence_mcp(binding, turn_id)
    assert [item["kind"] for item in peer.requests] == ["offer"] and turn_id not in transport._offers


@pytest.mark.parametrize(("source", "code"), [
    ("skill_pin", _SKILL_CODE), ("skill_offer", _SKILL_CODE), ("mcp", _CATALOG_CODE),
    ("browser", _CATALOG_CODE), ("engineering", _CATALOG_CODE), ("workbench_control", _CATALOG_CODE),
])
def test_each_model_check_keeps_its_old_code_and_only_fixed_source_in_the_terminal(source, code):
    def rejected_pin():
        raise SkillUnavailable("private-detail-never-in-turn-event")

    runtime = InteractiveAgentRuntime(kernel=None, effects=None, validate_binding=lambda _: True,
        sequence_transport=SimpleNamespace(shared_mcp_disclosure_current=lambda *_: False))
    runtime.model_authorized = lambda _: True
    runtime._browser_visibility = lambda *_, **__: None
    runtime._event = lambda _turn, kind, payload: (kind, payload)
    binding = SimpleNamespace(check_sequence_skill_offers=lambda _: False, transition=lambda *_: None)
    turn = SimpleNamespace(changed=RLock(), binding=binding, turn_id=uid(), workbench_control_revisions=
        {"fixture-resource": 1} if source == "workbench_control" else {},
        browser_sequence_revision=1 if source == "browser" else None,
        engineering_sequence_revision=1 if source == "engineering" else None,
        sequence_skill=SimpleNamespace(assert_current=rejected_pin) if source == "skill_pin" else None,
        sequence_skills_disclosed=source == "skill_offer", sequence_mcp_disclosed=source == "mcp",
        sequence_failure_source=None, started_ns=None, continuable=False, budget_refusal=None)
    with pytest.raises(ProviderExecutionError) as failure:
        runtime._record_effect(turn, "model_check", {"interactive_kind": "model"}, attempt_id=uid())
    assert failure.value.code == code and "private-detail" not in str(failure.value)
    assert runtime._state(turn, "failed", code) == ("turn.state", {
        "state": "failed", "code": code, "sequence_failure_source": source})
    assert runtime._state(turn, "unknown", "llm.interactive.outcome_unknown") == ("turn.state", {
        "state": "unknown", "code": "llm.interactive.outcome_unknown"})
