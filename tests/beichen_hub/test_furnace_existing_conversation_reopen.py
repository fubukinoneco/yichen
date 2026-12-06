"""Reopen an existing conversation that hit the old compatibility window."""

from contextlib import contextmanager
import json
from pathlib import Path
from shutil import copytree
from time import monotonic
from urllib.parse import urlsplit
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework.native_host import NATIVE_INVOKE, NativeConversationHost
from core.llm_core.channel_registry import ChannelRegistry, channel_safety_projection
from core.llm_core.contracts import Operation, VOLCENGINE_CODING_OPENAI_BASE_URL
from core.llm_core.remote_call.http_transport import HttpTransport
from core.llm_core.remote_call.providers.deepseek import adapter as deepseek
from core.llm_core.remote_call.providers.openai import adapter as openai
from core.llm_core.search_channels import BeichenSearchChannels
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
from core.yichen_llm_workbench.v2.agent_runtime.contracts import StartTurnRequest
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.shared_channel_state import CHANNEL_CACHE_REFRESH
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call

from .test_furnace_private import _row, _setup
from .test_furnace_workbench_consumer import _Relay


_LEGACY_LIMIT = 16_896
_CONTEXT_LIMIT_REACHED = "llm.interactive.context_limit_reached"
_READ_EVENTS = "llm.interactive.events.read"
_START = "llm.interactive.turn.start"


def _native(operation, payload):
    return {"owner_person_id": "offline-fixture-owner", "subject_id": "offline-fixture-subject",
        "workspace_id": "offline-fixture-workspace", "identity_epoch": "offline-fixture-epoch",
        "operation": operation, "payload": payload}


def _create_conversation(call, title):
    row = call(NATIVE_INVOKE, _native("conversation.framework.session.create",
        {"mutation_id": uuid4().hex, "project_id": None, "title": title}))["session"]
    return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}


def _seed_failed_turn(framework, scope, model_ref):
    # Seed the old terminal result through the real append-only writer; the old
    # release and its user data are not required to exercise a cold reopen.
    text = "The previous message failed before provider dispatch."
    request = {**scope, "request_id": uuid4().hex, "text": text}
    identity = {"turn_id": uuid4().hex, "turn_epoch": uuid4().hex}
    with framework.invocation(_native(_START, request)):
        binding = framework.issue_binding(**scope)
        binding.append_event(uuid4().hex, "turn.command", {
            **identity, "request_id": request["request_id"], "action": "start", "disposition": "accepted",
            "request_sha256": canonical_sha256(StartTurnRequest.model_validate(request)),
            "model_option_ref": model_ref, "text": text,
        })
        for state in ("queued", "running"):
            binding.transition(identity["turn_id"], state)
            binding.append_event(uuid4().hex, "turn.state", {**identity, "state": state})
        item = {**identity, "item_id": uuid4().hex, "item_type": "user_message"}
        binding.append_event(uuid4().hex, "item.started", item)
        binding.append_event(uuid4().hex, "item.completed", {**item, "part_index": 0, "complete": True, "text": text})
        binding.append_event(uuid4().hex, "sequence.state", {**identity, "state": "available"})
        binding.append_event(uuid4().hex, "context.state", {
            **identity, "window_tokens": None, "input_limit_tokens": _LEGACY_LIMIT,
            "input_tokens": 22_415, "output_reserve_tokens": 2_560,
            "soft_limit_tokens": _LEGACY_LIMIT * 9 // 10, "media_tokens": 0,
            "source": "compatibility_estimate", "window_source": "unknown",
        })
        binding.transition(identity["turn_id"], "failed")
        binding.append_event(uuid4().hex, "turn.state", {
            **identity, "state": "failed", "code": _CONTEXT_LIMIT_REACHED,
        })
    return identity["turn_id"]


def _send_and_wait(native, scope, text, model_ref, answer, *, cursor=0, explicit_model=False):
    started = native(_START, **scope, request_id=uuid4().hex, text=text,
        **({"model_option_ref": model_ref} if explicit_model else {}))
    assert started["model_option_ref"] == model_ref
    events, terminal = [], []
    deadline = monotonic() + 10
    while monotonic() < deadline:
        page = native(_READ_EVENTS, **scope, after_sequence=cursor, wait_ms=1_000, limit=100)
        events += page["events"]
        cursor = page["next_sequence"]
        terminal = [item["payload"] for item in events if item["kind"] == "turn.state"
            and item["payload"].get("state") in {"completed", "failed", "interrupted", "unknown"}]
        if terminal:
            break
    assert [(row["turn_id"], row["state"]) for row in terminal] == [(started["turn_id"], "completed")], terminal
    assert any(item["kind"] == "item.completed" and item["payload"].get("text") == answer for item in events)
    return started["turn_id"], events


