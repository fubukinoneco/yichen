from __future__ import annotations

from concurrent.futures import Future
import base64
from dataclasses import replace
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
from threading import Condition, Event, Thread
from time import monotonic
from types import SimpleNamespace
from unittest.mock import Mock
from uuid import uuid4
from weakref import WeakSet

import pytest

from core.conversation_framework import ConversationFramework, FrameworkActor, FrameworkError
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired, InteractiveBinding
from core.yichen_llm_workbench.v2.conversations.history import ConversationHistory
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_runtime_host import ProviderRuntimeHost
from core.yichen_llm_workbench.v2.prompting import conversation_system_instruction
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.tools.data_chart import DATA_CHART_DESCRIPTOR_REF

from ..channel_fixture import apply_fixture_channel
from .test_sidecar_runtime import _call, _put_provider_payload, _runtime


@pytest.mark.parametrize("revoke_actor", [False, True])
def test_queued_route_uses_original_admission_not_latest_model_options(tmp_path, revoke_actor):
    from core.yichen_llm_workbench.v2.agent_runtime.contracts import (
        InteractiveError, InterruptTurnRequest, QueueStart, SendTurnRequest, StartTurnRequest,
    )
    from core.yichen_llm_workbench.v2.agent_runtime.runtime import InteractiveAgentRuntime
    from core.yichen_llm_workbench.v2.furnace_client import FurnaceSnapshot
    from ..test_conversation_framework import Host, MODEL, scope, uid

    host = Host(tmp_path / "conversation")
    try:
        target = scope(host.create())
        original = host.owner.issue_binding(**target)
        frozen = SimpleNamespace(model_option_ref=MODEL,
            furnace_snapshot=FurnaceSnapshot(uid(), 1, "interactive", uid(), target["conversation_id"]))
        holding = SimpleNamespace(model_option_ref=MODEL, furnace_snapshot=None, plugin_snapshot=None)
        kernel = Mock()
        kernel.freeze_interactive_turn.side_effect = [holding, frozen]
        kernel.materialize_admitted_interactive.side_effect = lambda spec, _attachments: spec
        submit = Mock(side_effect=lambda *_: Future())
        runtime = InteractiveAgentRuntime(kernel=kernel, effects=SimpleNamespace(owner_epoch=uid(), submit_turn=submit),
                                          validate_binding=host.owner.validate_binding)
        held = runtime.dispatch(original, "start", StartTurnRequest(**target, request_id=uid(), text="hold the lane"))
        held_turn = submit.call_args.args[1]
        kernel.freeze_interactive_turn.reset_mock()
        submit.reset_mock()
        accepted = runtime.dispatch(original, "queue", SendTurnRequest(**target, request_id=uid(), text="queued",
                                                                      model_option_ref=MODEL))
        runtime.dispatch(original, "interrupt", InterruptTurnRequest(**target, request_id=uid(),
            expected_turn_id=held["turn_id"], expected_turn_epoch=held["turn_epoch"]))
        # This test uses a parked worker: deliver the interrupted terminal before its completion callback.
        runtime._finish(held_turn, "interrupted", None)
        held_turn.future.set_result(None)
        paused = original.read_queue()
        assert paused["paused"] and [item["entry_id"] for item in paused["entries"]] == [accepted["entry_id"]]
        host.models = ("another-model",)
        if revoke_actor:
            host.login(replace(host.actor, permission_revision=host.actor.permission_revision + 1))
        current = host.owner.issue_binding(**target)
        assert MODEL not in current.model_refs
        assert original.authorize("model", MODEL, None) is False
        activate = QueueStart(**target, request_id=uid(), expected_revision=paused["revision"], entry_id=accepted["entry_id"])
        if revoke_actor:
            with pytest.raises(InteractiveError, match="model_denied"):
                runtime.dispatch(current, "queue.start", activate)
            assert current.read_queue() == paused
            submit.assert_not_called()
        else:
            assert original.authorize_admitted_model(MODEL) is True
            receipt = runtime.dispatch(current, "queue.start", activate)
            assert receipt["turn_id"] == accepted["turn_id"]
            assert current.read_queue()["entries"] == []
            submit.assert_called_once()
            _run, turn = submit.call_args.args
            assert turn.binding is original and turn.spec is frozen and turn.state == "queued"
        kernel.freeze_interactive_turn.assert_called_once()
    finally:
        host.owner.close()


