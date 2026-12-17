from __future__ import annotations

import hashlib
import json
from concurrent.futures import Future
from copy import deepcopy
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Event, RLock, Thread
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.beichen_hub.furnace_private import CHECK_OPERATION, PREFIX, FurnaceError, FurnacePrivateOwner, _require_review
from core.beichen_hub.llm_gateway import LLMCoreGateway
from core.beichen_hub.runtime_config import HubRuntimeConfig
from core.conversation_framework import owner as conversation_owner
from core.conversation_framework.contracts import ApprovalReview, ApprovalReviewDecision, ToolCapability
from core.conversation_framework.native_host import NATIVE_INVOKE, NativeConversationHost
from core.llm_core.approval_evidence import MAX_REVIEW_USER_BYTES, bounded_review_user_intent
from core.llm_core.bundled_local_channel import COMPACT_REVIEW_MODEL_INSTRUCTIONS, INTENT_REVIEW_MODEL_INSTRUCTIONS
from core.llm_core.contracts import ErrorInfo
from core.llm_core.remote_call.base import ProviderError
from core.llm_core.runtime import LLMCoreRuntime
from core.yichen_llm_workbench import providers
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2 import approval_review
from core.yichen_llm_workbench.v2.approval_review import ApprovalReviewUnavailable, _decode_decision
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveReviewInputs
from core.yichen_llm_workbench.v2.agent_runtime.runtime import InteractiveAgentRuntime
from core.yichen_llm_workbench.v2.agent_runtime.timeline import timing_facts
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.standard_port_contracts import StandardControlApplyRequest
from core.yichen_llm_workbench.v2.task_runtime_provider import CurrentTaskProviderAdapter
from core.yichen_llm_workbench.v2.tools.data_chart import DATA_CHART_DESCRIPTOR_REF

from ..channel_fixture import apply_fixture_channel
from .test_sidecar_runtime import _call, _put_provider_payload, _runtime


def test_old_settings_command_fingerprint_and_explicit_review_clear():
    old = {"schema_version": "2.0", "operation": "llm.control.apply", "expected_settings_revision": 1,
           "caller_idempotency_key": "old-command", "patch": {"default_main_model_ref": "model:fixture"}}
    parsed = StandardControlApplyRequest.model_validate(old)
    legacy_patch = dict.fromkeys(("default_main_model_ref", "role_default_model_refs", "allowed_child_model_refs",
        "child_model_selection_policy", "default_reasoning_option_ref", "active_main_slots", "child_slots_per_main",
        "compression_target_tokens", "agent_name_display_locale"))
    legacy_patch.update(old["patch"])
    assert canonical_sha256(parsed) == canonical_sha256({**old, "patch": legacy_patch})
    clear = StandardControlApplyRequest.model_validate({**old, "patch": {"default_approval_model_ref": None}})
    assert clear.patch.model_dump(mode="json", exclude_unset=True) == {"default_approval_model_ref": None}
    assert canonical_sha256(clear) != canonical_sha256(parsed)


def test_review_decision_is_exact_no_tool_or_duplicate_fields():
    review = ApprovalReview("a" * 32, "subject", "project", "session", "tool", "guide", "b" * 64, "c" * 64, {})
    proof = {"approval_id": review.approval_id, "action_sha256": review.action_sha256,
             "permission_revision": review.permission_revision}
    approve = json.dumps({**proof, "decision": "approve"})
    assert _decode_decision(review, {"data": {"text": approve, "finish_reason": "stop"}}) == ApprovalReviewDecision("approve")
    for outcome in ("approve", "escalate_user"):
        compact = {"data": {"text": json.dumps({"decision": outcome}), "finish_reason": "stop"}}
        assert _decode_decision(review, compact, compact=True) == ApprovalReviewDecision(outcome)
        with pytest.raises(ApprovalReviewUnavailable, match="approval_review_unavailable"):
            _decode_decision(review, compact)
    for decision in ("deny", "escalate_user"):
        assert _decode_decision(review, {"data": {"text": json.dumps({**proof, "decision": decision})}}) == ApprovalReviewDecision("escalate_user")
    for result, cause in (
        ({"text": approve, "tool_calls": [{"name": "dangerous"}]}, "invalid_completion"),
        ({"text": approve, "finish_reason": "length"}, "invalid_completion"),
        ({"text": '```json\n' + approve + '\n```'}, "invalid_json"),
        ({"text": approve[:-1] + ', "decision": "approve"}'}, "duplicate_field"),
        ({"text": json.dumps({**proof, "decision": "approve", "extra": True})}, "invalid_fields"),
        ({"text": json.dumps({**proof, "decision": "approve", "permission_revision": "d" * 64})}, "proof_mismatch"),
        ({"text": json.dumps({**proof, "decision": "hard_deny"})}, "invalid_decision"),
    ):
        for compact in (False, True):
            with pytest.raises(ApprovalReviewUnavailable) as error:
                _decode_decision(review, {"data": result}, compact=compact)
            assert error.value.reason == cause


