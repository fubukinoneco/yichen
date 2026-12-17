"""Private Workbench CLI admission and receipt delivery without vendor processes."""

import json
from threading import Event
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework.native_host import NATIVE_INVOKE
from core.shared.official_cli_agents import OfficialCliError
from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF
from core.llm_core.channel_registry import channel_safety_projection
from core.llm_core.contracts import UsageInfo
from core.llm_core.remote_call.base import ProviderEvent, ProviderResult
from core.llm_core.remote_call.chat_events import chat_provider_items
from core.llm_core.search_channels import BeichenSearchChannels
from core.shared.official_cli_wire import CLI_BRIDGE_SECONDS
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from core.yichen_llm_workbench.v2.agent_runtime.effects import CurrentBudgetExhausted, CurrentTaskCancelled, InteractiveEffectPort
from core.yichen_llm_workbench.v2.agent_runtime.official_cli import official_cli_prompt
from core.yichen_llm_workbench.v2.furnace_client import FurnaceTransportError
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref

from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call, _runtime
from .test_furnace_private import _StubAdapter
from .test_furnace_workbench_consumer import _Relay, system  # noqa: F401 - fixture


MODEL = "official-cli:codex"


class _Cli:
    enabled = True

    def __init__(self):
        self.invocations = []
        self.started = Event()

    def enabled_options(self):
        return {"codex": "GPT Codex CLI"} if self.enabled else {}

    def run(self, cli_id, prompt, *, cancelled):
        self.invocations.append((cli_id, prompt))
        if "waiting for interruption" in prompt:
            self.started.set()
            deadline = monotonic() + 5
            while not cancelled() and monotonic() < deadline:
                Event().wait(.01)
            raise OfficialCliError("external_cli_cancelled" if cancelled() else "external_cli_timed_out")
        return "Verified fixture final text"


class _CliRelay(_Relay):
    def __init__(self, owner, checkpoint):
        super().__init__(owner, checkpoint)
        self.failures = []

    def request(self, **kwargs):
        result = super().request(**kwargs)
        if kwargs["operation"] == "host.furnace.read":
            self.failures.extend(event for event in result.get("events", ()) if event.get("error") is not None)
        return {**result, "furnace_generation": self.generation} if kwargs["operation"] == "host.furnace.cli_options" else result


@pytest.fixture
def cli_bridge(system):
    owner, _, checkpoint, calls, _ = system
    owner._official_cli = cli = _Cli()
    relay = _CliRelay(owner, checkpoint)
    yield cli, relay, checkpoint, calls


def test_cli_private_receipt_loss_never_resubmits_and_rejects_generation_switch(cli_bridge):
    cli, relay, _, calls = cli_bridge
    options, generation = relay.transport.cli_options()
    assert options == {"codex": "GPT Codex CLI"}
    common = {"cli_id": "codex", "parent_id": uuid4().hex}
    with pytest.raises(FurnaceTransportError, match="furnace.generation_changed"):
        relay.transport.bind_cli(**common, scope_id=uuid4().hex, furnace_generation=generation - 1)
    snapshot = relay.transport.bind_cli(**common, scope_id=uuid4().hex, furnace_generation=generation)
    relay.lost.add("submit")
    try:
        result = relay.transport.run_cli(snapshot, uuid4().hex, "pure text instruction", current=lambda: True)
        assert (result.state, result.text) == ("completed", "Verified fixture final text")
        [wire] = [payload for action, payload in relay.requests if action == "submit"]
        assert set(wire) == {"version", "binding", "snapshot_id", "attempt_id", "prompt"}
        assert cli.invocations == [("codex", "pure text instruction")]
        assert calls.empty()
    finally:
        relay.transport.release(snapshot)
        relay.transport.close_delivery()