@pytest.mark.parametrize("adapter_id", ["deepseek", "volcengine"])
def test_cold_reopen_uses_current_interactive_window_without_replaying_or_blocking_another_conversation(
        tmp_path, monkeypatch, request, adapter_id):
    sent = []
    answer = "Controlled reply in the original conversation."
    coding = adapter_id == "volcengine"
    endpoint = VOLCENGINE_CODING_OPENAI_BASE_URL if coding else "https://api.deepseek.com"
    parsed = urlsplit(endpoint)
    provider_model = "ark-code-latest" if coding else "deepseek-v4-flash"

    def wire(http_request):
        assert (http_request.url.host, http_request.url.path) == (parsed.hostname, parsed.path + "/chat/completions")
        sent.append(json.loads(http_request.content))
        return httpx.Response(200, json={"choices": [{"message": {"content": answer}, "finish_reason": "stop"}]})

    monkeypatch.setattr(openai if coding else deepseek, "HttpTransport", lambda **options: HttpTransport(
        **options, transport=httpx.MockTransport(wire)))
    channel_id, model_id = adapter_id, "main"
    channel = _row(channel_id, model=model_id, endpoint=endpoint,
        api_key="offline-fixture-key", operations={Operation.CHAT}).model_copy(update={
            "provider_id": channel_id, "adapter": channel_id, "channel_role": "chat",
            "options": {"api_variant": "openai_chat_completions"},
        })
    channel.models[0].provider_model = provider_model
    channel.models[0].capabilities = {"tool_calling"}
    model_ref = provider_model_option_ref(channel_id, model_id)
    small_model = "declared-small"
    small_ref = provider_model_option_ref(channel_id, small_model)
    channel.models.append(channel.models[0].model_copy(update={"model_id": small_model}))
    channel.options["model_context_window_tokens"] = {small_model: 64_000}
    furnace, core, gateway, checkpoint, _, _ = _setup(tmp_path, monkeypatch, [channel], stub=False)
    request.addfinalizer(gateway.stop)
    request.addfinalizer(furnace.close)
    relay = _Relay(furnace, checkpoint)
    host_gateway = SidecarHostGateway()
    native_request = host_gateway.request

    def route_host_request(*, operation, **kwargs):
        # Furnace is in process; optional native services remain unbound.
        target = relay.request if operation.startswith("host.furnace.") else native_request
        return target(operation=operation, **kwargs)

    monkeypatch.setattr(host_gateway, "request", route_host_request)

    source, resources = Path(__file__).resolve().parents[2], tmp_path / "resources"
    for resource in ("core/yichen_llm_workbench/config", "tool_packages/browser.service",
                     "tool_packages/beichen.target", "tool_packages/resource_index.structure"):
        copytree(source / resource, resources / resource)
    roots = WorkbenchRoots.resolve(str(tmp_path / "workbench"), str(resources),
        channel_config_root=str(core.config_store.channel_config_root),
        search_channel_config=str(tmp_path / "search" / "channels.json"),
        channel_permit_root=str(tmp_path / "channel-permits"))
    search = BeichenSearchChannels(roots.search_channel_config)

    @contextmanager
    def running():
        runtime = WorkbenchV2SidecarRuntime(roots, session_token="s" * 64, host_gateway=host_gateway)
        runtime._channel_cache.fence.publish({"state_revision": 1, "status": "ready",
            **channel_safety_projection(core.config_store.load_registered_channels()),
            **search.safety_projection(search.read_configuration())})

        def call(operation, payload):
            result = _call(runtime, operation, payload)
            assert result.failure is None, (result.failure, runtime._request_failure_diagnostics.recent(limit=2))
            return result.completed

        try:
            runtime.start()
            monkeypatch.setattr(checkpoint, "request", lambda *, payload, **_: runtime.check_furnace_effect(payload))
            yield runtime, call
        finally:
            runtime.stop()

    with running() as (runtime, call):
        settings = call("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        assert call("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "expected_settings_revision": settings["settings"]["settings_revision"],
            "caller_idempotency_key": "existing-conversation-model",
            "patch": {"default_main_model_ref": model_ref},
        })["disposition"] == "applied"
        scope = _create_conversation(call, "Existing failed conversation")
        assert type(runtime._interactive_framework) is NativeConversationHost
        old_turn = _seed_failed_turn(runtime._interactive_framework, scope, model_ref)
        previous = call(NATIVE_INVOKE, _native(_READ_EVENTS, scope))

    history = roots.data_root / "conversation_framework" / "history" / scope["conversation_id"] / "events.jsonl"
    old_bytes = history.read_bytes()
    assert previous["events"][-1]["payload"]["code"] == _CONTEXT_LIMIT_REACHED
    assert not sent
    with running() as (runtime, call):
        def native(operation, **payload):
            return call(NATIVE_INVOKE, _native(operation, payload))

        [reopened] = native("conversation.framework.session.list")["sessions"]
        assert reopened["session"]["conversation_id"] == scope["conversation_id"]
        assert reopened["project_id"] == scope["project_id"]
        assert native(_READ_EVENTS, **scope)["events"] == previous["events"]
        directory = native("llm.interactive.model_options", **scope)
        assert directory["default_model_option_ref"] == model_ref
        options = {item["model_option_ref"]: item for item in directory["options"]}
        assert options[model_ref]["conversation_window_tokens"] == options[small_ref]["conversation_window_tokens"] == 512_000
        assert options[model_ref]["channel_window_tokens"] == (None if coding else 1_048_576)
        assert options[small_ref]["channel_window_tokens"] == 64_000
        assert options[small_ref]["channel_window_source"] == "configured_context_window"
        assert not sent and not [body for action, body in relay.requests if action == "submit"]

        other_scope = _create_conversation(call, "Independent conversation")
        other_text = "A new turn in an independent conversation."
        assert other_scope["conversation_id"] != scope["conversation_id"]
        _, other_events = _send_and_wait(native, other_scope, other_text, small_ref, answer, explicit_model=True)
        [lower_pressure] = [item["payload"] for item in other_events if item["kind"] == "context.state"]
        assert lower_pressure["channel_window_tokens"] == 64_000
        assert lower_pressure["input_limit_tokens"] == options[small_ref]["input_limit_tokens"]
        assert not any(item["kind"] == "compaction.state" for item in other_events)
        assert native(_READ_EVENTS, **scope)["events"] == previous["events"]

        text = "A new turn on the same conversation. " + "Synthetic context. " * 1_170
        cursor = previous["next_sequence"]
        rounds = 4 if coding else 1
        main_texts = [text + str(step) for step in range(rounds)]
        for message in main_texts:
            new_turn, events = _send_and_wait(native, scope, message, model_ref, answer, cursor=cursor)
            cursor = events[-1]["sequence"]
            assert not any(item["kind"] == "compaction.state" for item in events)
        assert new_turn != old_turn
        [pressure] = [item["payload"] for item in events if item["kind"] == "context.state"]
        assert pressure["turn_id"] == new_turn and pressure["conversation_window_tokens"] == 512_000
        for key in ("channel_window_source", "channel_window_tokens", "input_limit_tokens"):
            assert pressure[key] == options[model_ref][key]
        old_limit = 27_033 if coding else _LEGACY_LIMIT
        assert old_limit < pressure["input_tokens"] < pressure["input_limit_tokens"]

        expected_texts = [other_text, *main_texts]
        expected_models = [small_model, *([model_id] * rounds)]
        if coding:
            # Save a new option for one exact model while the same owner and
            # conversation remain open, then publish the owner revision.
            pre_edit_bytes = history.read_bytes()
            registry = ChannelRegistry(core.config_store)
            registered = registry.snapshot()
            original = next(row["channel"] for row in registered["channels"] if row["channel"]["channel_id"] == channel_id)
            new_window = 128_000
            saved = registry.apply({"expected_revision": registered["catalog_revision"], "mutation": {
                "mutation_kind": "put_channel", "channel": {**original, "options": {
                    **original["options"], "model_context_window_tokens": {small_model: new_window},
                }},
            }})
            new_revision = saved["catalog"]["receipt"]["catalog_revision"]
            assert new_revision == registered["catalog_revision"] + 1
            fence = runtime._channel_cache.fence
            fence.publish({"state_revision": fence.current().state_revision + 1, "status": "ready",
                **channel_safety_projection(core.config_store.load_registered_channels()),
                **search.safety_projection(search.read_configuration())})
            assert call(CHANNEL_CACHE_REFRESH, {"schema_version": "2.0", "operation": CHANNEL_CACHE_REFRESH})[
                "catalog_revision"] == new_revision
            updated = native("llm.interactive.model_options", **scope)
            observed = {item["model_option_ref"]: item for item in updated["options"]}
            assert updated["catalog_revision"] > directory["catalog_revision"]
            assert updated["default_model_option_ref"] == model_ref
            assert observed[model_ref]["channel_window_tokens"] is None
            effective = observed[small_ref]
            assert (effective["conversation_window_tokens"], effective["channel_window_tokens"],
                    effective["input_limit_tokens"], effective["channel_window_source"]) == (
                512_000, new_window, 119_040, "configured_context_window")
            assert effective["input_limit_tokens"] > lower_pressure["input_limit_tokens"]

            edited_text = "Continue this conversation on the model with the edited channel setting."
            _, edited = _send_and_wait(native, scope, edited_text, small_ref, answer, cursor=cursor, explicit_model=True)
            [new_pressure] = [item["payload"] for item in edited if item["kind"] == "context.state"]
            for key in ("conversation_window_tokens", "channel_window_tokens", "channel_window_source", "input_limit_tokens"):
                assert new_pressure[key] == effective[key]
            assert not any(item["kind"] == "compaction.state" for item in edited)
            assert history.read_bytes().startswith(pre_edit_bytes)
            assert [body for action, body in relay.requests if action == "bind"][-1]["catalog_generation"] == new_revision
            expected_texts.append(edited_text)
            expected_models.append(small_model)

    assert [sample["model"] for sample in sent] == [provider_model] * len(expected_texts)
    assert [sample["messages"][-1] for sample in sent] == [{"role": "user", "content": text} for text in expected_texts]
    assert [body["route"] for action, body in relay.requests if action == "submit"] == [
        {"channel_id": channel_id, "model_id": model} for model in expected_models]
    assert history.read_bytes().startswith(old_bytes)