def test_review_decision_carries_only_a_bounded_public_reason():
    review = ApprovalReview("a" * 32, "subject", "project", "session", "tool", "guide", "b" * 64, "c" * 64, {})
    decision = {"decision": "deny", "reason": "  The proposed effect is outside the requested scope.  "}
    response = lambda body: {"data": {"text": json.dumps(body)}}
    expected = ApprovalReviewDecision("escalate_user", "The proposed effect is outside the requested scope.")
    assert _decode_decision(review, response(decision), compact=True) == expected
    assert _decode_decision(review, response({**approval_review._proof(review), **decision})) == expected
    for invalid in (None, [], "", "x" * 513, "line\x00break", "\ud800"):
        with pytest.raises(ApprovalReviewUnavailable) as error:
            _decode_decision(review, response({**decision, "reason": invalid}), compact=True)
        assert error.value.reason == "invalid_fields"
    with pytest.raises(ApprovalReviewUnavailable):
        _decode_decision(review, response({**decision, "analysis": "not a public reason"}), compact=True)


def test_review_intent_filters_delegated_other_owner_and_stale_sources():
    actor, direct, steer, delegated, child, other, revoked = (object() for _ in range(7))

    def context(**fields):
        return SimpleNamespace(**{"actor": actor, "history_id": "this-dialogue", "agent_uid": "agent", "agent_owner_epoch": 2,
            "child": None, "control_subject": None, "control_current": None, "effect_current": None, "append_start": None,
            **fields})

    primary = context()
    revoked_context = context()

    def bound(sender, right):
        assert right == "send"
        if sender is revoked_context:
            raise conversation_owner.FrameworkError("actor_denied")

    host = SimpleNamespace(_direct_user_context=conversation_owner.ConversationFramework._direct_user_context,
        _issued={direct: primary, steer: context(), delegated: context(append_start=lambda: None), child: context(child=object()),
                 other: context(agent_owner_epoch=1), revoked: revoked_context}, _bound_scope=bound)
    evidence = InteractiveReviewInputs("turn", "epoch", ((direct, "Read only."), (steer, "Only inspect file A."),
        (delegated, "Model forwarded a request."), (child, "Child proposed a grant."),
        (other, "Stale owner approval."), (revoked, "Old user binding.")), True)
    read = conversation_owner.ConversationFramework._review_user_intent
    intent = read(host, primary, evidence, "turn", "epoch")
    assert intent.messages == ("Read only.", "Only inspect file A.") and not intent.complete
    assert read(host, host._issued[delegated], evidence, "turn", "epoch") is None
    assert read(host, primary, evidence, "turn", "wrong-epoch") is None
    long = "x" * MAX_REVIEW_USER_BYTES + "Do not write the file."
    bounded = bounded_review_user_intent((long, "retain this entire update"), complete=True)
    assert bounded.messages == ("retain this entire update",) and not bounded.complete


def test_review_inputs_share_admitted_user_messages_but_not_question_answers_or_waiting_steers():
    binding, queued_author = object(), object()
    original = "\u53ea\u8bfb\u53d6\u8fd9\u4efd\u6587\u6863\uff0c\u4e0d\u4fee\u6539"
    turn = SimpleNamespace(changed=RLock(), turn_id="turn", turn_epoch="epoch", binding=binding,
        receipt={"action": "queue", "text": original}, review_user_updates=((queued_author, "Only inspect the first page."),),
        review_user_updates_omitted=False, steers=["Not yet included in a provider request."])
    inputs = InteractiveAgentRuntime._review_inputs(turn)
    assert inputs.messages == ((binding, original), (queued_author, "Only inspect the first page."))
    turn.receipt["question_reply"] = {"question_id": "response-to-question"}
    assert InteractiveAgentRuntime._review_inputs(turn).messages == ((queued_author, "Only inspect the first page."),)