class _ConversationFixture:
    """Test host only; use the actual append-only history and effect kernel."""

    project = "a" * 32
    conversation = "b" * 32
    agent = "c" * 32

    def __init__(self, root, model_options):
        root.mkdir()
        self.history = ConversationHistory(root)
        self.history.create(self.conversation)
        self.model_options = model_options
        self.changed = Condition()
        self.issued = WeakSet()
        self.sequence = 0
        self.events = []
        self.active = None
        self.closed = False
        self.tool_refs = ()
        self.decision = Future()
        self.consumed = 0
        self.event_reader_waiting = Event()

    def issue_binding(self, project, conversation):
        assert project == self.project and conversation == self.conversation
        binding = InteractiveBinding("test-owner", project, conversation, self.agent, 0,
            self.authorize, self.model_options(), self.tool_refs, self.read_context,
            self.lookup_receipt, self.append_event, self.transition,
            read_queue=lambda: self.history.queue_snapshot(conversation, preview=False))
        self.issued.add(binding)
        return binding

    def validate_binding(self, binding):
        return not self.closed and binding in self.issued

    def authorize(self, action, ref, arguments):
        if action in {"model", "model_options"} and ref is not None:
            return ref in self.model_options()
        if action == "tool":
            if ref not in self.tool_refs or arguments != {"action": "read_guide", "chart_type": "reading"}:
                return False

            def consume():
                self.consumed += 1
                return self.consumed == 1 and self.decision.result() is True

            return InteractiveApprovalRequired(self.decision, consume)
        return not self.closed

    def append_event(self, event_id, kind, payload):
        with self.changed:
            event = self.history.append(self.conversation, event_id=event_id, kind=kind,
                payload=payload, expected_sequence=self.sequence)
            self.sequence = event["sequence"]
            self.events.append(event)
            self.changed.notify_all()
            return self.sequence

    def lookup_receipt(self, request_id):
        with self.changed:
            _, _, record = self.history.locate(self.conversation, request_id=request_id)
            if record is None:
                return None
            return record["payload"]["_receipt"] if record["kind"] == "queue.state" else record["payload"]

    def read_context(self, limit):
        with self.changed:
            return self.history.context_messages(self.conversation, limit)

    def transition(self, turn_id, state):
        with self.changed:
            if state == "queued":
                assert self.active is None
                self.active = turn_id
            else:
                assert self.active == turn_id
                if state in {"completed", "failed", "interrupted", "unknown"}:
                    self.active = None

    def read_events(self, project, conversation, *, after_sequence, limit, wait_ms=0, cancelled=None):
        assert project == self.project and conversation == self.conversation
        if wait_ms:
            with self.changed:
                self.event_reader_waiting.set()
                self.changed.wait_for(lambda: self.sequence > after_sequence or
                    (cancelled is not None and cancelled.is_set()), wait_ms / 1000)
        page = self.history.read(conversation, after_sequence=after_sequence, limit=limit)
        return {"events": list(page.events), "next_sequence": page.next_sequence,
            "has_more": page.has_more, "tail_incomplete": page.tail_incomplete}

    def wait_state(self, turn_id, state):
        with self.changed:
            assert self.changed.wait_for(lambda: any(item["kind"] == "turn.state"
                and item["payload"]["turn_id"] == turn_id and item["payload"]["state"] == state
                for item in self.events), 10), [(item["kind"], item["payload"]) for item in self.events[-5:]]

    def close(self):
        self.closed = True
        self.history.close()


