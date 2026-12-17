"""Private Workbench Skill disclosure across a real, isolated approval wait."""

import gc
import json
from time import monotonic
from weakref import ref

import httpx
import pytest

from core.conversation_framework import FrameworkError, native_host, owner
from core.conversation_framework.agents import AGENT_DESCRIPTOR_REF
from core.shared.sequence_skill_wire import SKILL_OPERATION, SKILL_ROUTE
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.test_conversation_engineering import native
from tests.yichen_llm_workbench.test_conversation_framework import scope, start, uid
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


_PIN = {"package_id": "beichen.notes.organize", "version": "1.1.0", "content_pin": "a" * 64}
_BODY = "Read the synthetic fixture instructions."
_CONCLUSION = "Original Workbench turn continued."
_CALL_ID = "original_skill_spawn"


class _SkillPeer:
    revision = 1
    visible = True

    def __init__(self):
        self.calls = []

    def request(self, *, parent_request_id, operation, payload, timeout_seconds):
        assert (parent_request_id, operation) == (SKILL_ROUTE, SKILL_OPERATION)
        kind = payload["kind"]
        self.calls.append(payload)
        if kind == "offer":
            offers = [{"pin": _PIN, "name": "Synthetic note Skill", "description": "Fixture only",
                       "revision": self.revision}] if self.visible else []
            return {"state": "available", "offers": offers}
        if not self.visible or payload["pin"] != _PIN:
            return {"state": "unavailable"}
        if kind == "check":
            return {"state": "available", "revision": self.revision}
        assert kind == "activate" and payload["revision"] == self.revision
        return {"state": "available", "material": _BODY}


def _response(message, reason="stop"):
    return httpx.Response(200, json={"choices": [{"message": message, "finish_reason": reason}],
        "usage": {"prompt_tokens": 100, "completion_tokens": 5, "total_tokens": 105}})