def test_furnace_pins_exact_private_reviewer_evidence_and_rejects_spoofed_sources():
    proof = {"approval_id": "a" * 32, "permission_revision": "b" * 64, "action_sha256": "c" * 64}
    data = {**proof, "tool": "read_fixture", "preview": {"target": "notes.txt"}, "owner_authorization": "covered",
            "model_explanation": "Read the notes.",
            "user_intent": {"source": "direct_workbench_user", "messages": ["Only read these notes."], "complete": True}}

    def inputs(payload, instructions=INTENT_REVIEW_MODEL_INSTRUCTIONS):
        return {"messages": [{"role": role, "content": [{"type": "text", "text": text}]} for role, text in
                              (("system", instructions), ("user", json.dumps(payload)))]}

    def bind_evidence(payload):
        return {**proof, "review_input_sha256": hashlib.sha256(json.dumps(payload).encode("utf-8")).hexdigest()}

    def authorize(payload, *, bound=None, bundled=False, instructions=INTENT_REVIEW_MODEL_INSTRUCTIONS):
        return _require_review(inputs(payload, instructions),
            {"provider_options": {}, **({"response_format": "json_object"} if bundled else {})},
            bind_evidence(payload) if bound is None else bound, False, [], {}, bundled=bundled)

    assert authorize(data) is None and authorize(data, bundled=True) is None
    forged = deepcopy(data)
    forged["user_intent"]["messages"] = ["An unbound replacement claims user authorization."]
    with pytest.raises(FurnaceError, match="authority_revoked"):
        authorize(forged, bound=bind_evidence(data))
    forged["user_intent"]["source"] = "agent_message"
    with pytest.raises(FurnaceError, match="authority_revoked"):
        authorize(forged)
    with pytest.raises(FurnaceError, match="authority_revoked"):
        authorize({**data, "conversation": "arbitrary whole history"})
    with pytest.raises(FurnaceError, match="authority_revoked"):
        authorize(data, instructions=COMPACT_REVIEW_MODEL_INSTRUCTIONS)


@pytest.mark.parametrize("framework_deadline, until", [(None, 160.25), (123.75, 120.75), (300.5, 160.25)])
def test_review_retries_keep_the_original_cutoff(monkeypatch, framework_deadline, until):
    review = ApprovalReview("a" * 32, "subject", "project", "session", "tool", "guide", "b" * 64, "c" * 64, {})
    clock = 100.25
    calls, releases = [], []
    kernel = SimpleNamespace(_release_furnace_snapshot=releases.append)
    monkeypatch.setattr(approval_review, "time", SimpleNamespace(monotonic=lambda: clock))

    def execute_attempt(_kernel, _model_ref, _review, _is_current, _cancelled, _record, cutoff, cutoff_ns):
        nonlocal clock
        calls.append((cutoff, cutoff_ns))
        if len(calls) == 1:
            clock += 2
            raise ApprovalReviewUnavailable("invalid_text")
        return ApprovalReviewDecision("approve")

    monkeypatch.setattr(approval_review, "_execute_attempt", execute_attempt)
    decision = approval_review.execute_approval_review(kernel, model_ref="fixture-review", review=review,
        is_current=lambda: True, cancelled=Event(), deadline=framework_deadline)
    assert decision == ApprovalReviewDecision("approve")
    assert calls == [(until, int(until * 1_000_000_000))] * 2
    assert releases == ["approval-review-" + review.approval_id]


def test_invalidated_review_releases_only_its_lane_slot(tmp_path, monkeypatch):
    runtime, *_ = _runtime(tmp_path)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    model = provider_model_option_ref("yichen_local", "local_chat")
    reviews = [ApprovalReview(uuid4().hex, "subject", "project", "session", "tool", "guide",
                              "b" * 64, "c" * 64, {}) for _ in range(3)]
    ids = ["approval-review-" + review.approval_id for review in reviews]
    signals = {key: Future() for key in ids}
    waiting = {key: Event() for key in ids}
    consumed = {key: Event() for key in ids}
    stale, cancels = Event(), []

    def signal_for(_, owner, token):
        waiting[token.execution_id].set()
        return signals[token.execution_id]

    adapter = CurrentTaskProviderAdapter
    monkeypatch.setattr(adapter, "submit", lambda *args, **kwargs: None)
    monkeypatch.setattr(adapter, "completion_signal", signal_for)
    monkeypatch.setattr(adapter, "cancel", lambda _, owner, token: cancels.append(token.execution_id))
    monkeypatch.setattr(adapter, "wait", lambda _, owner, token, **kw: signals[token.execution_id].result(0))
    monkeypatch.setattr(adapter, "consume_terminal", lambda _, owner, token: consumed[token.execution_id].set())
    monkeypatch.setattr(adapter, "release_session", lambda _, owner: None)
    monkeypatch.setattr(approval_review, "_CANCEL_GRACE_SECONDS", 0.1)
    approval = {"physical_finished": True, "output": {"data": {"text": '{"decision":"approve"}'}}}
    runtime.start()
    try:
        snapshot = _call(runtime, "llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        applied = _call(runtime, "llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "expected_settings_revision": snapshot.completed["settings"]["settings_revision"],
            "caller_idempotency_key": uuid4().hex, "patch": {"default_approval_model_ref": model}})
        assert applied.completed["disposition"] == "applied"
        submit = runtime._host.review_interactive_action
        first = submit(model_ref=model, review=reviews[0], is_current=lambda: not stale.is_set())
        second = submit(model_ref=model, review=reviews[1], is_current=lambda: True)
        assert waiting[ids[0]].wait(3) and waiting[ids[1]].wait(3)
        stale.set()
        with pytest.raises(ApprovalReviewUnavailable) as error:
            first.result(timeout=2)
        assert error.value.failure_reason == "outcome_unknown"
        assert not second.done() and not signals[ids[0]].done()

        third = submit(model_ref=model, review=reviews[2], is_current=lambda: True)
        assert waiting[ids[2]].wait(3)
        for future, key in ((third, ids[2]), (second, ids[1])):
            signals[key].set_result(approval)
            assert future.result(timeout=3) == ApprovalReviewDecision("approve")
        signals[ids[0]].set_result(approval)
        assert consumed[ids[0]].wait(3) and first.exception() is error.value
        assert cancels == [ids[0]]
    finally:
        for signal in signals.values():
            if not signal.done():
                signal.set_result(approval)
        runtime.stop()