def test_continuous_turns_queue_steer_and_interrupt_use_one_real_provider(tmp_path):
    seen = []
    first_started, first_finish = Event(), Event()
    last_started, last_finish = Event(), Event()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            assert self.path == "/v1/chat/completions"
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            seen.append(wire)
            last_text = wire["messages"][-1]["content"]
            if last_text == "first":
                first_started.set()
                assert first_finish.wait(10)
            if last_text == "interrupt me":
                last_started.set()
                assert last_finish.wait(10)
            finish = "stop"
            if last_text in {"read chart guide", "two guides"}:
                [tool] = wire["tools"]
                message = {"content": "read guide progress", "tool_calls": [{"id": "call_guide", "type": "function", "function": {
                    "name": tool["function"]["name"],
                    "arguments": json.dumps({"action": "read_guide", "chart_type": "reading"}),
                }}]}
                if last_text == "two guides":
                    message["tool_calls"].append({**message["tool_calls"][0], "id": "call_other"})
                finish = "tool_calls"
            elif wire["messages"][-1]["role"] == "tool":
                assert wire["messages"][-1]["tool_call_id"] == "call_guide"
                assert "fixed-document-v1" in last_text
                message = {"content": "guide received"}
            else:
                message = {"content": "reply: " + last_text}
            data = json.dumps({"choices": [{"message": message, "finish_reason": finish}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            try:
                self.wfile.write(data)
            except (BrokenPipeError, ConnectionResetError):
                pass

    provider = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=provider.serve_forever, daemon=True)
    worker.start()
    runtime, _, *_ = _runtime(tmp_path, configured=False)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    frameworks = []

    def factory(*, roots, model_options, tool_options):
        owner = _ConversationFixture(roots.data_root.parent / "conversation-fixture", model_options)
        owner.published_tools = tool_options
        frameworks.append(owner)
        return owner

    runtime._interactive_framework_factory = factory

    def call(op, payload):
        result = _call(runtime, op, payload)
        assert result.failure is None, (result.failure, runtime._request_failure_diagnostics.recent(limit=2))
        return result.completed

    try:
        runtime.start()
        owner = frameworks[0]
        scope = {"project_id": owner.project, "conversation_id": owner.conversation}
        assert call("llm.interactive.model_options", scope)["options"] == []
        settings = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        providers = call("llm.management.providers.snapshot", {"schema_version": "2.0", "operation": "llm.management.providers.snapshot"})
        setup = _put_provider_payload()
        setup["expected_revision"] = providers["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0,
                                 credential_value="loopback-fixture-key")
        draft = setup["mutation"]["channel"]
        draft.update(adapter="openai", base_url=f"http://127.0.0.1:{provider.server_port}/v1",
                     auth_kind="bearer", options={"api_variant": "openai_chat_completions"})
        draft["models"][0]["provider_model"] = "loopback-first"
        draft["models"].append({**draft["models"][0], "model_id": "alternate", "provider_model": "loopback-alternate"})
        apply_fixture_channel(runtime, setup)
        catalog = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        options = {item["model_option_ref"] for item in catalog["model_options"]["options"]}
        default_ref = provider_model_option_ref("backup_chat", "backup_model")
        alternate = provider_model_option_ref("backup_chat", "alternate")
        assert {default_ref, alternate} <= options
        applied = call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "interactive-fixture-model", "expected_settings_revision": settings["settings"]["settings_revision"],
            "patch": {"default_main_model_ref": default_ref}})
        assert applied["disposition"] == "applied", applied
        assert not seen
        directory = call("llm.interactive.model_options", scope)
        assert directory["default_model_option_ref"] == default_ref
        assert len(directory["options"]) == 2

        initial = {**scope, "request_id": uuid4().hex, "text": "first"}
        feed = []
        reader = Thread(target=lambda: feed.append(call("llm.interactive.events.read", {**scope, "wait_ms": 1000})),
                        daemon=True)
        reader.start()
        assert owner.event_reader_waiting.wait(5)
        immediate = call("llm.interactive.events.read", {**scope, "wait_ms": 1000})
        assert immediate["retry_after_ms"] == 250 and not immediate["events"]
        first = call("llm.interactive.turn.start", initial)
        assert first["request_sha256"] == canonical_sha256({
            "action": "start", "request": {**initial, "model_option_ref": None},
        })
        reader.join(5)
        assert feed[0]["events"][0]["payload"] == first
        assert first_started.wait(10), owner.events
        queued = call("llm.interactive.turn.queue", {**scope, "request_id": uuid4().hex,
            "text": "queued", "model_option_ref": alternate})
        assert queued["disposition"] == "queued"
        steer = {**scope, "request_id": uuid4().hex, "text": "steered", "expected_turn_id": first["turn_id"],
                 "expected_turn_epoch": first["turn_epoch"]}
        assert _call(runtime, "llm.interactive.turn.steer", {**steer, "expected_turn_epoch": uuid4().hex}).failure == (
            "llm.interactive.turn_stale", False)
        assert call("llm.interactive.turn.steer", steer)["turn_id"] == first["turn_id"]
        assert len(seen) == 1
        first_finish.set()
        owner.wait_state(first["turn_id"], "completed")
        owner.wait_state(queued["turn_id"], "completed")
        assert [item["model"] for item in seen] == ["loopback-first", "loopback-first", "loopback-alternate"]
        assert seen[0]["messages"][-1]["content"] == "first"
        assert seen[0]["messages"][0] == {"role": "system", "content": conversation_system_instruction()}
        assert "tools" not in seen[0]
        assert seen[1]["messages"][-1]["content"] == "steered"
        assert {item["content"] for item in seen[2]["messages"]} >= {"first", "reply: first", "steered", "reply: steered", "queued"}
        assert call("llm.interactive.turn.start", initial) == first
        assert _call(runtime, "llm.interactive.turn.start", {**initial, "text": "changed"}).failure == (
            "llm.interactive.request_conflict", False)
        assert len(seen) == 3

        assert _call(runtime, "llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": "invalid",
            "subject_id": "injected"}).failure == ("llm.interactive.request_invalid", False)

        assert DATA_CHART_DESCRIPTOR_REF in owner.published_tools()
        owner.tool_refs = (DATA_CHART_DESCRIPTOR_REF,)
        tool_turn = call("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": "read chart guide"})
        owner.wait_state(tool_turn["turn_id"], "waiting_approval")
        assert owner.consumed == 0 and len(seen) == 4
        steer_during_tool = call("llm.interactive.turn.steer", {**scope, "request_id": uuid4().hex,
            "expected_turn_id": tool_turn["turn_id"], "expected_turn_epoch": tool_turn["turn_epoch"],
            "text": "after the approved guide"})
        owner.decision.set_result(True)
        owner.wait_state(tool_turn["turn_id"], "completed")
        assert owner.consumed == 1 and len(seen) == 5
        tool_events = [event["payload"] for event in owner.events if event["kind"] == "tool.state"]
        assert [event["state"] for event in tool_events] == ["waiting_approval", "running", "completed"]
        assert any(event["kind"] == "item.completed" and event["payload"].get("text") == "read guide progress"
                   and event["payload"].get("channel") == "commentary" for event in owner.events)
        assert all("arguments" not in event for event in tool_events)
        assert [message["role"] for message in seen[-1]["messages"][-2:]] == ["tool", "user"]
        assert seen[-1]["messages"][-1]["content"] == "after the approved guide"
        [consumed] = [event for event in owner.events if event["kind"] == "item.completed"
                      and event["payload"]["item_id"] == steer_during_tool["request_id"]]
        completion_seq = next(event["sequence"] for event in owner.events if event["kind"] == "tool.state"
                              and event["payload"]["state"] == "completed")
        assert completion_seq < consumed["sequence"]
        invalid = call("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": "two guides"})
        owner.wait_state(invalid["turn_id"], "failed")
        assert not any(event["kind"] == "tool.state" and event["payload"]["turn_id"] == invalid["turn_id"]
                       for event in owner.events)
        assert owner.consumed == 1 and len(seen) == 7
        assert "multiple tool calls" in seen[-1]["messages"][0]["content"]
        owner.tool_refs = ()

        running = call("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": "interrupt me"})
        assert last_started.wait(10)
        unsampled = call("llm.interactive.turn.steer", {**scope, "request_id": uuid4().hex,
            "expected_turn_id": running["turn_id"], "expected_turn_epoch": running["turn_epoch"], "text": "recover me"})
        waiting = call("llm.interactive.turn.queue", {**scope, "request_id": uuid4().hex, "text": "remain queued"})
        call("llm.interactive.turn.interrupt", {**scope, "request_id": uuid4().hex,
            "expected_turn_id": running["turn_id"], "expected_turn_epoch": running["turn_epoch"]})
        last_finish.set()
        owner.wait_state(running["turn_id"], "interrupted")
        paused = call("llm.interactive.queue.list", scope)
        assert paused["paused"] and paused["entries"][0]["entry_id"] == waiting["entry_id"]
        assert len(seen) == 8
        assert [event["payload"] for event in owner.events if event["kind"] == "turn.command"
                and event["payload"]["request_id"] == unsampled["request_id"]] == [unsampled]
        assert not any(event["kind"] == "item.completed" and event["payload"]["item_id"] == unsampled["request_id"]
                       for event in owner.events)
        page = call("llm.interactive.events.read", {**scope, "after_sequence": 0, "limit": 100})
        assert [event["sequence"] for event in page["events"]] == list(range(1, page["next_sequence"] + 1))
        assert not list((runtime._roots.data_root / "business-history").glob("*.jsonl"))
    finally:
        first_finish.set()
        last_finish.set()
        try:
            runtime.stop()
        finally:
            provider.shutdown()
            provider.server_close()
            worker.join(5)
    assert frameworks and frameworks[0].closed and runtime.terminal_zero_active


