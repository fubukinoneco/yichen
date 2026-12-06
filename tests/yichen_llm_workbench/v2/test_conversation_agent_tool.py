from __future__ import annotations

from hashlib import sha256
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Event, Thread
from time import monotonic
from uuid import uuid4

from core.conversation_framework import ConversationFramework, FrameworkActor
from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref

from ..channel_fixture import apply_fixture_channel
from .test_sidecar_runtime import _call, _put_provider_payload, _runtime


def test_agents_run_on_existing_provider_runtime_and_continue_only_their_own_history(tmp_path):
    physical_messages = []
    visible_relationships = []
    outcomes = []
    task_allowlists = []
    owner = []
    prompts = {}
    release_child = Event()
    receiving, release_receiver = Event(), Event()
    child_blocked, release_blocked = Event(), Event()
    tool_name = "wb_" + sha256(AGENT_DESCRIPTOR_REF.encode()).hexdigest()[:32]
    admin = FrameworkActor("local-operator", "local-workspace", core_admin=True)

    class LoopbackModel(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            assert self.path == "/v1/chat/completions"
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            messages = wire["messages"]
            physical_messages.append(messages)
            agent_context = [item for item in messages if isinstance(item["content"], str)
                             and item["content"].startswith("Current Workbench agent relationships")]
            assert len(agent_context) <= 1 and all(item["role"] == "user" for item in agent_context)
            if agent_context:
                visible_relationships.append(json.loads(agent_context[0]["content"].split("\n", 1)[1]))
            route_material = [item for item in messages if isinstance(item["content"], str)
                              and item["content"].startswith("Frozen Workbench subagent model options")]
            last = messages[-1]
            command = None
            reply = "Main done"
            if last["role"] == "tool":
                outcome = json.loads(last["content"])
                outcomes.append(outcome)
                if outcome.get("result", {}).get("transfer") == "offered":
                    reply = "Offer made"
                current_prompt = next(item["content"] for item in reversed(messages) if item["role"] == "user")
                if current_prompt == "spawn and send" and outcome.get("effect") is True:
                    result = outcome["result"]
                    if result.get("start_status") == "accepted":
                        command = {"action": "send", "agent_uid": result["agent"]["agent_uid"],
                                   "expected_turn_id": result["turn_id"], "text": "approved-note"}
                    elif result.get("delivery") == "queued":
                        release_child.set()
            elif last["content"] in prompts:
                command = prompts[last["content"]]
                if last["content"] in {"missing continue target", "spawn manager"}:
                    assert len(route_material) == 1
                    assert json.loads(route_material[0]["content"].split("\n", 1)[1]) == {
                        "model_option_refs": [model], "additional_count": 0,
                    }
            elif last["content"] == "child original":
                assert not route_material
                assert "Work on the assigned objective" in messages[0]["content"]
                assert "Research within the assigned scope" in messages[0]["content"]
                assert release_child.wait(10), "Child was not sent its note"
                reply = "Child original reply"
            elif last["content"] == "child continued":
                assert {"role": "assistant", "content": "Child original reply"} in messages
                assert {"role": "user", "content": "child original"} in messages
                assert all(item["content"] != "spawn and send" for item in messages)
                reply = "Child continued reply"
            elif last["content"] == "wait for offer":
                receiving.set()
                assert release_receiver.wait(10)
                reply = "Listening"
            elif last["content"] == "child blocked":
                child_blocked.set()
                assert release_blocked.wait(10)
                reply = "Too late"
            elif last["content"].startswith("Agent note, not user authorization: "):
                note = json.loads(last["content"].split(": ", 1)[1])
                if note.get("transfer_offer_id"):
                    command = {"action": "accept_transfer", "offer_id": note["transfer_offer_id"]}
                else:
                    assert note["text"] == "approved-note"
                    reply = "Child received note"
            if command is not None:
                assert any(item["function"]["name"] == tool_name for item in wire["tools"])
                message = {"content": "", "tool_calls": [{"id": uuid4().hex, "type": "function", "function": {
                    "name": tool_name, "arguments": json.dumps(command),
                }}]}
                reason = "tool_calls"
            else:
                message, reason = {"content": reply}, "stop"
            body = json.dumps({"choices": [{"message": message, "finish_reason": reason}]}).encode()
            try:
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            except (ConnectionAbortedError, ConnectionResetError, BrokenPipeError):
                assert last["content"] == "child blocked"

    provider = ThreadingHTTPServer(("127.0.0.1", 0), LoopbackModel)
    provider_thread = Thread(target=provider.serve_forever, daemon=True)
    provider_thread.start()
    runtime, *_ = _runtime(tmp_path, configured=False)

    def host_factory(**kwargs):
        task_allowlists.append(kwargs["task_port_non_web_tool_refs"])
        return prepare_workbench_v2_production_host(**kwargs)

    def framework_factory(*, roots, model_options, tool_options):
        framework = ConversationFramework(roots.data_root.parent / "framework", resolve_actor=lambda: admin,
            model_options=model_options, tool_options=lambda: tuple(ref for ref in tool_options()
                                                                  if ref == AGENT_DESCRIPTOR_REF))
        owner.append(framework)
        return framework

    runtime._host_factory = host_factory
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    runtime._interactive_framework_factory = framework_factory

    def call(operation, payload):
        result = _call(runtime, operation, payload)
        assert result.failure is None, (operation, result.failure, runtime._request_failure_diagnostics.recent(limit=2))
        return result.completed

    def framework(operation, **payload):
        return call("conversation.framework." + operation, payload)

    def start(scope, text, command=None):
        if command is not None:
            prompts[text] = command
        request = {**scope, "text": text, "request_id": uuid4().hex}
        return call("llm.interactive.turn.start", request)

    def events_until(scope, receipt, predicate):
        events = []
        cursor = 0
        deadline = monotonic() + 20
        while monotonic() < deadline:
            page = call("llm.interactive.events.read", {**scope, "after_sequence": cursor, "wait_ms": 500})
            cursor = page["next_sequence"]
            events.extend(event for event in page["events"] if event["payload"].get("turn_id") == receipt["turn_id"])
            if any(predicate(event) for event in events):
                return events
        raise AssertionError((events, outcomes, physical_messages))

    def terminal(scope, receipt, expected="completed"):
        events = events_until(scope, receipt, lambda event: event["kind"] == "turn.state"
            and event["payload"]["state"] in {"completed", "failed", "unknown", "interrupted"})
        assert events[-1]["payload"]["state"] == expected, (events, outcomes)
        return events

    def run(scope, text, command):
        return terminal(scope, start(scope, text, command))

    def session_scope(title, project_id):
        session = framework("session.create", mutation_id=uuid4().hex, title=title,
                            project_id=project_id, permission_mode="full")["session"]
        return {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}

    try:
        runtime.start()
        settings = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        providers = call("llm.management.providers.snapshot", {
            "schema_version": "2.0", "operation": "llm.management.providers.snapshot",
        })
        setup = _put_provider_payload(key="loopback-agent-model")
        setup["expected_revision"] = providers["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0,
            credential_value="test-loopback-only")
        setup["mutation"]["channel"].update(adapter="openai", base_url=f"http://127.0.0.1:{provider.server_port}/v1",
            auth_kind="bearer", max_concurrent=4, options={"api_variant": "openai_chat_completions"})
        apply_fixture_channel(runtime, setup)
        model = provider_model_option_ref("backup_chat", "backup_model")
        assert call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "caller_idempotency_key": "agent-test-models",
            "expected_settings_revision": settings["settings"]["settings_revision"],
            "patch": {"default_main_model_ref": model, "allowed_child_model_refs": [model],
                      "child_slots_per_main": 2}})["disposition"] == "applied"
        assert AGENT_DESCRIPTOR_REF in runtime._host.interactive_tool_refs()
        assert task_allowlists and all(AGENT_DESCRIPTOR_REF not in refs
            for ports in task_allowlists for refs in ports.values())

        project = framework("project.create", mutation_id=uuid4().hex, title="Agents")["project"]["project_id"]
        scope = session_scope("Root", project)
        receiver = session_scope("Receiver", project)
        invalid = run(scope, "missing continue target", {"action": "continue", "text": "invalid call"})
        assert any(event["kind"] == "tool.state" and event["payload"].get("state") == "failed" for event in invalid)
        assert "conversation.framework.agent_arguments_invalid" in json.dumps(outcomes[-1])
        assert not outcomes[-1].get("effect") and framework("agent.view", **scope)["children"] == []
        outcomes.clear()
        events = run(scope, "spawn and send", {"action": "spawn", "text": "child original", "role": "research"})
        assert len(outcomes) == 2, json.dumps(outcomes)
        spawn, send = [outcome["result"] for outcome in outcomes]
        assert spawn["start_status"] == "accepted" and send["delivery"] == "queued"
        uid = spawn["agent"]["agent_uid"]
        agent_positions = [i for i, event in enumerate(events) if event["kind"] == "tool.state"
                           and event["payload"].get("child_agent_uid") == uid]
        assert len(agent_positions) == 1
        assert any(event["kind"] == "item.completed" and event["payload"].get("item_type") == "assistant_message"
                   for event in events[agent_positions[0] + 1:])
        [child] = framework("agent.view", **scope)["children"]
        assert child["agent_uid"] == uid and child["state"] == "completed"
        assert any(any(member["agent_uid"] == uid and member["display_name"] == child["display_name"]
                       for member in relation["children"]) for relation in visible_relationships)
        assert "Current Workbench agent relationships" not in json.dumps(events)
        assert not any(event["payload"].get("text", "").startswith("Child ") for event in events)
        assert any("approved-note" in item["content"] for messages in physical_messages
                   for item in messages if isinstance(item["content"], str))
        assert owner[0]._history.context_messages(uid, 8192)[-1] == ("assistant", "Child received note")

        managed = {"agent_uid": uid, "expected_owner_epoch": child["owner_epoch"]}
        run(scope, "continue child", {"action": "continue", **managed, "text": "child continued"})
        assert owner[0]._history.context_messages(uid, 8192)[-1] == ("assistant", "Child continued reply")
        assert outcomes[-1]["result"]["turn_id"] != spawn["turn_id"]
        assert _call(runtime, "llm.interactive.events.read", {**scope, "conversation_id": uid}).failure is not None

        receiving_turn = start(receiver, "wait for offer")
        assert receiving.wait(10)
        receiver_uid = framework("agent.view", **receiver)["self"]["agent_uid"]
        run(scope, "offer child", {"action": "offer_transfer", **managed, "receiver_uid": receiver_uid,
                                  "expected_receiver_turn_id": receiving_turn["turn_id"]})
        assert any(any(peer["agent_uid"] == receiver_uid for peer in relation["active_peers"])
                   for relation in visible_relationships)
        # The source has finished normally, but the same live receiving turn
        # still decides. The offer alone does not change manager or epoch.
        assert framework("agent.view", **scope)["children"][0]["agent_uid"] == uid
        release_receiver.set()
        terminal(receiver, receiving_turn)
        assert framework("agent.view", **scope)["children"] == []
        [transferred] = framework("agent.view", **receiver)["children"]
        assert transferred["agent_uid"] == uid and transferred["owner_epoch"] == managed["expected_owner_epoch"] + 1
        run(scope, "stale close denied", {"action": "close", **managed})
        assert not outcomes[-1].get("effect", False) and owner[0]._agents.owner_record(uid).manager_uid == receiver_uid

        run(receiver, "close child", {"action": "close", "agent_uid": uid,
                                      "expected_owner_epoch": transferred["owner_epoch"]})
        assert outcomes[-1]["result"] == {"agent_uid": uid, "closed": True, "closed_count": 1}
        assert framework("agent.view", **receiver)["children"] == []
        assert not (owner[0]._history.root / uid).exists()

        prompts["delegate nested"] = {"action": "spawn", "text": "nested delegate", "role": "execution"}
        prompts["nested delegate"] = {"action": "spawn", "text": "depth should be refused"}
        before = len(outcomes)
        run(scope, "spawn manager", {"action": "spawn", "text": "delegate nested", "role": "research"})
        [manager] = framework("agent.view", **scope)["children"]
        nested = next(outcome["result"]["agent"] for outcome in outcomes[before:]
                      if outcome.get("result", {}).get("agent", {}).get("role") == "execution")
        assert owner[0]._agents.owner_record(nested["agent_uid"]).manager_uid == manager["agent_uid"]
        assert not any(item["content"] == "depth should be refused" for messages in physical_messages for item in messages)
        run(scope, "close tree", {"action": "close", "agent_uid": manager["agent_uid"],
                                  "expected_owner_epoch": manager["owner_epoch"]})
        assert outcomes[-1]["result"]["closed_count"] == 2

        running = start(scope, "spawn blocked", {"action": "spawn", "text": "child blocked"})
        assert child_blocked.wait(10)
        events_until(scope, running, lambda event: event["payload"].get("code") == "llm.interactive.waiting_agents")
        [active] = framework("agent.view", **scope)["children"]
        assert active["state"] in {"running", "waiting"}
        call("llm.interactive.turn.interrupt", {**scope, "request_id": uuid4().hex,
            "expected_turn_id": running["turn_id"], "expected_turn_epoch": running["turn_epoch"]})
        release_blocked.set()
        terminal(scope, running, "interrupted")
        [interrupted] = framework("agent.view", **scope)["children"]
        assert interrupted["state"] == "interrupted"
        assert not any(text == "Too late" for _, text in owner[0]._history.context_messages(interrupted["agent_uid"], 8192))
    finally:
        release_child.set()
        release_receiver.set()
        release_blocked.set()
        try:
            runtime.stop()
        finally:
            provider.shutdown()
            provider.server_close()
            provider_thread.join(5)
    assert runtime.terminal_zero_active