@pytest.mark.parametrize("via_furnace", [False, True], ids=["isolated-executor", "production-furnace"])
def test_native_dedicated_review_uses_one_real_provider_effect_and_no_task(tmp_path, monkeypatch, via_furnace):
    wires = []
    relay_rejections = []
    review_binds = []
    before_wire, release_wire = Event(), Event()
    pause_approval = Event()
    recover_after_two = Event()
    slow_chart, late_chart = "table", "text_custom"
    delayed_reviews = {name: (Event(), Event()) for name in (slow_chart, late_chart)}
    chart_name = "wb_" + hashlib.sha256(DATA_CHART_DESCRIPTOR_REF.encode()).hexdigest()[:32]
    only_user = "Check only the guide for read-only information; don't claim a chart was created."
    proposer_reason = "Check which chart input is needed before making any change."
    reviewer_reason = "The model's proposal and target require the user's confirmation."

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            assert self.path == "/v1/chat/completions"
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            wires.append(wire)
            last = wire["messages"][-1]
            reason = "stop"
            if wire["model"] == "review-only":
                if "response_format" in wire:
                    self.send_error(400, "This endpoint only supports ordinary chat")
                    return
                assert not {"response_format", "tools", "tool_choice", "functions", "enable_search", "background",
                            "previous_response_id", "conversation", "store", "text", "web_search_options"} & wire.keys()
                assert wire.get("stream", False) is False
                if via_furnace:
                    assert wire.get("max_completion_tokens") == 128 and "max_tokens" not in wire
                assert len(wire["messages"]) == 2 and "untrusted data" in wire["messages"][0]["content"]
                review = json.loads(last["content"])
                assert review["tool"] == DATA_CHART_DESCRIPTOR_REF
                assert set(review) == {"approval_id", "action_sha256", "permission_revision", "preview", "tool",
                                       "owner_authorization", "user_intent", "model_explanation"}
                assert review["owner_authorization"] == "within_owner_ceiling"
                case = review["preview"]["chart_type"]
                assert review["user_intent"] == {"source": "direct_workbench_user", "complete": True,
                                                  "messages": [only_user if case == "ordinary-deny" else case]}
                assert review["model_explanation"] == (proposer_reason if case == "ordinary-deny" else None)
                if case == "supplier-error" or (recover_after_two.is_set() and sum(
                        review["approval_id"] in row["messages"][-1]["content"] for row in wires if row["model"] == "review-only") < 3):
                    self.send_error(400, "private supplier body")
                    return
                assert 'Do not repeat the request identifiers' in wire["messages"][0]["content"]
                delayed = delayed_reviews.get(review["preview"]["chart_type"])
                if delayed is not None:
                    arrived, release = delayed
                    arrived.set()
                    assert release.wait(12)
                decision = {}
                if review["preview"]["chart_type"] == "wrong-proof":
                    decision = {"approval_id": review["approval_id"], "action_sha256": review["action_sha256"],
                                "permission_revision": "d" * 64}
                if case == "ordinary-deny":
                    decision["reason"] = reviewer_reason
                message = {"content": json.dumps({**decision, "decision":
                    "deny" if review["preview"]["chart_type"] == "ordinary-deny" else "approve"})}
            elif last["role"] == "tool":
                message = {"content": "follow-up"}
            else:
                assert wire["model"] == "conversation-main"
                assert chart_name in {item["function"]["name"] for item in wire["tools"]}
                case = "ordinary-deny" if last["content"] == only_user else last["content"]
                message = {"content": proposer_reason if case == "ordinary-deny" else "",
                           "tool_calls": [{"id": "guide_call", "type": "function", "function": {
                    "name": chart_name, "arguments": json.dumps({"action": "read_guide", "chart_type": case}),
                }}]}
                reason = "tool_calls"
            usage = {"prompt_tokens": 38, "completion_tokens": 9, "total_tokens": 47}
            body = json.dumps({"choices": [{"message": message, "finish_reason": reason}],
                **({"usage": usage} if wire["model"] == "review-only" and review["preview"]["chart_type"] == "reading"
                   else {})}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            try:
                self.end_headers()
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
                if wire["model"] != "review-only" or review["preview"]["chart_type"] != late_chart:
                    raise

    original_policy = NativeConversationHost._effect_policy

    def policy(host, actor, scope, descriptor, arguments):
        result = original_policy(host, actor, scope, descriptor, arguments)
        if descriptor == DATA_CHART_DESCRIPTOR_REF and result.disposition == "covered":
            # Exercise the real effect with the same owner contract used by
            # approvable native browser actions, without starting a browser.
            return ToolCapability("approvable", preview=result.preview, effect_revision=result.effect_revision,
                requires_human_approval=arguments.get("chart_type") == "must-be-human",
                review_risk="medium", review_risk_reason="fixture_effect")
        return result

    original_observation = providers.ProviderWireObservation

    def observe(observer, *, method, path, payload):
        if payload.get("model") == "review-only" and "clear-before-wire" in payload["messages"][-1]["content"]:
            before_wire.set()
            assert release_wire.wait(8)
        return original_observation(observer, method=method, path=path, payload=payload)

    monkeypatch.setattr(NativeConversationHost, "_effect_policy", policy)
    monkeypatch.setattr(providers, "ProviderWireObservation", observe)
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    runtime, _, *_ = _runtime(tmp_path, configured=False, _fixture_furnace=via_furnace)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    furnace = gateway = None

    if via_furnace:
        roots = runtime._roots
        output = tmp_path / "furnace-output"
        (roots.channel_config_root / "runtime.json").write_text(json.dumps({
            "media": {"artifact_dir": str(output), "allowed_local_roots": [str(output)]},
        }), encoding="utf-8")
        (roots.channel_config_root / "debug.json").write_text('{"console":false,"jsonl_path":null}', encoding="utf-8")
        core = LLMCoreRuntime(roots.channel_config_root, channels_default_available=True,
                              channel_permit_root=roots.channel_permit_root)
        gateway = LLMCoreGateway(hub_config=HubRuntimeConfig(), core_runtime=core)
        gateway.start()

        class Checkpoint:
            def request(self, *, operation, payload, **_):
                assert operation == CHECK_OPERATION
                if pause_approval.is_set() and payload["binding"]["scope"]["kind"] == "approval":
                    before_wire.set()
                    assert release_wire.wait(8)
                return runtime.check_furnace_effect(payload)

        furnace = FurnacePrivateOwner(core, gateway, Checkpoint(), person=lambda: "local-person",
                                      ready=lambda: True, catalog_ready=lambda: True)
        original_request = runtime._host_gateway.request

        def relay(*, operation, payload, **kwargs):
            if not operation.startswith("host.furnace."):
                return original_request(operation=operation, payload=payload, **kwargs)
            action = operation.removeprefix("host.furnace.")
            generation = payload.get("furnace_generation", 1)
            binding = {"person_id": "local-person", "identity_epoch": "test-generation",
                       "workbench_generation": 1, "furnace_generation": generation, "scope": payload["scope"]}
            body = {key: value for key, value in payload.items() if key not in {"scope", "furnace_generation"}}
            review_bind = action == "bind" and binding["scope"]["kind"] == "approval"
            assert ("review_deadline_ns" in body) == review_bind
            if review_bind:
                proof = body["review_proof"]
                assert proof.keys() == {"approval_id", "action_sha256", "permission_revision", "review_input_sha256"}
                assert len(proof["review_input_sha256"]) == 64
                assert proof["approval_id"] == binding["scope"]["id"]
                assert type(body["review_deadline_ns"]) is int
                review_binds.append(proof["approval_id"])
            if action == "catalog":
                core.refresh_channel_catalog()
            try:
                reply = furnace.dispatch(PREFIX + action, {**body, "binding": binding})
            except FurnaceError as exc:
                relay_rejections.append((action, binding["scope"]["kind"], exc.code))
                raise SidecarHostGatewayError(exc.code) from exc
            return {**reply, "furnace_generation": generation} if action in {"bind", "catalog"} else reply

        monkeypatch.setattr(runtime._host_gateway, "request", relay)

    def call(operation, payload):
        result = _call(runtime, operation, payload)
        assert result.failure is None, (result.failure, relay_rejections, runtime._request_failure_diagnostics.recent(limit=2))
        return result.completed

    def control(operation, **payload):
        return call(operation, {"schema_version": "2.0", "operation": operation, **payload})

    def native(operation, **payload):
        return call(NATIVE_INVOKE, {"owner_person_id": "local-person", "subject_id": "approval-fixture",
            "workspace_id": "approval-workspace", "identity_epoch": "test-generation",
            "operation": operation, "payload": payload})

    def settings(patch):
        before = control("llm.control.snapshot")["settings"]
        return control("llm.control.apply", caller_idempotency_key=uuid4().hex,
                       expected_settings_revision=before["settings_revision"], patch=patch)

    def turn(text, scope=None):
        if scope is None:
            row = native("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=None,
                         title="Dedicated review fixture", permission_mode="auto_review")["session"]
            scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
        payload = {**scope, "request_id": uuid4().hex, "text": text}
        return scope, payload, native("llm.interactive.turn.start", **payload)

    def until(scope, predicate, *, after_sequence=0):
        events, cursor = [], after_sequence
        deadline = monotonic() + 20
        while monotonic() < deadline:
            page = native("llm.interactive.events.read", **scope, after_sequence=cursor, wait_ms=1000)
            events.extend(page["events"])
            cursor = page["next_sequence"]
            if any(predicate(item) for item in events):
                return events
            if any(item["kind"] == "turn.state" and item["payload"]["state"] in {"failed", "unknown", "interrupted"}
                   for item in page["events"]):
                break
        raise AssertionError(events[-8:])

    def completed(scope, *, after_sequence=0):
        return until(scope, lambda item: item["kind"] == "turn.state" and item["payload"]["state"] == "completed",
                     after_sequence=after_sequence)

    def states(events, kind, field):
        return [item["payload"][field] for item in events if item["kind"] == kind]

    def resolve(scope, event, decision):
        return native("conversation.framework.approval.resolve", **scope, decision=decision,
                      **{key: event[key] for key in ("approval_id", "action_sha256", "permission_revision")})

    def escalated(scope, reason, *, initial=True, decoder_reason=None, failure_reasons=(), after_sequence=0, http=None,
                  public_review_reason=None):
        events = until(scope, lambda item: item["kind"] == "approval.requested" and item["payload"].get("reason_code") == reason,
                       after_sequence=after_sequence)
        requests = [item["payload"] for item in events if item["kind"] == "approval.requested"]
        failure_reason = requests[-1].get("review_failure_reason")
        if failure_reasons:
            assert failure_reason in failure_reasons
        else:
            assert failure_reason is None
        if http is not None:
            assert requests[-1]["review_http_status"] == http
            assert requests[-1]["review_provider_code"] in {"llm.provider_request_failed", "llm.provider_response_failed"}
        if initial:
            first, current = requests
            review_finished, human_open = current["timing"]
            assert review_finished["segment_id"] == first["timing"][0]["segment_id"]
            assert review_finished["outcome"] == "escalated" and human_open["state"] == "open"
            assert human_open["segment_id"] != review_finished["segment_id"]
            assert human_open["approval_id"] == review_finished["approval_id"] == current["approval_id"]
            assert current["expires_at_unix_ms"] > first["expires_at_unix_ms"]
            assert current == {**first, "mode": "user_approval", "reason_code": reason, "timing": current["timing"],
                "expires_at_unix_ms": current["expires_at_unix_ms"],
                **({"review_decoder_reason": decoder_reason} if decoder_reason else {}),
                **({"reviewer_reason": public_review_reason} if public_review_reason else {}),
                **({key: current[key] for key in ("review_http_status", "review_provider_code")} if http else {}),
                **({"review_failure_reason": failure_reason} if failure_reason else {})}
        else:
            [current] = requests
            assert current["mode"] == "user_approval"
        assert not states(events, "approval.resolved", "status")
        assert "running" not in states(events, "tool.state", "state")
        return current

    try:
        runtime.start()
        setup = _put_provider_payload()
        setup["expected_revision"] = control("llm.management.providers.snapshot")["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0,
                                 credential_value="review-loopback-fixture")
        draft = setup["mutation"]["channel"]
        draft.update(adapter="openai", base_url=f"http://127.0.0.1:{server.server_port}/v1", auth_kind="bearer",
                     options={"api_variant": "openai_chat_completions"})
        draft["models"][0]["provider_model"] = "conversation-main"
        draft["models"].extend([
            {**draft["models"][0], "model_id": "review", "provider_model": "review-only", "capabilities": [],
             "default_parameters": {"previous_response_id": "untrusted_previous", "conversation": "untrusted_conversation",
                                    "store": True, **({
                                        "response_format": {"type": "json_object"}, "text": {"format": {"type": "json_object"}},
                                        "functions": [{"name": "not_part_of_review"}], "enable_search": True,
                                        "web_search_options": {"search_context_size": "high"},
                                        "max_completion_tokens": 128,
                                    } if via_furnace else {})}},
        ])
        apply_fixture_channel(runtime, setup)
        main_ref = provider_model_option_ref("backup_chat", "backup_model")
        review_ref = provider_model_option_ref("backup_chat", "review")
        assert settings({"default_main_model_ref": main_ref})["disposition"] == "applied"
        assert runtime._approval_model_ref(None, None) is None and not wires
        assert settings({"default_approval_model_ref": provider_model_option_ref("backup_chat", "unknown")})[
            "disposition"] == "rejected"
        assert settings({"default_approval_model_ref": review_ref})["disposition"] == "applied"
        control_snapshot = control("llm.control.snapshot")
        assert control_snapshot["model_settings"]["default_approval_model_ref"] == review_ref
        selected = next(item for item in control_snapshot["model_options"]["options"] if item["model_option_ref"] == review_ref)
        assert selected["selectable"] and "structured_output" not in selected["capabilities"]

        scope, payload, first = turn("reading")
        events = completed(scope)
        assert states(events, "approval.resolved", "status") == ["approved", "consumed"]
        assert states(events, "tool.state", "state") == ["waiting_approval", "running", "completed"]
        assert [wire["model"] for wire in wires] == ["conversation-main", "review-only", "conversation-main"]
        [review_usage] = [item["payload"] for item in events if item["kind"] == "model.usage"
                         and item["payload"]["kind"] == "approval_review"]
        assert review_usage["total_tokens"] == 47 and review_usage["first_token_ms"] is None
        review_start, review_end = [fact for item in events for fact in timing_facts(item["kind"], item["payload"])
                                    if fact.get("model_step_id") == review_usage["step_id"]]
        assert review_start["state"] == "open" and review_end["outcome"] == "succeeded"
        assert review_start["kind"] == review_end["kind"] == "model"
        assert review_end["approval_id"] == review_usage["approval_id"]
        history = json.dumps(events)
        assert all(field not in history for field in ("owner_authorization", "Review only this exact", "review_deadline_ns"))
        assert "fixed-document-v1" in wires[-1]["messages"][-1]["content"]
        assert native("llm.interactive.turn.start", **payload) == first and len(wires) == 3

        scope, _, _ = turn("wrong-proof")
        wrong = escalated(scope, "review_unavailable", decoder_reason="proof_mismatch")
        assert resolve(scope, wrong, "deny")["status"] == "denied"
        rejected = completed(scope)
        assert states(rejected, "approval.resolved", "status") == ["denied"]
        missing = [item["payload"] for item in rejected if item["kind"] == "model.usage"
                     and item["payload"]["kind"] == "approval_review"]
        assert len({entry["step_id"] for entry in missing}) == 3
        if via_furnace:
            assert review_binds.count(wrong["approval_id"]) == 1
        assert all(entry["status"] == "unreported" and entry["total_tokens"] is None for entry in missing)
        assert not any(fact["kind"] == "tool" for item in rejected for fact in timing_facts(item["kind"], item["payload"]))
        assert "tool_denied" in wires[-1]["messages"][-1]["content"]

        cursor = rejected[-1]["sequence"]
        scope, _, _ = turn(only_user, scope)
        pending = escalated(scope, "review_escalated", after_sequence=cursor, public_review_reason=reviewer_reason)
        assert pending["turn_id"] != wrong["turn_id"] and pending["approval_id"] != wrong["approval_id"]
        assert pending["preview"]["model_explanation"] == proposer_reason
        assert resolve(scope, pending, "approve")["status"] == "approved"
        assert states(completed(scope, after_sequence=cursor), "approval.resolved", "status") == ["approved", "consumed"]
        assert json.loads(wires[-1]["messages"][-1]["content"])["reviewer_reason"] == reviewer_reason

        scope, _, _ = turn("must-be-human")
        events = until(scope, lambda item: item["kind"] == "approval.requested")
        [pending] = [item["payload"] for item in events if item["kind"] == "approval.requested"]
        assert pending["mode"] == "user_approval"
        resolve(scope, pending, "deny")
        assert states(completed(scope), "approval.resolved", "status") == ["denied"]

        pause_approval.set()
        scope, _, _ = turn("clear-before-wire")
        assert before_wire.wait(8)
        assert settings({"default_approval_model_ref": None})["disposition"] == "applied"
        release_wire.set()
        assert resolve(scope, escalated(scope, "review_unavailable"), "deny")["status"] == "denied"
        assert states(completed(scope), "approval.resolved", "status") == ["denied"]
        scope, _, _ = turn("no-reviewer")
        no_reviewer = escalated(scope, "review_unavailable", initial=False, failure_reasons=("model_unavailable",))
        assert resolve(scope, no_reviewer, "deny")["status"] == "denied"
        assert states(completed(scope), "approval.resolved", "status") == ["denied"]
        assert [wire["model"] for wire in wires].count("review-only") == 5
        assert runtime._approval_model_ref(None, None) is None

        pause_approval.clear()
        assert settings({"default_approval_model_ref": review_ref})["disposition"] == "applied"
        with monkeypatch.context() as limits:
            limits.setattr(approval_review, "_REVIEW_SECONDS", 8)
            arrived, release = delayed_reviews[slow_chart]
            scope, _, _ = turn(slow_chart)
            assert arrived.wait(5) and not release.wait(0.15)
            release.set()
            events = completed(scope)
            assert states(events, "approval.resolved", "status") == ["approved", "consumed"]
            assert states(events, "tool.state", "state") == ["waiting_approval", "running", "completed"]

            # An owner expiry shorter than the remote budget still makes an unanswered review fall back.
            limits.setattr(conversation_owner, "_APPROVAL_SECONDS", 6)
            limits.setattr(approval_review, "_CANCEL_GRACE_SECONDS", 4)
            arrived, release = delayed_reviews[late_chart]
            scope, _, _ = turn(late_chart)
            assert arrived.wait(5)
            timed_out = escalated(scope, "review_unavailable",
                                  failure_reasons=("deadline_elapsed", "deadline_outcome_unknown"))
            release.set()  # The original wire can now return a valid approval, but it is too late.
            assert resolve(scope, timed_out, "deny")["status"] == "denied"
            events = completed(scope)
            assert states(events, "approval.resolved", "status") == ["denied"]
            assert "running" not in states(events, "tool.state", "state")

        assert [wire["model"] for wire in wires].count("review-only") == 7
        scope, _, _ = turn("supplier-error")
        failed = escalated(scope, "review_unavailable", failure_reasons=("provider_failed",), http=400)
        assert resolve(scope, failed, "deny")["status"] == "denied"
        denied = completed(scope)
        assert "private supplier body" not in json.dumps(denied)
        assert "running" not in states(denied, "tool.state", "state")
        recover_after_two.set()
        scope, _, _ = turn("reading")
        recovered = completed(scope)
        assert states(recovered, "tool.state", "state") == ["waiting_approval", "running", "completed"]
        assert [wire["model"] for wire in wires].count("review-only") == 13

        if via_furnace:
            physical_allowed = furnace._physical_allowed
            expired_attempts = []

            def expire_at_physical_edge(snapshot, attempt):
                if snapshot.binding.kind == "approval":
                    expired_attempts.append(attempt.id)
                    raise ProviderError(ErrorInfo(code="furnace.deadline", module="FURNACE", message="fixture cutoff"))
                return physical_allowed(snapshot, attempt)

            with monkeypatch.context() as expiry:
                # The Workbench review still has time; only Furnace's tighter budget expired.
                expiry.setattr(furnace, "_physical_allowed", expire_at_physical_edge)
                scope, _, _ = turn("local-expiry")
                expired = escalated(scope, "review_unavailable", failure_reasons=("deadline_elapsed",))
                assert resolve(scope, expired, "deny")["status"] == "denied"
                assert states(completed(scope), "approval.resolved", "status") == ["denied"]
            assert len(expired_attempts) == 1
            assert [wire["model"] for wire in wires].count("review-only") == 13

        assert not control("llm.task.list")["tasks"]
    finally:
        release_wire.set()
        for _, release in delayed_reviews.values():
            release.set()
        runtime.stop()
        if furnace is not None:
            furnace.close()
            gateway.stop()
        server.shutdown()
        worker.join()
        server.server_close()