def test_unconsumed_steer_is_durable_after_reopen_but_does_not_enter_model_history(tmp_path):
    local = FrameworkActor("owner", "workspace", core_admin=True)
    actor = [local]

    def open_owner():
        return ConversationFramework(tmp_path, resolve_actor=lambda: actor[0], model_options=lambda: ())

    owner = open_owner()
    try:
        row = owner.dispatch("conversation.framework.session.create", {
            "mutation_id": uuid4().hex, "project_id": None, "title": "Steer recovery"})["session"]
        scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
        binding = owner.issue_binding(**scope)
        turn = {"turn_id": uuid4().hex, "turn_epoch": uuid4().hex}
        binding.append_event(uuid4().hex, "turn.command", {**turn, "request_id": uuid4().hex,
            "request_sha256": "a" * 64, "action": "start", "disposition": "accepted"})
        receipt = {**turn, "request_id": uuid4().hex, "request_sha256": "b" * 64, "action": "steer",
                   "disposition": "queued", "text": "Original unsampled steer"}
        binding.append_event(uuid4().hex, "turn.command", receipt)
    finally:
        owner.close()

    owner = open_owner()
    try:
        actor[0] = FrameworkActor("other-subject", "other-workspace", core_admin=True)
        with pytest.raises(FrameworkError, match="session_denied"):
            owner.read_events(**scope)
        actor[0] = local
        page = owner.read_events(**scope)
        assert [event["payload"] for event in page["events"] if event["kind"] == "turn.command"][-1] == receipt
        assert page["events"][-1]["payload"] == {**turn, "state": "interrupted",
            "code": "conversation.framework.reopened_without_execution"}
        assert "Original unsampled steer" not in str(owner.issue_binding(**scope).read_context(4096))
    finally:
        owner.close()