@pytest.mark.parametrize("expired", [False, True], ids=["approve_before_cutoff", "expire_then_reply"])
def test_original_turn_keeps_its_disclosure_past_the_old_cache_cutoff(tmp_path, monkeypatch, expired):
    offset = [0.0]

    def clock():
        return monotonic() + offset[0]

    monkeypatch.setattr(owner, "monotonic", clock)
    monkeypatch.setattr(native_host, "monotonic", clock)
    peer = _SkillPeer()
    main, child, first_dispatch = [], [], []

    def respond(request):
        wire = json.loads(request.content)
        prompt = json.dumps(wire)
        if _BODY in prompt:
            child.append(wire)
            return _response({"content": "Synthetic child finished."})
        main.append(wire)
        assert _PIN["content_pin"] in prompt
        if len(main) == 1:
            first_dispatch.append(clock())
            offset[0] += 8  # The human card starts after the original disclosure.
            tool = tool_function_name(AGENT_DESCRIPTOR_REF)
            assert tool in {item["function"]["name"] for item in wire["tools"]}
            args = {"action": "spawn", "text": "Use the exact offered Skill.", "skill_ref": _PIN["content_pin"]}
            return _response({"content": "", "tool_calls": [{"id": _CALL_ID, "type": "function",
                              "function": {"name": tool, "arguments": json.dumps(args)}}]}, "tool_calls")
        return _response({"content": _CONCLUSION})

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        sidecar = fixture.sidecar
        framework = sidecar._interactive_framework
        gateway_request = sidecar._host_gateway.request

        def transport(**kwargs):
            request = peer.request if kwargs["operation"] == SKILL_OPERATION else gateway_request
            return request(**kwargs)

        monkeypatch.setattr(sidecar._host_gateway, "request", transport)
        monkeypatch.setattr(framework, "_tool_options", lambda: (AGENT_DESCRIPTOR_REF,))
        settings = fixture.kernel.configuration.settings_store.load()
        updated = fixture.control.call({"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "enroll-skill-child-for-approval-test", "expected_settings_revision": settings.revision,
            "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 2}})
        assert updated.error is None

        def invoke(operation, *, failure=None, **payload):
            reply = _call(sidecar, native_host.NATIVE_INVOKE, {
                "owner_person_id": "local-person", "subject_id": "skill-approval-fixture", "workspace_id": "workbench",
                "identity_epoch": "fixture", "operation": operation, "payload": payload,
            })
            assert reply.failure == (None if failure is None else (failure, False)), (operation, reply.failure)
            return reply.completed

        target = scope(invoke("conversation.framework.session.create", mutation_id=uid(), project_id=None,
                              title="Skill approval fixture", permission_mode="user_approval")["session"])
        original = invoke("llm.interactive.turn.start", **target, request_id=uid(), text="Use only the offered Skill.")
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
                cursor = page["next_sequence"]
                assert not page["tail_incomplete"]
                events.extend(page["events"])
                failures = [event["payload"] for event in page["events"] if event["kind"] == "turn.state"
                            and event["payload"]["state"] in {"failed", "unknown", "interrupted"}]
                assert not failures, (failures, [call["kind"] for call in peer.calls], len(main), len(child))
            pytest.fail(f"Missing {kind} {fields}: {events[-8:]!r}")

        prompt = read_until("approval.requested", turn_id=turn_id)
        read_until("tool.state", turn_id=turn_id, state="waiting_approval")
        assert prompt["preview"]["skill"] == {"name": "Synthetic note Skill", **_PIN}
        pending = framework._approvals[prompt["approval_id"]]
        assert pending.deadline > first_dispatch[0] + owner._HUMAN_APPROVAL_SECONDS
        proof = {key: prompt[key] for key in ("approval_id", "action_sha256", "permission_revision")}
        offset[0] = pending.deadline - monotonic() + (0 if expired else -3)
        assert clock() > first_dispatch[0] + owner._HUMAN_APPROVAL_SECONDS
        if expired:
            framework._expire_approval(pending, pending.deadline)
            invoke("conversation.framework.approval.resolve", **target, **proof, decision="approve",
                   failure="conversation.framework.approval_expired")
        else:
            receipt = invoke("conversation.framework.approval.resolve", **target, **proof, decision="approve")
            assert receipt["status"] == "approved"

        terminal = read_until("turn.state", turn_id=turn_id, state="completed")
        assert terminal["turn_epoch"] == original["turn_epoch"]
        assert len(main) == 2 and len(child) == int(not expired)
        [result] = [item for item in main[1]["messages"] if item.get("tool_call_id") == _CALL_ID]
        result = json.loads(result["content"])
        settlements = [event["payload"] for event in events if event["kind"] == "approval.resolved"]
        assert all(item["approval_id"] == prompt["approval_id"] for item in settlements)
        assert [item["status"] for item in settlements] == (["expired"] if expired else ["approved", "consumed"])
        if expired:
            assert result == {"error": "tool_denied", "executed": False, "reason_code": "approval_expired"}
        else:
            assert result["status"] == "succeeded"
        assert [call["kind"] for call in peer.calls].count("activate") == int(not expired)
        assert all(call["scope"]["conversation_id"] == target["conversation_id"] for call in peer.calls)
        assert turn_id not in framework._sequence_skill_offers


def test_disclosure_is_weak_bounded_and_not_transferred_between_live_turns(native, monkeypatch):
    framework, gateway, invoke, session = native
    peer = _SkillPeer()
    monkeypatch.setattr(gateway, "request", peer.request)
    monkeypatch.setattr(native_host, "_MAX_SEQUENCE_SKILL_DISCLOSURES", 2)
    target, first = session(None)
    _, second = session(None)
    _, newcomer = session(None)
    first_turn, second_turn, next_turn = (start(binding)["turn_id"] for binding in (first, second, newcomer))
    assert first.discover_sequence_skills(first_turn) and second.discover_sequence_skills(second_turn)
    assert not newcomer.discover_sequence_skills(next_turn)
    assert first.check_sequence_skill_offers(first_turn) and second.check_sequence_skill_offers(second_turn)
    count = len(peer.calls)
    replacement = invoke("llm.interactive.model_options", **target)
    assert not replacement.check_sequence_skill_offers(first_turn)
    assert not second.check_sequence_skill_offers(first_turn)
    assert len(peer.calls) == count

    peer.revision += 1
    assert not second.check_sequence_skill_offers(second_turn)
    assert not second.discover_sequence_skills(second_turn)  # The original disclosure must not be replaced.
    with pytest.raises(FrameworkError, match="agent_skill_unavailable"):
        framework._select_agent_skill(framework._issued[second], _PIN["content_pin"])
    peer.revision -= 1
    peer.visible = False
    assert not second.check_sequence_skill_offers(second_turn)
    peer.visible = True
    assert second.check_sequence_skill_offers(second_turn)

    first.transition(first_turn, "cancelling")
    assert first_turn not in framework._sequence_skill_offers
    ghost = ref(second)
    del second
    gc.collect()
    assert ghost() is None
    assert newcomer.discover_sequence_skills(next_turn)
    assert set(framework._sequence_skill_offers) == {next_turn}

    with pytest.raises(FrameworkError, match="native_identity_changed"):
        with framework.invocation({"owner_person_id": "local-person", "subject_id": "native-engineering-test",
            "workspace_id": "workspace", "identity_epoch": "different", "operation": "llm.interactive.model_options",
            "payload": target}):
            pytest.fail("A new identity cannot enter the existing host")
    framework.close()
    assert not framework._sequence_skill_offers and not newcomer.check_sequence_skill_offers(next_turn)