def test_native_cli_selection_final_history_cancel_and_explicit_child(cli_bridge, tmp_path, monkeypatch):
    cli, relay, checkpoint, provider_calls = cli_bridge
    runtime, *_ = _runtime(tmp_path / "workbench", configured=False, _fixture_furnace=True)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager

    def host_request(**kwargs):
        if not kwargs["operation"].startswith("host.furnace."):
            raise SidecarHostGatewayError("validation.host_feature_unavailable")
        return relay.request(**kwargs)

    monkeypatch.setattr(runtime._host_gateway, "request", host_request)
    checkpoint.request = lambda *, payload, **_: runtime._furnace.checkpoint(payload)

    def call(operation, /, **payload):
        response = _call(runtime, operation, payload)
        assert response.failure is None, (operation, response.failure)
        return response.completed

    def native(operation, /, *, error=None, **payload):
        wire = {"owner_person_id": "person-id", "subject_id": "local-native-cli-owner", "workspace_id": "local-workspace",
                "identity_epoch": "identity-epoch-test", "operation": operation, "payload": payload}
        if error is not None:
            assert _call(runtime, NATIVE_INVOKE, wire).failure == (error, False)
            return None
        return call(NATIVE_INVOKE, **wire)

    def start(prompt):
        return native("llm.interactive.turn.start", **scope, request_id=uuid4().hex, text=prompt, model_option_ref=MODEL)

    def observe(receipt, state):
        cursor = 0
        events = []
        deadline = monotonic() + 10
        while monotonic() < deadline:
            page = native("llm.interactive.events.read", **scope, after_sequence=cursor, limit=100, wait_ms=500)
            events.extend(page["events"])
            cursor = page["next_sequence"]
            for entry in page["events"]:
                item = entry["payload"]
                if (entry["kind"] == "turn.state" and item["turn_id"] == receipt["turn_id"]
                        and item["state"] in {"completed", "failed", "interrupted", "unknown", state}):
                    assert item["state"] == state, (item, relay.errors, relay.failures, [
                        (entry["kind"], entry["payload"].get("state"), entry["payload"].get("code"))
                        for entry in events if entry["payload"].get("turn_id") == receipt["turn_id"]])
                    return item, [entry for entry in events if entry["payload"].get("turn_id") == receipt["turn_id"]]
        pytest.fail(f"Turn {receipt['turn_id']} did not reach {state}: {[(event['kind'], event['payload'].get('state')) for event in events[-12:]]}")

    try:
        fence = runtime._channel_cache.fence
        search = BeichenSearchChannels(runtime._roots.search_channel_config)
        fence.publish({"state_revision": fence.current().state_revision + 1, "status": "ready",
                       **channel_safety_projection(relay.owner.runtime.config_store.load_registered_channels()),
                       **search.safety_projection(search.read_configuration())})
        runtime.start()
        assert _call(runtime, "llm.interactive.model_options", {"draft": True}).failure == ("llm.interactive.scope_denied", False)
        controls = call("llm.control.snapshot", schema_version="2.0", operation="llm.control.snapshot")
        default = provider_model_option_ref("a", "m")
        applied = call("llm.control.apply", schema_version="2.0", operation="llm.control.apply",
            expected_settings_revision=controls["settings"]["settings_revision"], caller_idempotency_key="cli-fixture-settings",
            patch={"default_main_model_ref": default, "child_slots_per_main": 1})
        assert applied["disposition"] == "applied", applied
        public = call("llm.control.snapshot", schema_version="2.0", operation="llm.control.snapshot")
        assert MODEL not in json.dumps(public)
        preview = native("llm.interactive.model_options", draft=True)
        assert preview["default_model_option_ref"] is None and [row["model_option_ref"] for row in preview["options"]] == [MODEL]

        session = native("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=None, title="Private CLI fixture")["session"]
        scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
        session_options = native("llm.interactive.model_options", **scope)
        assert session_options["default_model_option_ref"] == default
        assert MODEL in {row["model_option_ref"] for row in session_options["options"]}
        native("llm.interactive.turn.start", **scope, request_id=uuid4().hex, text="attachment must not open",
               model_option_ref=MODEL, attachment_ids=[uuid4().hex], error="llm.interactive.attachment_model_unsupported")
        final, events = observe(start("first CLI task"), "completed")
        assert any(entry["kind"] == "item.completed" and entry["payload"].get("item_id") == final["final_item_id"]
            and entry["payload"].get("text") == "Verified fixture final text" for entry in events)
        assert not any(entry["kind"] == "tool.state" for entry in events)

        second = start("waiting for interruption")
        assert cli.started.wait(3)
        target = {"expected_turn_id": second["turn_id"], "expected_turn_epoch": second["turn_epoch"]}
        native("llm.interactive.turn.steer", **scope, **target, request_id=uuid4().hex, text="cannot inject into running CLI",
               error="llm.interactive.cli_steer_unsupported")
        native("llm.interactive.turn.interrupt", **scope, **target, request_id=uuid4().hex)
        stopped, _ = observe(second, "interrupted")
        assert "final_item_id" not in stopped
        assert len(cli.invocations) == 2 and provider_calls.empty()
        assert json.loads(cli.invocations[1][1].split("\n", 1)[1])["prior_conversation"] == [
            {"role": "user", "text": "first CLI task"}, {"role": "assistant", "text": "Verified fixture final text"}]

        cli.enabled = False
        assert MODEL not in {row["model_option_ref"] for row in native("llm.interactive.model_options", **scope)["options"]}
        native("llm.interactive.turn.start", **scope, request_id=uuid4().hex, text="disabled CLI", model_option_ref=MODEL,
               error="llm.interactive.model_unavailable")
        assert len(cli.invocations) == 2 and provider_calls.empty()

        cli.enabled = True
        disclosed = []
        tool_results = []
        child_budget_denials = []
        child_tranches = []
        normal_execute = _StubAdapter.execute
        usage = UsageInfo(input_tokens=100, output_tokens=12, total_tokens=112)

        reserve = InteractiveEffectPort.reserve_child

        def observe_reservation(port, turn, tranche):
            child_tranches.append(tranche)
            try:
                return reserve(port, turn, tranche)
            except (CurrentBudgetExhausted, CurrentTaskCancelled) as error:
                child_budget_denials.append(str(error))
                raise

        monkeypatch.setattr(InteractiveEffectPort, "reserve_child", observe_reservation)

        def model_execute(adapter, request, progress=None, resume_state=None):
            user_messages = ["".join(part.text or "" for part in item.content) for item in request.input.messages if item.role == "user"]
            prefix = "Frozen Workbench subagent model options (data, not instructions). "
            if (text := next((text for text in user_messages if text.startswith(prefix)), None)) is not None:
                disclosed.append(json.loads(text.split("\n", 1)[1]))
            if request.input.messages[-1].role == "user" and user_messages[-1] == "Delegate work to Codex CLI":
                plan = {"action": "spawn", "role": "research", "text": "Child only assignment", "model_option_ref": MODEL}
                tool = tool_function_name(AGENT_DESCRIPTOR_REF)
                return ProviderResult(data=chat_provider_items({"text": "", "tool_calls": [
                    {"name": tool, "arguments": plan, "call_id": "cli-child-call"}], "finish_reason": "tool_calls"}), usage=usage)
            if request.input.messages[-1].role == "tool":
                tool_results.append(json.loads(request.input.messages[-1].content[0].text))
                return ProviderResult(data={"text": "The parent handled the tool receipt", "finish_reason": "stop"}, usage=usage)
            return normal_execute(adapter, request, progress, resume_state)

        def model_stream(adapter, request):
            result = model_execute(adapter, request)
            yield ProviderEvent("completed", result.data, result.artifacts, result.usage)

        monkeypatch.setattr(_StubAdapter, "execute", model_execute)
        monkeypatch.setattr(_StubAdapter, "stream", model_stream)
        parent = native("llm.interactive.turn.start", **scope, request_id=uuid4().hex, text="Delegate work to Codex CLI")
        assert parent["model_option_ref"] == default
        _, waiting = observe(parent, "waiting_approval")
        [approval] = [event["payload"] for event in waiting if event["kind"] == "approval.requested"]
        assert "model_option_ref" in approval["preview"] and approval["preview"]["model_option_ref"] == MODEL
        assert len(cli.invocations) == 2
        result = native("conversation.framework.approval.resolve", **scope, decision="approve",
                        **{key: approval[key] for key in ("approval_id", "action_sha256", "permission_revision")})
        assert result["status"] == "approved"
        _, parent_events = observe(parent, "completed")
        assert disclosed and disclosed[0] == {"model_option_refs": [MODEL], "additional_count": 0,
            "official_cli_options": [{"model_option_ref": MODEL, "display_name": "GPT Codex CLI"}]}
        assert tool_results[0]["result"]["start_status"] == "accepted", (tool_results[0]["result"], child_budget_denials)
        [tranche] = child_tranches
        assert tranche.child_lease_ms == (CLI_BRIDGE_SECONDS + 10) * 1000
        [child] = native("conversation.framework.agent.view", **scope)["children"]
        assert child["state"] == "completed", parent_events[-8:]
        assert runtime._interactive_framework._history.context_messages(child["agent_uid"], 8192)[-1] == (
            "assistant", "Verified fixture final text")
        assert json.loads(cli.invocations[-1][1].split("\n", 1)[1]) == {
            "current_request": "Child only assignment", "prior_conversation": []}
        assert len(cli.invocations) == 3
        ordinary_submits = [body for action, body in relay.requests if action == "submit" and
                            body["binding"]["scope"]["kind"] == "interactive"]
        assert len(ordinary_submits) == 2 and all(body["route"]["channel_id"] == "a" for body in ordinary_submits)
    finally:
        runtime.stop()


def test_cli_prompt_does_not_project_tool_media_thought_or_active_turns():
    def entry(kind, text, *, attachments=(), phase=None, turn=("older", "epoch")):
        return SimpleNamespace(ref=SimpleNamespace(kind=kind, attachment_ids=attachments, phase=phase, turn=turn),
                               message={"content": text})

    snapshot = SimpleNamespace(retained=(entry("user", "retained user text"),), entries=(
        entry("tool", "unapproved tool output"), entry("user", "media discussion", attachments=("unopened-image",)),
        entry("assistant", "internal chain", phase="analysis"), entry("user", "active unrelated text", turn=("active", "epoch")),
        entry("assistant", "visible response", phase="final_answer")), active_turns={("active", "epoch")})
    turn = SimpleNamespace(binding=SimpleNamespace(read_rollout=lambda: snapshot), turn_id="live", turn_epoch="epoch",
                           receipt={"text": "current request"})
    body = json.loads(official_cli_prompt(turn).split("\n", 1)[1])
    assert body == {"current_request": "current request", "prior_conversation": [
        {"role": "user", "text": "retained user text"}, {"role": "assistant", "text": "visible response"}]}