def test_continuation_owner_and_unknown_effect_are_durable_boundaries(tmp_path):
    local = FrameworkActor("owner", "workspace", core_admin=True)
    actor = [local]

    def open_owner():
        return ConversationFramework(tmp_path, resolve_actor=lambda: actor[0], model_options=lambda: ())

    def new_turn(binding, **fields):
        turn = {"turn_id": uuid4().hex, "turn_epoch": uuid4().hex}
        command = {**turn, "request_id": uuid4().hex, "request_sha256": "a" * 64,
                   "action": "start", "disposition": "accepted", **fields}
        binding.append_event(uuid4().hex, "turn.command", command)
        return turn, command

    owner = open_owner()
    try:
        session = owner.dispatch("conversation.framework.session.create", {
            "mutation_id": uuid4().hex, "project_id": None, "title": "Durable ownership"})["session"]
        scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
        binding = owner.issue_binding(**scope)
        first, _ = new_turn(binding)
        binding.append_event(uuid4().hex, "turn.state", {**first, "state": "failed", "continuable": True,
            "code": "llm.interactive.response_invalid.call_envelope", "_continuation_reply_errors": ["call_envelope"],
            "_continuation_prompt": "exact original task"})
        actor[0] = FrameworkActor("other-owner", "workspace", core_admin=True)
        assert not owner.read_events(**scope)["can_continue"]
        other = owner.issue_binding(**scope)
        assert other.read_continuation() is None
        with pytest.raises(FrameworkError, match="binding_denied"):
            new_turn(other, continuation_of=first)
        independent, _ = new_turn(other)
        other.append_event(uuid4().hex, "turn.state", {**independent, "state": "completed"})
    finally:
        owner.close()

    actor[0] = local
    owner = open_owner()
    try:
        binding = owner.issue_binding(**scope)
        page = owner.read_events(**scope)
        assert page["can_continue"] and "_continuation_" not in repr(page)
        assert binding.read_continuation() == {**first, "reply_errors": ["call_envelope"], "prompt": "exact original task"}
        resumed, receipt = new_turn(binding, continuation_of=first)
        assert binding.lookup_receipt(receipt["request_id"]) == receipt
        effect = {**resumed, "effect_id": "attempt-" + uuid4().hex}
        binding.append_event(uuid4().hex, "effect.state", {**effect, "state": "dispatching"})
        binding.append_event(uuid4().hex, "turn.state", {**resumed, "state": "unknown"})
        assert binding.read_continuation() is None
        assert not owner.read_events(**scope)["can_continue"]
        with pytest.raises(FrameworkError, match="binding_denied"):
            new_turn(binding, continuation_of=first)
    finally:
        owner.close()


def test_native_round_survives_recoverable_failures_and_finishes_at_real_delivery(tmp_path, monkeypatch):
    from core.conversation_framework.native_host import NATIVE_INVOKE

    seen = []
    answers = iter((("truncated draft", "length"), ("false finish one", "tool_calls"),
                    ("false finish two", "tool_calls"), ("Confirmed final summary", "stop"),
                    ("Independent next answer", "stop")))

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            seen.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            text, finish = next(answers)
            body = json.dumps({"choices": [{"message": {"content": text}, "finish_reason": finish}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    worker = Thread(target=server.serve_forever, daemon=True)
    worker.start()
    runtime, _, *_ = _runtime(tmp_path, configured=False)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    monkeypatch.setattr(runtime._host_gateway, "request", lambda **_: {"state": "unavailable"})

    def call(operation, payload):
        result = _call(runtime, operation, payload)
        assert result.failure is None, result.failure
        return result.completed

    def native(operation, /, **payload):
        return call(NATIVE_INVOKE, {"owner_person_id": "local-person", "subject_id": "round-test-owner",
            "workspace_id": "local-workspace", "identity_epoch": "fixture-session", "operation": operation,
            "payload": payload})

    def start(prompt):
        return native("llm.interactive.turn.start", **scope, request_id=uuid4().hex, text=prompt)

    def ref(turn):
        return {key: turn[key] for key in ("turn_id", "turn_epoch")}

    def observe(turn, state):
        cursor, events = 0, []
        deadline = monotonic() + 15
        while monotonic() < deadline:
            page = native("llm.interactive.events.read", **scope, after_sequence=cursor, limit=100, wait_ms=1000)
            events.extend(page["events"])
            cursor = page["next_sequence"]
            for event in page["events"]:
                item = event["payload"]
                if (event["kind"] == "turn.state" and ref(item) == ref(turn)
                        and item["state"] in {"completed", "failed", "interrupted", "unknown"}):
                    assert item["state"] == state, item
                    return item, events, page["can_continue"]
        pytest.fail(repr(events[-6:]))

    try:
        runtime.start()
        snapshot = call("llm.management.providers.snapshot", {"schema_version": "2.0", "operation": "llm.management.providers.snapshot"})
        setup = _put_provider_payload()
        setup["expected_revision"] = snapshot["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0, credential_value="loopback-round-key")
        setup["mutation"]["channel"].update(adapter="openai", base_url=f"http://127.0.0.1:{server.server_port}/v1",
            auth_kind="bearer", options={"api_variant": "openai_chat_completions"})
        apply_fixture_channel(runtime, setup)
        controls = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        applied = call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "expected_settings_revision": controls["settings"]["settings_revision"], "caller_idempotency_key": "round-fixture-default",
            "patch": {"default_main_model_ref": provider_model_option_ref("backup_chat", "backup_model")}})
        assert applied["disposition"] == "applied"
        session = native("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=None,
                         title="Continuation fixture")["session"]
        scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}

        first = start("original prompt")
        failed, events, pending = observe(first, "failed")
        assert pending and failed["continuable"] and failed["code"] == "llm.interactive.response_incomplete"
        assert "final_item_id" not in failed and failed["working_ms"] >= 0
        partial = [event["payload"] for event in events if event["kind"] == "item.completed" and event["payload"].get("text") == "truncated draft"]
        assert len(partial) == 1 and not partial[0]["complete"]

        second = start("first interjection")
        assert second["continuation_of"] == ref(first)
        failed_again, _, pending = observe(second, "failed")
        assert pending and failed_again["code"] == "llm.interactive.response_invalid.call_envelope"

        third = start("second interjection")
        assert third["continuation_of"] == ref(second)
        complete, events, pending = observe(third, "completed")
        assert not pending and "continuable" not in complete
        final = next(event["payload"] for event in events if event["kind"] == "item.completed"
                     and event["payload"].get("item_id") == complete["final_item_id"])
        assert final["complete"] and final["text"] == "Confirmed final summary"
        assert any(event["kind"] == "turn.state" and event["payload"].get("code") == "llm.interactive.reply_repairing.call_envelope"
                   for event in events)
        assert not any(event["kind"] == "tool.state" for event in events)
        wire = json.dumps(seen[-1])
        assert all(text in wire for text in ("original prompt", "first interjection", "second interjection", "protocol feedback"))
        reference = [item["content"] for item in seen[-1]["messages"]
                     if item.get("role") == "user" and isinstance(item.get("content"), str)
                     and item["content"].startswith("Workbench continuation reference")]
        assert len(reference) == 1 and reference[0].endswith('"original prompt"')
        assert not any(text in wire for text in ("truncated draft", "false finish one", "false finish two"))
        assert "continuation_of" not in start("now a new task")
    finally:
        runtime.stop()
        server.shutdown()
        worker.join()
        server.server_close()


@pytest.mark.parametrize("revoke_document", [False, True])
def test_native_attachment_only_turn_sends_image_and_references_and_revokes_inputs(tmp_path, monkeypatch, revoke_document):
    from PIL import Image

    from core.conversation_framework.native_host import ATTACHMENT_PICKER_ROUTE, NATIVE_CALLBACK, NATIVE_INVOKE
    from core.shared.workbench_control_wire import SEQUENCE_CONTROL_ACCESS
    from core.yichen_llm_workbench.v2.browser_service_transport import BROWSER_SERVICE_HOST_OPERATION, CONVERSATION_BROWSER_HOST_ROUTE
    from core.yichen_llm_workbench.v2.sequence_external_transport import SEQUENCE_HOST_OPERATION, SEQUENCE_HOST_ROUTE

    original_png = tmp_path / "selected.png"
    with Image.new("RGB", (3, 3), "green") as image:
        image.save(original_png)
    png = original_png.read_bytes()
    original_text = tmp_path / "selected.txt"
    original_text.write_text("literal UTF-8 attachment body", encoding="utf-8")
    reference = tmp_path / "large-reference.txt"
    with reference.open("wb") as stream:
        stream.write(b"REF_BYTES_MUST_NOT_BE_SENT")
        stream.truncate(10 * 1024 * 1024 + 1)
    selected = [original_png]
    seen = []
    sent, finish = Event(), Event()
    block_client, constructing, release_client = Event(), Event(), Event()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            seen.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            sent.set()
            assert finish.wait(10)
            body = b'{"choices":[{"message":{"content":"attachment received"},"finish_reason":"stop"}]}'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server_thread = Thread(target=server.serve_forever)
    server_thread.start()
    runtime, _, *_ = _runtime(tmp_path, configured=False)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager

    def choose(*, parent_request_id, operation, payload, timeout_seconds):
        if (parent_request_id, operation) == (SEQUENCE_CONTROL_ACCESS, SEQUENCE_CONTROL_ACCESS):
            assert payload["resource"] in {"schedule", "guide", "conversation"}
            return {"state": "unavailable"}
        if (parent_request_id, operation) == (CONVERSATION_BROWSER_HOST_ROUTE, BROWSER_SERVICE_HOST_OPERATION):
            assert payload["kind"] == "sequence_visibility"
            return {"state": "unavailable"}
        if (parent_request_id, operation) == (SEQUENCE_HOST_ROUTE, SEQUENCE_HOST_OPERATION):
            assert payload["kind"] == "discover"
            return {"state": "unavailable"}
        assert parent_request_id == ATTACHMENT_PICKER_ROUTE and operation == NATIVE_CALLBACK
        assert payload["action"] == "attachment.select" and timeout_seconds <= 90
        return {"paths": [str(path) for path in selected]}

    monkeypatch.setattr(runtime._host_gateway, "request", choose)
    original_create = ProviderRuntimeHost._create_provider

    def create_provider(host, channel, config):
        if block_client.is_set():
            constructing.set()
            assert release_client.wait(10)
        return original_create(host, channel, config)

    monkeypatch.setattr(ProviderRuntimeHost, "_create_provider", create_provider)

    def call(operation, payload):
        result = _call(runtime, operation, payload)
        assert result.failure is None, result.failure
        return result.completed

    def native(operation, payload, *, failure=None):
        request = {"owner_person_id": "local-person", "subject_id": "native-attachment-test",
                   "workspace_id": "local-workspace", "identity_epoch": "fixture-session",
                   "operation": operation, "payload": payload}
        if failure is None:
            return call(NATIVE_INVOKE, request)
        assert _call(runtime, NATIVE_INVOKE, request).failure == (failure, False)

    def add(scope, path):
        selected[:] = [path]
        receipt = native("conversation.framework.attachment.select", {
            **scope, "request_id": uuid4().hex, "limit": 1,
        })
        return native("conversation.framework.attachment.add", {
            **scope, "request_id": uuid4().hex, "selection_ref": receipt["items"][0]["selection_ref"],
        })["attachment"]["id"]

    def remove(scope, attachment_id):
        return native("conversation.framework.attachment.remove", {
            **scope, "request_id": uuid4().hex, "attachment_id": attachment_id,
        })

    def wait_state(scope, turn_id, target):
        cursor, events = 0, []
        for _ in range(12):
            page = native("llm.interactive.events.read", {**scope, "after_sequence": cursor, "wait_ms": 1000})
            events.extend(page["events"])
            cursor = page["next_sequence"]
            if any(item["kind"] == "turn.state" and item["payload"]["turn_id"] == turn_id
                   and item["payload"]["state"] == target for item in events):
                return events
        raise AssertionError((target, events[-6:]))

    try:
        runtime.start()
        before = call("llm.management.providers.snapshot", {"schema_version": "2.0",
                                                            "operation": "llm.management.providers.snapshot"})
        setup = _put_provider_payload()
        setup["expected_revision"] = before["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0,
                                 credential_value="attachment-fixture-key")
        draft = setup["mutation"]["channel"]
        draft.update(adapter="openai", base_url=f"http://127.0.0.1:{server.server_port}/v1",
                     auth_kind="bearer", options={"api_variant": "openai_chat_completions"})
        draft["models"][0]["capabilities"].append("vision_input")
        apply_fixture_channel(runtime, setup)
        controls = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        applied = call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "expected_settings_revision": controls["settings"]["settings_revision"],
            "caller_idempotency_key": "native-attachment-default",
            "patch": {"default_main_model_ref": provider_model_option_ref("backup_chat", "backup_model")}})
        assert applied["disposition"] == "applied"
        row = native("conversation.framework.session.create", {"mutation_id": uuid4().hex, "project_id": None,
                                                               "title": "Provider attachment fixture"})["session"]
        scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
        png_id = add(scope, original_png)
        text_id = add(scope, original_text)
        reference_id = add(scope, reference)
        initial = {**scope, "request_id": uuid4().hex, "text": "", "attachment_ids": [png_id, text_id, reference_id]}
        first = native("llm.interactive.turn.start", initial)
        assert first["attachment_ids"] == initial["attachment_ids"]
        assert sent.wait(10), [(item["kind"], item["payload"].get("state"), item["payload"].get("code"))
                               for item in native("llm.interactive.events.read", {**scope, "limit": 100})["events"]]
        queued = native("llm.interactive.turn.queue", {
            **scope, "request_id": uuid4().hex, "text": "", "attachment_ids": [png_id],
        })
        assert remove(scope, png_id)["removed"] and original_png.exists()
        finish.set()
        events = wait_state(scope, first["turn_id"], "completed")
        for _ in range(20):
            queue = native("llm.interactive.queue.list", scope)
            if queue["paused"]:
                break
            page = native("llm.interactive.events.read", {**scope,
                "after_sequence": events[-1]["sequence"], "limit": 100, "wait_ms": 250})
            events.extend(page["events"])
        assert queue["paused"] and queue["entries"][0]["turn_id"] == queued["turn_id"]
        native("llm.interactive.queue.start", {**scope, "request_id": uuid4().hex,
            "expected_revision": queue["revision"]}, failure="llm.interactive.attachment_unavailable")
        messages = [event["payload"] for event in events if event["kind"] == "item.completed"
                    and event["payload"]["item_type"] == "user_message"]
        assert messages[0]["text"] == "" and messages[0]["attachment_ids"] == initial["attachment_ids"]
        assert any(event["kind"] == "turn.state" and event["payload"]["turn_id"] == first["turn_id"]
                   and event["payload"]["state"] == "completed" for event in events)
        assert native("llm.interactive.turn.start", initial) == first
        native("llm.interactive.turn.start", {**initial, "attachment_ids": [text_id]},
               failure="llm.interactive.request_conflict")
        assert len(seen) == 1
        parts = seen[0]["messages"][-1]["content"]
        assert parts[0]["image_url"]["url"] == "data:image/png;base64," + base64.b64encode(png).decode("ascii")
        prefix = "Local file reference only; no file bytes included: "
        copied, = (json.loads(part["text"].split(": ", 1)[1]) for part in parts[1:]
                   if part["text"].startswith("User-attached document text"))
        borrowed, = (json.loads(part["text"].removeprefix(prefix)) for part in parts[1:]
                     if part["text"].startswith(prefix))
        assert copied["name"] == original_text.name and copied["material_ref"] == "attachment:" + text_id
        assert borrowed["name"] == reference.name and borrowed["material_ref"] == "attachment:" + reference_id
        assert "path" not in copied and "path" not in borrowed and "conversation_attachments" not in json.dumps(seen)
        assert json.dumps(str(reference)) not in json.dumps(seen)
        assert copied["text"] == "literal UTF-8 attachment body" and "REF_BYTES_MUST_NOT_BE_SENT" not in json.dumps(seen)
        assert str(reference) not in json.dumps(events)

        follow = native("llm.interactive.turn.start", {**scope, "request_id": uuid4().hex, "text": "New text only."})
        wait_state(scope, follow["turn_id"], "completed")
        assert len(seen) == 2 and "literal UTF-8 attachment body" not in json.dumps(seen[-1])
        revoked_input = add(scope, original_text if revoke_document else original_png)
        block_client.set()
        later = native("llm.interactive.turn.start", {
            **scope, "request_id": uuid4().hex, "text": "", "attachment_ids": [revoked_input],
        })
        assert constructing.wait(10), "the copy must reach the actual provider worker before revoke"
        assert remove(scope, revoked_input)["removed"]
        release_client.set()
        events = wait_state(scope, later["turn_id"], "failed")
        assert any(item["kind"] == "turn.state" and item["payload"]["turn_id"] == later["turn_id"]
                   and item["payload"].get("code") == "llm.interactive.attachment_unavailable" for item in events)
        assert len(seen) == 2 and original_png.read_bytes() == png
    finally:
        finish.set()
        release_client.set()
        try:
            runtime.stop()
        finally:
            server.shutdown()
            server.server_close()
            server_thread.join(5)
