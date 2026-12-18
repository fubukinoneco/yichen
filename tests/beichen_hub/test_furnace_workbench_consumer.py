"""Workbench consumer against the original Furnace runtime, offline.

The relay models the authenticated native framing/stamps; the owner scheduler,
runtime, receipts, immutable media and Workbench request adaptation are real.
"""

from contextlib import contextmanager
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from pathlib import Path
from threading import Event
from time import monotonic, monotonic_ns
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.yichen_llm_workbench.assets import WorkbenchAssetManager
from core.yichen_llm_workbench.contracts import INTERNAL_NATIVE_TOOL_STATE_KEY, JobRequest, Operation
from core.yichen_llm_workbench.providers import ProviderExecutionError
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.furnace_client import FurnaceTransport, FurnaceTransportError, _result_data
from core.yichen_llm_workbench.v2.agent_runtime.codec import InteractiveCodec
from core.yichen_llm_workbench.v2.agent_runtime.context import ContextLimits, estimate_context
from core.yichen_llm_workbench.v2.agent_runtime.provider_items import (
    PRIVATE_EXCHANGE, PRIVATE_ITEM_ID, PRIVATE_REASONING_COST, InteractiveWireOptions,
)
from core.yichen_llm_workbench.v2.agent_runtime.runtime import InteractiveAgentRuntime
from core.yichen_llm_workbench.v2.provider_media import ManagedProviderInputMaterializer
from core.yichen_llm_workbench.v2.shared_channel_catalog import SharedWorkbenchProviderCatalog
from core.yichen_llm_workbench.v2.tools.data_chart import create_data_chart_descriptor

from .test_furnace_private import FurnaceError, PREFIX, _WAV, _binding, _row, _setup, system  # noqa: F401 - fixture


class _Relay:
    def __init__(self, owner, checkpoint):
        self.owner = owner
        self.requests = []
        self.lost = set()
        self.busy = set()
        self.released = Event()
        self.release_receipts = []
        self.errors = []
        self.bad_receipt = False
        self.corrupt_channel = None
        self.corrupt_attempts = set()
        self.generation = 3
        self.drop_bind_replies = 0
        self.transport = FurnaceTransport(self)
        checkpoint.request = self.checkpoint

    def checkpoint(self, *, payload, **_):
        return self.transport.checkpoint(payload)

    def request(self, *, parent_request_id, operation, payload, timeout_seconds):
        assert parent_request_id == "workbench-native-furnace" and timeout_seconds <= 3
        action = operation.removeprefix("host.furnace.")
        expected = payload.get("furnace_generation")
        if expected is not None and expected != self.generation:
            raise SidecarHostGatewayError("furnace.generation_changed")
        scope = payload["scope"]
        binding = _binding(scope["id"], kind=scope["kind"], parent=scope.get("parent_id"), furnace=self.generation)
        wire = {"version": 1, "binding": binding,
                **{key: value for key, value in payload.items() if key not in {"version", "scope", "furnace_generation"}}}
        self.requests.append((action, wire))
        if action == "submit" and self.corrupt_channel == wire.get("route", {}).get("channel_id") and self.corrupt_channel is not None:
            self.corrupt_attempts.add(wire["attempt_id"])
        if action in self.busy:
            self.busy.remove(action)
            raise SidecarHostGatewayError("furnace.busy")
        try:
            result = self.owner.dispatch(PREFIX + action, wire)
        except FurnaceError as error:
            self.errors.append((action, error.code))
            raise SidecarHostGatewayError(error.code) from None
        if action == "bind" and self.drop_bind_replies > 0:
            self.drop_bind_replies -= 1
            raise SidecarHostGatewayError("sidecar.host_request_timed_out")
        if action in self.lost:
            self.lost.remove(action)
            raise SidecarHostGatewayError("sidecar.host_request_timed_out")
        if action == "release":
            self.release_receipts.append(result)
            self.released.set()
        if action in {"bind", "catalog"}:
            result["furnace_generation"] = self.generation
        if action == "read" and (self.bad_receipt or wire.get("attempt_id") in self.corrupt_attempts) and result.get("terminal_receipt"):
            result["terminal_receipt"] = {**result["terminal_receipt"], "sha256": "0" * 64}
        return result


def _ready(system, tmp_path):
    owner, _runtime, checkpoint, calls, _release = system
    relay = _Relay(owner, checkpoint)
    models = SharedWorkbenchProviderCatalog(tmp_path / "not-a-config-root", furnace=relay.transport)
    models.publish(models.capture())
    assert models.store is None
    projection = models.snapshot().model_dump_json()
    assert all(value not in projection for value in ("old.example", "old-key", "private-model"))
    [channel] = [channel for channel in models.physical_channels() if channel.channel_id == "a"]
    assert channel.api_key == "" and channel.credential_ready
    cache = WorkbenchAssetManager(tmp_path / "workbench-owned")
    return relay, channel, cache, calls


def _execute(relay, channel, cache, snapshot, operation, source, **kwargs):
    import threading
    request = JobRequest.model_construct(job_id="origin", step_id="model-1", operation=operation,
                                        channel_id=channel.channel_id, model_id="m", input=source)
    invocation = relay.transport.invocation(snapshot, request=request, channel=channel, assets=cache,
        timeout=1800, request_timeout=120, cancelled=threading.Event(), authority=lambda: True, **kwargs)
    return invocation


def _furnace_context(snapshot, materials):
    registration = SimpleNamespace(private_route_binding=SimpleNamespace(fingerprint=lambda: "fixture-route"))
    binding = SimpleNamespace(subject_id="fixture-subject", conversation_id="fixture-conversation",
                              owner_epoch="fixture-epoch", authority_revision=None, read_provider_protocol=None,
                              write_provider_protocol=None)
    turn = SimpleNamespace(binding=binding, spec=SimpleNamespace(furnace_snapshot=snapshot,
                           provider_registration=registration), provider_material={})
    runtime = InteractiveAgentRuntime(kernel=None, effects=None, validate_binding=None)
    for uid, material in materials.items():
        runtime._write_provider_material(turn, uid, material)
    return runtime, turn


def _wire_size(payload):
    return len(httpx.Request("POST", "https://fixture.invalid", json=payload).content)


def test_failed_dependency_recheck_does_not_revoke_another_task_or_dispatch(tmp_path, monkeypatch):
    row = _row("a").model_copy(update={"max_concurrent": 2})
    owner, core, gateway, gate, calls, release = _setup(tmp_path, monkeypatch, [row], worker_threads=2)
    entered, finish_check = Event(), Event()
    try:
        _check_dependency_isolation(tmp_path, (owner, core, gate, calls, release), entered, finish_check)
    finally:
        finish_check.set()
        release.set()
        owner.close()
        gateway.stop()


def _check_dependency_isolation(tmp_path, system, entered, finish_check):
    relay, channel, cache, calls = _ready(system, tmp_path)
    routes = [("a", "m", Operation.CHAT)]
    blocked = relay.transport.bind(kind="task", scope_id="waiting-check", catalog_generation=1,
        furnace_generation=3, routes=routes)
    healthy = relay.transport.bind(kind="task", scope_id="healthy-check", catalog_generation=1,
        furnace_generation=3, routes=routes)
    source = {"messages": [{"role": "user", "content": "hello"}]}
    check_replies = []
    gate = system[2]

    def checkpoint(*, payload, **options):
        reply = relay.checkpoint(payload=payload, **options)
        check_replies.append(reply)
        return reply

    gate.request = checkpoint

    def observe(*_):
        pass

    def check():
        entered.set()
        if not finish_check.wait(8):
            raise RuntimeError("test did not release the isolated checkpoint")
        raise TimeoutError("synthetic dependency could not be rechecked")

    observe.furnace_check = check
    waiting = _execute(relay, channel, cache, blocked, Operation.CHAT, source, observer=observe)
    independent = _execute(relay, channel, cache, healthy, Operation.CHAT, source)
    with ThreadPoolExecutor(max_workers=2) as executor:
        pending = executor.submit(waiting.execute, None, None)
        try:
            assert entered.wait(5) and calls.empty()
            running = executor.submit(independent.execute, None, None)
            assert running.result(timeout=5)["data"]["text"] == "hello"
            assert not pending.done()
        finally:
            finish_check.set()
        with pytest.raises(ProviderExecutionError) as error:
            pending.result(timeout=5)
    assert error.value.code == "llm.workbench.channels.unavailable"
    assert not waiting.physical_started and independent.physical_started and calls.qsize() == 1
    assert check_replies == [{"allowed": True}, {"allowed": False, "unavailable": True}]


def test_official_deepseek_window_is_bound_to_the_physical_chat_route(tmp_path, monkeypatch):
    from core.beichen_hub.furnace_private import _verified_context
    from core.yichen_llm_workbench.v2.agent_runtime.context import context_limits, estimate_context

    def deepseek(channel_id, endpoint, *, provider_model="deepseek-flash", model_id="m", **overrides):
        row = _row(channel_id, model=model_id, endpoint=endpoint, operations={Operation.CHAT})
        return row.model_copy(update={"provider_id": "deepseek", "adapter": "deepseek",
            "models": [row.models[0].model_copy(update={"provider_model": provider_model})],
            "options": {"verified_context": {model_id: {"source": "official_deepseek_model_spec",
                    "window_tokens": 900_000, "max_output_tokens": 250_000}},
                "interactive_context_profiles": {model_id: "deepseek_official_flash_chat.v1"}}, **overrides})

    official = "https://api.deepseek.com"
    direct = deepseek("official", official)
    supported = [direct, deepseek("official-v1", official + "/v1/"),
        deepseek("deepseek", official, provider_model="deepseek-v4-flash", model_id="deepseek_flash"),
        deepseek("pro", official, provider_model="deepseek-v4-pro")]
    not_supported = [
        deepseek("proxy", "https://proxy.example/v1", provider_model="deepseek-v4-flash", model_id="deepseek_flash"),
        deepseek("other-endpoint", official + "/beta"),
        deepseek("lookalike", "https://api.deepseek.com.example/v1"),
        deepseek("custom-model", official, provider_model="custom-model", model_id="deepseek-flash"),
        deepseek("other-provider", official, provider_id="not-deepseek"),
    ]
    # These variants are also ineligible even before channel registration.
    for overrides in ({"auth_kind": "none"}, {"channel_role": "vision"}, {"headers": {":authority": "proxy.example"}}):
        assert _verified_context(direct.model_copy(update=overrides), direct.models[0]) is None
    for headers in ({"hOsT": "proxy.example"}, {"aUtHoRiZaTiOn": "Bearer fixture"}):
        overridden = direct.model_copy(update={"headers": headers})
        assert _verified_context(overridden, direct.models[0]) is None
        with pytest.raises(ValueError, match="channel headers cannot override"):
            type(direct).model_validate(overridden.model_dump())
    assert _verified_context(direct, direct.models[0].model_copy(update={"operations": {Operation.IMAGE_UNDERSTANDING}})) is None
    owner, core, gateway, checkpoint, calls, _ = _setup(tmp_path, monkeypatch, [*supported, *not_supported])
    try:
        saved = core.config_store.channel_config_root / "channels.json"
        original_bytes = saved.read_bytes()
        catalog = SharedWorkbenchProviderCatalog(tmp_path / "unused", furnace=_Relay(owner, checkpoint).transport)
        catalog.publish(catalog.capture())
        public = catalog.snapshot().model_dump_json()
        assert "interactive_context_profiles" not in public and "verified_context" not in public
        channels = {channel.channel_id: channel for channel in catalog.physical_channels()}
        assert channels.keys() == {row.channel_id for row in [*supported, *not_supported]}

        def route(channel):
            return {"channel_id": channel.channel_id, "model_id": channel.models[0].model_id,
                    "definition_fingerprint": "a" * 64}

        for row in supported:
            channel = channels[row.channel_id]
            selected_route = route(channel)
            assert channel.options["verified_context"][selected_route["model_id"]] == {
                "window_tokens": 1_048_576, "max_output_tokens": 393_216, "source": "official_deepseek_model_spec"}
            limits = context_limits(channel=channel, route=selected_route)
            assert (limits.route_window_tokens, limits.window_tokens, limits.source) == (
                1_048_576, 512_000, "official_deepseek_model_spec")
            assert limits.conversation_window_tokens == 512_000 and limits.channel_window_tokens == 1_048_576
            assert limits.input_limit_tokens == 478_208
            assert limits.output_reserve_tokens == 8_192
            assert limits.image_reserve_tokens is None
            assert context_limits(20_480, channel=channel, route=selected_route).input_limit_tokens == 16_896
            assert context_limits(channel=channel, route={**selected_route, "definition_fingerprint": "unbound"}).window_tokens is None

        for row in not_supported:
            channel = channels[row.channel_id]
            assert "verified_context" not in channel.options and not channel.interactive_context_profiles
            limits = context_limits(channel=channel, route=route(channel))
            assert (limits.window_tokens, limits.source, limits.input_limit_tokens) == (None, "unknown", 483_840)
            assert limits.conversation_window_tokens == 512_000 and limits.channel_window_tokens is None

        # The shipped tools used to exceed the unknown-route fallback even
        # without history. No physical proof is invented to admit them now.
        messages, parameters = _shipped_workbench_prompt()
        proxy = channels["proxy"]
        unknown = context_limits(channel=proxy, route=route(proxy))
        estimate = estimate_context(messages, parameters, limits=unknown)
        assert 16_896 < estimate.input_tokens <= unknown.input_limit_tokens
        assert estimate.source == "compatibility_estimate"
        legacy = channels["deepseek"]
        verified = context_limits(channel=legacy, route=route(legacy))
        assert estimate_context(messages, parameters, limits=verified).admission_tokens <= verified.input_limit_tokens
        without_proof = legacy.model_copy(update={"options": {k: v for k, v in legacy.options.items() if k != "verified_context"}})
        fallback = context_limits(channel=without_proof, route=route(without_proof))
        assert (fallback.window_tokens, fallback.input_limit_tokens) == (None, 483_840)
        assert saved.read_bytes() == original_bytes
        assert calls.empty() and checkpoint.checks.empty()
    finally:
        owner.close()
        gateway.stop()


def test_registered_model_window_survives_owner_apply_and_furnace_projection(tmp_path, monkeypatch):
    from core.llm_core.channel_registry import ChannelRegistry
    from core.yichen_llm_workbench.v2.agent_runtime.context import context_limits, estimate_context

    row = _row("configured", operations={Operation.CHAT})
    row.models.append(row.models[0].model_copy(update={"model_id": "second", "provider_model": "other-physical"}))
    owner, core, gateway, checkpoint, calls, _ = _setup(tmp_path, monkeypatch, [row])
    try:
        registry = ChannelRegistry(core.config_store)
        readback = registry.snapshot()
        registered = next(x["channel"] for x in readback["channels"] if x["channel"]["channel_id"] == row.channel_id)
        options = {
            "api_variant": "openai_chat_completions",
            "model_context_window_tokens": {"m": 64_000, "second": "128000", "unregistered": 128_000},
            "context_window_tokens": 96_000,
            "context_window": 80_000,
        }
        revision = readback["catalog_revision"]
        result = registry.apply({"expected_revision": revision, "mutation": {
            "mutation_kind": "put_channel", "channel": {**registered, "options": options},
        }})
        assert result["catalog"]["receipt"]["catalog_revision"] == revision + 1
        assert result["catalog"]["receipt"]["credential_generation"] == 1
        stored = core.config_store.load_registered_channels()
        assert next(x.options for x in stored.channels if x.channel_id == row.channel_id) == options
        saved = core.config_store.channels_path
        persisted_bytes = saved.read_bytes()
        catalog = SharedWorkbenchProviderCatalog(tmp_path / "unused", furnace=_Relay(owner, checkpoint).transport)
        catalog.publish(catalog.capture())
        channel = catalog.channel_for_dispatch(row.channel_id)
        assert channel.options["model_context_window_tokens"] == {"m": 64_000}
        assert "model_context_window_tokens" not in catalog.snapshot().model_dump_json()
        assert "verified_context" not in channel.options
        for model_id, expected in (("m", 64_000), ("second", 80_000)):
            limits = context_limits(channel=channel, route={"channel_id": row.channel_id,
                "model_id": model_id, "definition_fingerprint": "a" * 64})
            assert (limits.window_tokens, limits.route_window_tokens, limits.source) == (
                expected, None, "configured_context_window")
            assert (limits.conversation_window_tokens, limits.channel_window_tokens) == (512_000, expected)
            assert limits.output_reserve_tokens == 2_560
            assert limits.input_limit_tokens == expected - 2_560 - expected // 20
            assert estimate_context(*_shipped_workbench_prompt(), limits=limits).source == "compatibility_estimate"
        assert saved.read_bytes() == persisted_bytes
        assert calls.empty() and checkpoint.checks.empty()
    finally:
        owner.close()
        gateway.stop()


def test_astra_window_uses_an_exact_openai_chat_route_without_inventing_media_reserves(tmp_path, monkeypatch):
    from core.beichen_hub.furnace_private import _verified_context
    from core.yichen_llm_workbench.v2.agent_runtime.context import context_limits

    official = "https://api.openai.com/v1"
    cases = (
        ("astra-chat", official, "gpt-6-astra", "astra-logical", "openai_chat_completions", True),
        ("astra-responses", official, "gpt-6-astra", "astra-logical", "responses", True),
        ("proxy", "https://openai-proxy.example/v1", "gpt-6-astra", "astra-logical", "openai_chat_completions", False),
        ("logical-name-only", official, "another-model", "gpt-6-astra", "responses", False),
        ("unverified-alias", official, "gpt-6-astra-latest", "astra-logical", "responses", False),
    )
    channels = []
    for channel_id, endpoint, physical, logical, variant, _ in cases:
        row = _row(channel_id, model=logical, endpoint=endpoint, operations={Operation.CHAT})
        row.models[0].provider_model = physical
        channels.append(row.model_copy(update={"provider_id": "openai", "options": {"api_variant": variant}}))
    reference = channels[0]
    for override in ({"auth_kind": "none"}, {"channel_role": "vision"}, {"provider_id": "custom"},
            {"headers": {":authority": "someone.example"}}, {"headers": {" hOsT ": "someone.example"}},
            {"headers": {"aUtHoRiZaTiOn": "fixture"}}, {"base_url": "https://api.openai.com.example/v1"}):
        assert _verified_context(reference.model_copy(update=override), reference.models[0]) is None
    owner, _, gateway, checkpoint, calls, _ = _setup(tmp_path, monkeypatch, channels)
    try:
        catalog = SharedWorkbenchProviderCatalog(tmp_path / "unused", furnace=_Relay(owner, checkpoint).transport)
        catalog.publish(catalog.capture())
        assert "official_openai_model_spec" not in catalog.snapshot().model_dump_json()
        for channel_id, _, _, logical, _, trusted in cases:
            channel = catalog.channel_for_dispatch(channel_id)
            limits = context_limits(channel=channel, route={"channel_id": channel_id, "model_id": logical,
                                                             "definition_fingerprint": "a" * 64})
            if trusted:
                assert (limits.window_tokens, limits.route_window_tokens, limits.source) == (
                    512_000, 1_050_000, "official_openai_model_spec")
                assert limits.input_limit_tokens == 483_840 and limits.output_reserve_tokens == 2_560
                assert limits.image_reserve_tokens is None and limits.pdf_page_reserve_tokens is None
            else:
                assert limits.window_tokens is None and limits.source == "unknown"
                assert limits.input_limit_tokens == 483_840 and limits.channel_window_tokens is None
        assert calls.empty()
    finally:
        owner.close()
        gateway.stop()


def test_deepseek_interactive_does_not_stream_a_model_without_streaming_capability(tmp_path, monkeypatch):
    from core.llm_core.remote_call.http_transport import HttpTransport

    row = _row("a", endpoint="https://api.deepseek.com", operations={Operation.CHAT})
    model = row.models[0].model_copy(update={"provider_model": "deepseek-flash", "capabilities": {"tool_calling"}})
    channel = row.model_copy(update={"provider_id": "deepseek", "adapter": "deepseek", "models": [model,
        model.model_copy(update={"model_id": "streaming", "capabilities": {"tool_calling", "streaming"}})]})
    sent = []

    def request_json(_transport, method, path, *, json_body, timeout_seconds):
        assert (method, path) == ("POST", "/chat/completions")
        sent.append(json_body)
        return {"id": "reply", "choices": [{"message": {"content": "OK"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 9, "completion_tokens": 1, "total_tokens": 10}}

    monkeypatch.setattr(HttpTransport, "request_json", request_json)
    owner, core, gateway, checkpoint, calls, release = _setup(tmp_path, monkeypatch, [channel], stub=False)
    try:
        relay, selected, cache, _ = _ready((owner, core, checkpoint, calls, release), tmp_path)
        assert selected.options["interactive_stream"] is True
        _, tools = InteractiveCodec((create_data_chart_descriptor(checked_at_unix_ms=1),),
                                   native=True, responses=False, structured=False).start()

        def observe(_kind, _value):
            pass

        observe.interactive = InteractiveWireOptions(output_limit=32, expose_items=True, compact=False)
        snapshot = relay.transport.bind(kind="interactive", scope_id="accepted-turn", parent_id="conversation",
            catalog_generation=1, furnace_generation=3, routes=[("a", "m", Operation.CHAT)])
        invocation = _execute(relay, selected, cache, snapshot, Operation.CHAT,
            {"messages": [{"role": "user", "content": "Reply OK"}], INTERNAL_NATIVE_TOOL_STATE_KEY: True}, observer=observe)
        invocation.request.parameters.update(tools)
        result = invocation.execute(None, None)
        assert len(sent) == 1 and sent[0]["stream"] is False and sent[0]["tools"]
        assert result["data"]["text"] == "OK" and result["usage"]["total_tokens"] == 10
    finally:
        owner.close()
        gateway.stop()


@pytest.mark.parametrize("mode", ["unary", "stream", "coding-stream"])
def test_private_interactive_context_rejection_is_not_a_generic_or_task_failure(tmp_path, monkeypatch, mode):
    from core.llm_core.contracts import VOLCENGINE_CODING_OPENAI_BASE_URL

    from .test_furnace_private import _mock_openai_wire

    replies = (
        (400, {"code": "context_length_exceeded", "message": "the owner's private provider diagnostic"}),
        (401, {"code": "context_length_exceeded"}),
        (429, {"code": "context_length_exceeded"}),
        (413, {"message": "Request entity too large."}),
        (400, {"param": "max_tokens", "message": "max_tokens exceeds our output limit for this context window"}),
        (400, {"message": "max_output_tokens exceeds the limit for this context window"}),
        (400, {"message": "Input tokens per minute quota exceeded."}),
        (400, {"param": "max_output_tokens", "code": "context_length_exceeded"}),
        (400, {"type": "insufficient_quota", "code": "context_length_exceeded"}),
        (422, {"message": "The input token count exceeds the limit."}),
        (400, {"code": "context_length_exceeded"}),
    )
    sent = []

    class Body(httpx.SyncByteStream, httpx.AsyncByteStream):
        def __init__(self, error):
            self.content = json.dumps({"error": error}).encode()

        def __iter__(self):
            yield self.content[:13]
            yield self.content[13:]

        async def __aiter__(self):
            for part in self:
                yield part

    def wire(request):
        index = len(sent)
        sent.append(json.loads(request.content))
        status, body = replies[index]
        return httpx.Response(status, headers={"content-type": "application/json"}, stream=Body(body))

    _mock_openai_wire(monkeypatch, wire)
    stream = mode != "unary"
    coding = mode == "coding-stream"
    row = _row("a", endpoint=VOLCENGINE_CODING_OPENAI_BASE_URL if coding else "https://api.openai.com/v1",
               operations={Operation.CHAT})
    adapter_id = "volcengine" if coding else "openai"
    row = row.model_copy(update={"provider_id": adapter_id, "adapter": adapter_id,
        "options": {"workbench_interactive_chat_sse": True} if coding else {"api_variant": "openai_chat_completions"}})
    if coding:
        row.models[0].provider_model = "ark-code-latest"
    row.models[0].capabilities = {"streaming"} if stream else set()
    owner, core, gateway, checkpoint, calls, release = _setup(tmp_path, monkeypatch, [row], stub=False)
    try:
        relay, channel, cache, _ = _ready((owner, core, checkpoint, calls, release), tmp_path)
        routes = [("a", "m", Operation.CHAT)]
        provider_limit = "llm.provider_context_length_unsupported"
        generic = "llm.provider_response_failed"
        cases = [(True, code) for code in (provider_limit, *[generic] * 8, provider_limit)]
        cases.append((False, generic))

        for index, (interactive, code) in enumerate(cases):
            snapshot = relay.transport.bind(kind="interactive" if interactive else "task", scope_id=f"request-{index}",
                parent_id="conversation" if interactive else None, catalog_generation=1, furnace_generation=3, routes=routes)

            def observe(*_):
                pass

            if interactive:
                observe.interactive = InteractiveWireOptions(output_limit=32, expose_items=False, compact=False)
            run = _execute(relay, channel, cache, snapshot, Operation.CHAT,
                {"messages": [{"role": "user", "content": "synthetic"}]}, observer=observe)
            with pytest.raises(ProviderExecutionError) as caught:
                run.execute(None, None)
            assert caught.value.code == code and "private provider" not in str(caught.value)
            assert run.physical_started and len(sent) == index + 1  # No hidden retry.
        assert [body.get("stream", False) for body in sent] == [stream] * (len(replies) - 1) + [False]
    finally:
        owner.close()
        gateway.stop()


def _shipped_workbench_prompt():
    from core.conversation_framework.engineering_tools import create_engineering_tool_bundle
    from core.conversation_framework.schedule_tools import create_workbench_control_bundle
    from core.conversation_framework.sequence_edits import create_sequence_edit_bundle
    from core.yichen_llm_workbench.v2.browser_service_transport import (
        conversation_browser_descriptor, is_conversation_browser_capture,
    )
    from core.yichen_llm_workbench.v2.managed_package_declarations import browser_service_managed_package_declaration
    from core.yichen_llm_workbench.v2.sequence_external_transport import _declaration
    from core.yichen_llm_workbench.v2.tools.package_adapter import ToolPackageDescriptorAdapter

    def no_effect(*args, **kwargs):
        raise AssertionError("context planning cannot execute a tool")

    browser = browser_service_managed_package_declaration(Path(__file__).resolve().parents[2])
    browser_tools = ToolPackageDescriptorAdapter().adapt(browser.manifest, browser.binding.descriptor_binding())
    descriptors = (
        *(item for item in browser_tools if conversation_browser_descriptor(item)
          and not is_conversation_browser_capture(item.descriptor_ref)),
        *create_engineering_tool_bundle(checked_at_unix_ms=0, execute_effect=no_effect, allow_process=True).descriptors,
        *_declaration()[2].values(),
        *create_sequence_edit_bundle(checked_at_unix_ms=0, execute=no_effect).descriptors,
        *create_workbench_control_bundle(checked_at_unix_ms=0, execute=no_effect).descriptors,
    )
    codec = InteractiveCodec(descriptors, native=True, responses=False, structured=False)
    system, parameters = codec.start()
    assert len(parameters["tools"]) == len(descriptors)
    return [{"role": "system", "content": system}, {"role": "user", "content": "Reply with a single word."}], parameters


def test_coding_alias_and_proxy_plan_with_the_product_window_without_required_configuration(tmp_path, monkeypatch):
    from core.llm_core.contracts import VOLCENGINE_CODING_OPENAI_BASE_URL
    from core.yichen_llm_workbench.v2.agent_runtime.context import VerifiedContext, context_limits, estimate_context

    def coding(channel_id, url):
        row = _row(channel_id, endpoint=url, operations={Operation.CHAT})
        model = row.models[0].model_copy(update={"provider_model": "ark-code-latest"})
        return row.model_copy(update={"provider_id": "volcengine", "adapter": "volcengine",
            "models": [model, model.model_copy(update={"model_id": "another", "provider_model": "custom-model"})],
            "options": {"interactive_context_profiles": {"m": "volcengine_coding_chat.v1"}}})

    real = coding("volcengine", VOLCENGINE_CODING_OPENAI_BASE_URL)
    same_api_other_product = coding("other-product", "https://ark.cn-beijing.volces.com/api/v3")
    proxy = coding("proxy", "https://proxy.example/api/coding/v3")
    owner, _, gateway, checkpoint, calls, _ = _setup(tmp_path, monkeypatch, [real, same_api_other_product, proxy])
    try:
        catalog = SharedWorkbenchProviderCatalog(tmp_path / "unused", furnace=_Relay(owner, checkpoint).transport)
        catalog.publish(catalog.capture())
        channels = {channel.channel_id: channel for channel in catalog.physical_channels()}
        selected = channels["volcengine"]
        assert "interactive_context_profiles" not in catalog.snapshot().model_dump_json()
        assert "interactive_context_profiles" not in selected.model_dump()

        def route(channel, model_id="m"):
            return {"channel_id": channel.channel_id, "model_id": model_id, "definition_fingerprint": "a" * 64}

        limits = context_limits(channel=selected, route=route(selected))
        assert (limits.window_tokens, limits.route_window_tokens, limits.source) == (None, None, "unknown")
        assert (limits.input_limit_tokens, limits.output_reserve_tokens) == (483_840, 2560)
        assert limits.planning_window_tokens == 512_000 and limits.channel_window_tokens is None
        assert context_limits(20_480, channel=selected, route=route(selected)).input_limit_tokens == 16_896
        assert context_limits(channel=selected, route=route(selected),
            verified=VerifiedContext("a" * 64, 8192, 1024, "fixture")).window_tokens == 8192
        for candidate, lookup in [(real, route(real)),
                                  (selected, {**route(selected), "definition_fingerprint": "unbound"})]:
            assert context_limits(channel=candidate, route=lookup).input_limit_tokens == 16_896
        for candidate, lookup in [(selected, route(selected, "another")),
                                  *((channels[key], route(channels[key])) for key in ("other-product", "proxy"))]:
            assert context_limits(channel=candidate, route=lookup).input_limit_tokens == 483_840

        messages, parameters = _shipped_workbench_prompt()
        estimated = estimate_context(messages, parameters, limits=limits)
        assert estimated.input_tokens == estimated.admission_tokens
        assert 16_896 < estimated.admission_tokens <= limits.input_limit_tokens
        oversized = [messages[0], {"role": "user", "content": "x" * 1_500_000}]
        assert estimate_context(oversized, parameters, limits=limits).admission_tokens > limits.input_limit_tokens
        assert calls.empty() and checkpoint.checks.empty()
    finally:
        owner.close()
        gateway.stop()


def test_native_browser_root_refs_survive_original_furnace_model_staging(system, tmp_path):
    from jsonschema import Draft202012Validator
    from core.yichen_llm_workbench.v2.browser_service_transport import conversation_browser_descriptor
    from core.yichen_llm_workbench.v2.contracts import _thaw_json_containers
    from core.yichen_llm_workbench.v2.managed_package_declarations import browser_service_managed_package_declaration
    from core.yichen_llm_workbench.v2.tools.package_adapter import ToolPackageDescriptorAdapter

    browser = browser_service_managed_package_declaration(Path(__file__).resolve().parents[2])
    descriptors = [item for item in ToolPackageDescriptorAdapter().adapt(browser.manifest, browser.binding.descriptor_binding())
                   if conversation_browser_descriptor(item)]
    codec = InteractiveCodec(descriptors, native=True, responses=False, structured=False)
    instruction, parameters = codec.start()
    ref_roots = 0
    for item in parameters["tools"]:
        function = item["function"]
        descriptor = codec.tools[function["name"]]
        source = _thaw_json_containers(descriptor.input_schema)
        if descriptor.origin.package_handler_ref == "browser_service.acquire":
            assert "managed_recipe" in source["properties"]["intent"]["enum"]
            source["properties"]["intent"]["enum"] = ["structured_reading", "visual_verification"]
        assert function["parameters"] == {"type": "object", **source}
        if "$ref" in source and "type" not in source:
            ref_roots += 1
            assert not Draft202012Validator(function["parameters"]).is_valid({})
    assert ref_roots > 0
    relay, channel, cache, calls = _ready(system, tmp_path)
    snapshot = relay.transport.bind(kind="interactive", scope_id="browser-declaration", parent_id="conversation",
        catalog_generation=1, furnace_generation=3, routes=[("a", "m", Operation.CHAT)])
    invocation = _execute(relay, channel, cache, snapshot, Operation.CHAT, {INTERNAL_NATIVE_TOOL_STATE_KEY: True,
        "messages": [{"role": "system", "content": instruction}, {"role": "user", "content": "hello"}]})
    invocation.request.parameters.update(parameters)
    assert invocation.execute(None, None)["data"]["text"] == "hello"
    [submit] = [body for action, body in relay.requests if action == "submit"]
    assert len(submit["tools"]) == len(descriptors)
    assert calls.qsize() == 1


def test_original_owner_all_operations_and_verified_assets(system, tmp_path):
    relay, channel, cache, calls = _ready(system, tmp_path)
    snapshot = relay.transport.bind(kind="task", scope_id="eight", catalog_generation=1, furnace_generation=3,
        routes=[("a", "m", operation) for operation in Operation])
    material = ManagedProviderInputMaterializer(cache).materialize_voice_copy(execution_id="audio", wav=_WAV)
    message = {"messages": [{"role": "user", "content": "answer"}]}
    cases = {Operation.CHAT: message, Operation.IMAGE_UNDERSTANDING: message,
             Operation.EMBEDDING: {"texts": ["doc"]}, Operation.RERANK: {"query": "q", "documents": ["a"]},
             Operation.IMAGE_GENERATION: {"prompt": "image"}, Operation.VIDEO_GENERATION: {"prompt": "video"},
             Operation.SPEECH_TO_TEXT: material.extend_input({"asset_id": material.asset_ids[0]}),
             Operation.TEXT_TO_SPEECH: {"text": "speak"}}
    for op, source in cases.items():
        record = _execute(relay, channel, cache, snapshot, op, source)
        result = record.execute(None, None)
        assert record.physical_done and record.physical_started and calls.get(timeout=1)[1] == op.value
        for item in result.get("_resolved_artifacts", []):
            assert Path(item["sandbox_path"]).is_relative_to(cache.output_root)
            assert "owner-only-output" not in item["sandbox_path"]
    assert [op for op, _ in relay.requests].count("ack") == 8
    assert relay.transport.release(snapshot)


def test_both_ocr_harnesses_use_one_furnace_queue(tmp_path, monkeypatch):
    from base64 import b64encode
    from dataclasses import replace
    from types import SimpleNamespace
    from core.beichen_hub.capabilities.ocr import AttachmentOcrCapabilityProvider, OCR_TOOL_ID
    from core.beichen_hub.contracts import (
        AttachmentContentPart, AttachmentLocator, AttachmentReference, CapabilityExposureMode,
        ProtocolInterfaceKind, ProtocolInterfaceRef, ProtocolNode, ProtocolNodeType,
    )
    from core.beichen_hub.sequence_protocol import (
        CapabilityExecutorNodePort, ProtocolNodeDispatchRequest, ProtocolNodeDispatchStatus,
    )
    from core.llm_core.ocr.furnace import FurnaceOcrOwner
    from core.llm_core.ocr.registry import (
        PP_OCR_MODEL_ID, WorkbenchOcrRegistry, builtin_ocr_channel_id, default_ocr_execution_policy, unavailable_ocr_catalog,
    )
    from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
    from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
    from core.yichen_llm_workbench.v2.tools.ocr_adapter import (
        ManagedOcrProductionOwner, OCR_EXECUTION_AUTHORITY_REF, PP_OCR_DESCRIPTOR_REF,
    )
    from tests.yichen_llm_workbench.v2.test_ocr_tool_adapter import _probe, _Registry, _request_and_context
    from .test_capability_executor import setup_executor
    from .test_sequence_protocol_dispatcher import _protocol

    registry = WorkbenchOcrRegistry(tmp_path, credential_root=tmp_path / "furnace-credentials")
    fixture = _Registry(_probe())
    catalog = unavailable_ocr_catalog("llm.workbench.ocr.gpu_disabled")
    for index, model in enumerate(catalog["models"]):
        if model["model_id"] == PP_OCR_MODEL_ID:
            catalog["models"][index] = _probe().model_copy(update={
                "checked_at_unix_ms": catalog["checked_at_unix_ms"],
            }).model_dump(mode="json")
    live_catalog = catalog
    monkeypatch.setattr(registry, "catalog", lambda **_: live_catalog)
    seen = []

    def run(payload, **options):
        path = Path(payload["input_path"])
        assert path != input_path and path.parent != input_path.parent
        assert options["attempt_fence_sha256"]
        seen.append(path)
        return fixture.execute(payload, **options)

    monkeypatch.setattr(registry, "execute", run)
    ocr_owner = FurnaceOcrOwner(registry)
    events = []
    owner, core, gateway, checkpoint, _calls, _release = _setup(
        tmp_path, monkeypatch, [_row("a")], ocr_owner=ocr_owner, process_observer=events.append,
    )
    input_path = (tmp_path / "source.no-extension").resolve()
    input_path.write_bytes(b"fixture-image")
    policy = default_ocr_execution_policy(PP_OCR_MODEL_ID)
    client = manager = tools = None
    try:
        registration = AttachmentOcrCapabilityProvider(core, gateway).load()
        _, tools, _, native_catalog, context = setup_executor(tmp_path / "native", registration)
        [definition] = [row for row in native_catalog.capabilities if row.capability_id == OCR_TOOL_ID]
        assert definition.exposure_mode is CapabilityExposureMode.PROTOCOL_ONLY
        image = AttachmentReference(
            media_type="image", mime_type="image/png", size_bytes=len(b"fixture-image"),
            locators=[AttachmentLocator(kind="base64", value=b64encode(b"fixture-image").decode("ascii"))],
        )
        event = context.root_event.model_copy(update={"payload": context.root_event.payload.model_copy(update={
            "content": [AttachmentContentPart(attachment=image)],
        })})
        context = replace(context, current_execution_id="exec_" + "9" * 32, root_event=event, trigger_event=event)
        node = ProtocolNode(node_id="ocr", node_type=ProtocolNodeType.TOOL, title="OCR",
                            interface_ref=ProtocolInterfaceRef(kind=ProtocolInterfaceKind.TOOL, ref_id=OCR_TOOL_ID))
        def sequence_call(attachment_id, pin):
            port = CapabilityExecutorNodePort(executor=tools, context_factory=lambda row: row.owner_context,
                                               argument_resolver=lambda _: {"attachment_id": attachment_id})
            return port.dispatch(ProtocolNodeDispatchRequest(protocol=_protocol(node), node=node, context={},
                                                            protocol_invocation_id=pin, owner_context=context))
        denied = sequence_call("att_" + "0" * 32, "missing-ocr")
        assert denied.status == ProtocolNodeDispatchStatus.FAILED and not seen
        result = sequence_call(image.attachment_id, "native-ocr")
        assert result.status == ProtocolNodeDispatchStatus.COMPLETED, result
        assert result.output["pages"][0]["text"] == "fixture"
        assert len(seen) == 1 and not seen[0].exists()

        relay = _Relay(owner, checkpoint)
        roots = WorkbenchRoots(data_root=tmp_path / "workbench", resource_root=tmp_path / "workbench-bin",
                              _channel_cache=SimpleNamespace(providers=SimpleNamespace(furnace=relay.transport)))
        assert [row["model_id"] for row in ocr_owner.catalog()["models"]].count(PP_OCR_MODEL_ID) == 1
        assert all(model["operations"] != ["ocr"] for channel in relay.transport.catalog()["channels"]
                   for model in channel["models"])
        with pytest.raises(FurnaceTransportError, match="invalid_request"):
            relay.transport.bind(kind="task", scope_id="wrong-kind", catalog_generation=1,
                                 furnace_generation=3, routes=[(builtin_ocr_channel_id(PP_OCR_MODEL_ID), PP_OCR_MODEL_ID, "ocr")])
        live_catalog = unavailable_ocr_catalog("llm.workbench.ocr.model_preparing")
        wire_count = len(relay.requests)
        client = ManagedOcrProductionOwner.prepare(
            roots=roots, credential_root=roots.data_root / "must-not-exist",
            pp_policy=policy, checked_at_unix_ms=10,
        )
        client.open()
        assert len(relay.requests) == wire_count and client.components.pp_asset_snapshot is None
        backend = client.components.backends[PP_OCR_DESCRIPTOR_REF]
        descriptor = next(item for item in client.components.descriptors if item.descriptor_ref == PP_OCR_DESCRIPTOR_REF)
        authority = client.components.backend_identity_authorities[OCR_EXECUTION_AUTHORITY_REF]
        assert authority.verify_backend_identity(descriptor=descriptor, backend=backend)
        assert descriptor.origin.managed_asset_refs == (f"furnace-ocr-model:{PP_OCR_MODEL_ID}",)
        request, cold_context, cold_materializer = _request_and_context(tmp_path, attempt_ref="attempt-ocr-cold")
        cold = backend.execute(request, context=cold_context)
        assert cold.payload["failure_code"] == "llm.workbench.ocr.model_preparing"
        assert cold.payload["asset_snapshot_sha256"] is None and not cold.executed and not cold_materializer.exited
        assert len(seen) == 1 and not any(action in {"asset", "submit"} for action, _ in relay.requests[wire_count:])
        live_catalog = catalog
        manager = WorkbenchOcrTaskManager(roots.data_root / "ocr_state", client.registry, owns_registry=False,
                                         frozen_registry=True)
        manager.start()
        task = manager.start_task({
            "request_id": "test-physical-owner", "model_id": PP_OCR_MODEL_ID,
            "input_path": str(input_path), "source_sha256": hashlib.sha256(b"fixture-image").hexdigest(),
        })
        task_ref = {"task_id": task["task_id"]}
        until = monotonic() + 5
        while monotonic() < until and manager.status(task_ref)["state"] in {"queued", "running"}:
            Event().wait(0.02)
        status = manager.status(task_ref)
        assert status["state"] == "succeeded", (status, relay.errors, len(seen))
        assert manager.result(task_ref)["pages"][0]["text"] == "fixture"

        request, context, materializer = _request_and_context(tmp_path)
        warm = backend.execute(request, context=context)
        assert warm.payload["ocr_result"]["pages"][0]["text"] == "fixture"
        assert len(warm.payload["asset_snapshot_sha256"]) == 64 and warm.executed
        assert materializer.exited and not (roots.data_root / "must-not-exist").exists()

        submits = [wire for action, wire in relay.requests if action == "submit"]
        assert len(submits) == 2 and len(seen) == 3
        assert all(wire["operation"] == "ocr" and "input_path" not in wire["input"]["ocr_request"] for wire in submits)
        assert all(wire["binding"]["scope"]["kind"] == "ocr" for wire in submits)
        assert sum(row["stage"] == "task.channel_queued" and row.get("operation") == "ocr" for row in events) == 3
        assert [action for action, _ in relay.requests].count("ack") == 2
    finally:
        if manager is not None:
            manager.stop()
        if client is not None:
            client.stop()
        if tools is not None:
            tools.stop()
        owner.close()
        gateway.stop()
        ocr_owner.stop()


def test_ack_loss_reads_original_and_large_escaped_input_uses_chunks(system, tmp_path):
    relay, channel, cache, calls = _ready(system, tmp_path)
    relay.lost.update(("bind", "submit", "ack"))
    snapshot = relay.transport.bind(kind="task", scope_id="one-original", catalog_generation=1, furnace_generation=3,
        routes=[("a", "m", Operation.CHAT)])
    data = "\U0001f642" * 175000  # 700k UTF-8; 2.1M when framed as ASCII JSON.
    record = _execute(relay, channel, cache, snapshot, Operation.CHAT,
        {"messages": [{"role": "user", "content": data}]})
    result = record.execute(None, None)
    assert result["data"]["text"] == data
    assert calls.qsize() == 1
    assert [op for op, _ in relay.requests].count("bind") == 2
    assert [op for op, _ in relay.requests].count("submit") == 1
    [submit] = [body for action, body in relay.requests if action == "submit"]
    assert "request_asset_id" in submit and "input" not in submit
    assert [op for op, _ in relay.requests].count("ack") == 2


def test_terminal_proof_mismatch_is_unknown_even_after_physical_exit(system, tmp_path):
    relay, channel, cache, calls = _ready(system, tmp_path)
    relay.bad_receipt = True
    snapshot = relay.transport.bind(kind="task", scope_id="bad-receipt", catalog_generation=1, furnace_generation=3,
        routes=[("a", "m", Operation.CHAT)])
    record = _execute(relay, channel, cache, snapshot, Operation.CHAT,
        {"messages": [{"role": "user", "content": "answer"}]})
    with pytest.raises(ProviderExecutionError) as failure:
        record.execute(None, None)
    assert failure.value.code == "llm.provider_result_unknown"
    assert record.physical_done and record.effect == "unknown" and calls.qsize() == 1
    assert not any(op == "ack" for op, _ in relay.requests)


def test_busy_release_retains_only_the_exact_requester_pin_for_retry(system, tmp_path):
    relay, _, _, calls = _ready(system, tmp_path)
    snapshot = relay.transport.bind(kind="task", scope_id="busy-release", catalog_generation=1, furnace_generation=3,
        routes=[("a", "m", Operation.CHAT)])
    try:
        relay.busy.add("release")
        assert not relay.transport.release(snapshot)
        assert relay.released.wait(2)
        first, second = [body for operation, body in relay.requests if operation == "release"]
        assert first == second and first["snapshot_id"] == snapshot.snapshot_id
        assert calls.empty() and not any(op in {"ack", "submit"} for op, _ in relay.requests)
    finally:
        relay.transport.close_delivery()


def test_review_deadline_has_an_exact_client_type_and_is_private_to_approval():
    class NoGateway:
        def request(self, **_):
            pytest.fail("invalid review binding reached the native gateway")

    transport = FurnaceTransport(NoGateway())
    scope_id = "a" * 32
    proof = {"approval_id": scope_id, "action_sha256": "b" * 64, "permission_revision": "c" * 64}

    def reject(kind, **review):
        with pytest.raises(FurnaceTransportError, match="furnace.request_invalid"):
            transport.bind(kind=kind, scope_id=scope_id, catalog_generation=1, furnace_generation=3,
                           routes=[("a", "m", Operation.CHAT)], **review)

    for invalid in (None, 0, -1, True, 1.0, "1", 1 << 63):
        reject("approval", review_proof=proof, review_deadline_ns=invalid)
    reject("approval", review_deadline_ns=1)
    for kind in ("task", "interactive", "ocr"):
        reject(kind, review_deadline_ns=1)
        reject(kind, review_proof=proof)


@pytest.mark.parametrize("kind", ["task", "approval"])
def test_lost_bind_replies_reclaim_original_scope_without_model_admission(system, tmp_path, kind):
    relay, _, _, calls = _ready(system, tmp_path)
    relay.drop_bind_replies = 2
    scope_id, review = "lost-original-bind", {}
    if kind == "approval":
        scope_id = "d" * 32
        review = {"review_proof": {"approval_id": scope_id, "action_sha256": "e" * 64, "permission_revision": "f" * 64},
                  "review_deadline_ns": monotonic_ns() + 10_000_000_000}
    try:
        with pytest.raises(FurnaceTransportError, match="sidecar.host_request_timed_out"):
            relay.transport.bind(kind=kind, scope_id=scope_id, catalog_generation=1, furnace_generation=3,
                                 routes=[("a", "m", Operation.CHAT)], **review)
        assert relay.released.wait(2)
        first, second = [wire for action, wire in relay.requests if action == "bind"]
        assert first == second
        assert {key: first[key] for key in ("review_proof", "review_deadline_ns") if key in first} == review
        [retired] = [wire for action, wire in relay.requests if action == "release"]
        [receipt] = relay.release_receipts
        with relay.owner._condition:
            original = relay.owner._snapshots.get(receipt["snapshot_id"])
            assert original is None or original.released
        assert retired["binding"] == first["binding"] and calls.empty()
        assert retired["abandoned_bind"] == {key: value for key, value in first.items() if key not in {"version", "binding"}}
        assert not any(operation in {"submit", "ack"} for operation, _ in relay.requests)
    finally:
        relay.transport.close_delivery()


@pytest.mark.parametrize("admitted", [True, False], ids=["admitted", "never-admitted"])
def test_lost_bind_cleanup_survives_same_generation_outage_and_preserves_capacity(system, tmp_path, monkeypatch, admitted):
    relay, _, _, calls = _ready(system, tmp_path)
    monkeypatch.setattr("core.beichen_hub.furnace_private._MAX_SNAPSHOTS", 1)
    monkeypatch.setattr("core.yichen_llm_workbench.v2.furnace_client._MAX_DELIVERY_BINDINGS", 1)
    restored, probed_during_outage = Event(), Event()
    seen_binds, cleanup = [], []
    actual_request = relay.request
    offset = 0

    def request(**frame):
        payload = frame["payload"]
        if payload["scope"]["id"] == "unreceived":
            if frame["operation"] == "host.furnace.bind":
                seen_binds.append(payload)
                if len(seen_binds) == 1 and not admitted:
                    raise SidecarHostGatewayError("sidecar.host_request_timed_out")
                if len(seen_binds) == 2:
                    store = system[1].config_store
                    current = next(row for row in store.load_registered_channels().channels if row.channel_id == "a")
                    store.update_channel("a", current.model_copy(update={"api_key": "ordinary-fixture-rotation"}), expected_revision=1)
                    if admitted:
                        # A later refusal is not evidence about the first Bind.
                        raise SidecarHostGatewayError("furnace.catalog_changed")
            elif frame["operation"] == "host.furnace.release":
                cleanup.append(payload)
                if offset > 25:
                    probed_during_outage.set()
                if not restored.is_set():
                    raise SidecarHostGatewayError("furnace.authority_revoked")
        return actual_request(**frame)

    monkeypatch.setattr(relay, "request", request)
    monkeypatch.setattr(relay.transport, "_release_clock", lambda: monotonic() + offset)
    relay.drop_bind_replies = int(admitted)

    def bind(scope_id):
        return relay.transport.bind(kind="task", scope_id=scope_id, catalog_generation=1 if scope_id == "unreceived" else 2,
                                    furnace_generation=3,
                                    routes=[("a", "m", Operation.CHAT)])

    try:
        with pytest.raises(FurnaceTransportError, match="furnace.catalog_changed"):
            bind("unreceived")
        assert len(seen_binds) == 2
        with relay.transport._release_changed:
            worker = relay.transport._release_worker
            offset = 30
            relay.transport._release_changed.notify_all()
        assert worker is not None and probed_during_outage.wait(2)
        with relay.owner._condition:
            if admitted:
                [original] = relay.owner._snapshots.values()
                assert not original.attempts and not original.released
                original_id = original.id
            else:
                assert not relay.owner._snapshots
                original_id = None
        with pytest.raises(FurnaceTransportError, match="furnace.busy"):
            bind("no-untracked-admission")
        assert not any(wire["binding"]["scope"]["id"] == "no-untracked-admission" for _, wire in relay.requests)

        restored.set()
        worker.join(timeout=3)
        assert not worker.is_alive() and relay.released.is_set()
        assert len(seen_binds) == 2 and seen_binds[0] == seen_binds[1]
        assert len(cleanup) >= 2 and all(body == cleanup[0] for body in cleanup)
        assert cleanup[0]["furnace_generation"] == 3 and cleanup[0]["abandoned_bind"]["catalog_generation"] == 1
        with relay.owner._condition:
            assert not relay.owner._snapshots
        assert relay.release_receipts == [{"released": True, "snapshot_id": original_id}]
        fresh = bind("new-original")
        assert fresh.generation == 3 and fresh.snapshot_id != original_id
        assert relay.transport.release(fresh)
        assert calls.empty() and not any(operation in {"submit", "ack"} for operation, _ in relay.requests)
    finally:
        relay.transport.close_delivery()


def test_deepseek_furnace_continuation_meters_closed_exchange_wire_bytes(tmp_path, monkeypatch):
    from core.llm_core.remote_call.http_transport import HttpTransport
    from core.llm_core.remote_call.providers.deepseek import adapter

    reasoning = 'FURNACE-ONLY-THOUGHT\n"\\' + "\u4e2d" * 4000
    sent, events = [], []

    def wire(request):
        assert request.url.host == "api.deepseek.com" and request.url.path == "/chat/completions"
        sent.append(request.content)
        first = len(sent) == 1
        delta = {"reasoning_content": reasoning, "tool_calls": [{"index": 0, "id": "call_meter",
                 "function": {"name": "look", "arguments": '{"x":2}'}}]} if first else {"content": "done"}
        frame = {"choices": [{"index": 0, "delta": delta, "finish_reason": "tool_calls" if first else "stop"}]}
        return httpx.Response(200, headers={"Content-Type": "text/event-stream"},
                              content=f"data: {json.dumps(frame)}\n\ndata: [DONE]\n\n")

    def observe(kind, value):
        events.append((kind, value))

    monkeypatch.setattr(adapter, "HttpTransport", lambda **kwargs: HttpTransport(
        **kwargs, transport=httpx.MockTransport(wire)))
    row = _row("a", endpoint="https://api.deepseek.com", operations={Operation.CHAT}).model_copy(update={
        "provider_id": "deepseek", "adapter": "deepseek"})
    owner, core, gateway, checkpoint, calls, release = _setup(tmp_path, monkeypatch, [row], stub=False)
    try:
        relay, selected, cache, _ = _ready((owner, core, checkpoint, calls, release), tmp_path)
        snapshot = relay.transport.bind(kind="interactive", scope_id="meter-turn", parent_id="conversation",
            catalog_generation=1, furnace_generation=3, routes=[("a", "m", Operation.CHAT)])
        observe.interactive = InteractiveWireOptions(output_limit=None, expose_items=False, compact=False)
        parameters = {"tools": [{"type": "function", "function": {"name": "look", "description": "Look up x",
                       "parameters": {"type": "object"}}}], "thinking": {"type": "enabled"}}
        user = {"role": "user", "content": "Use the look tool"}
        first = _execute(relay, selected, cache, snapshot, Operation.CHAT,
                         {"messages": [user], INTERNAL_NATIVE_TOOL_STATE_KEY: True}, observer=observe)
        first.request.parameters.update(parameters)
        result = first.execute(None, None)
        call = {"role": "assistant", "content": "", "tool_calls": result["data"]["tool_calls"]}
        tool = {"role": "tool", "tool_call_id": "call_meter", "content": "synthetic tool result"}
        closed = {"role": "user", "content": "closed exchange", PRIVATE_ITEM_ID: "exchange-meter",
                  PRIVATE_EXCHANGE: (call, tool)}
        opaque = observe.interactive.protocol_output
        runtime, turn = _furnace_context(snapshot, {"exchange-meter": opaque})
        sampled = runtime._prepare_provider_material(turn, [user, closed], enabled=True)
        observe.interactive.protocol_material = turn.provider_material
        replay = _execute(relay, selected, cache, snapshot, Operation.CHAT,
                          {"messages": sampled, INTERNAL_NATIVE_TOOL_STATE_KEY: True}, observer=observe)
        replay.request.parameters.update(parameters)
        following = replay.execute(None, None)

        payload = json.loads(sent[1])
        assert payload["messages"][1].pop("reasoning_content") == reasoning
        assert payload["messages"][2]["content"] == tool["content"]
        added = len(sent[1]) - _wire_size(payload)
        assert added > len(reasoning)
        assert opaque["furnace_continuation_meter"] == {opaque["furnace_continuation"]: added}
        assert sampled[1][PRIVATE_REASONING_COST] == added and sampled[2] == tool
        limits = ContextLimits(100_000, 90_000, 2048, 80_000, "fixture", 100_000, 15, route_window_tokens=100_000)
        before = estimate_context([user, call, tool], parameters, limits=limits)
        after = estimate_context(sampled, parameters, limits=limits)
        assert after.admission_tokens - before.admission_tokens == added
        downstream = json.dumps([result, following, events, relay.requests])
        assert all(value not in downstream for value in ("FURNACE-ONLY-THOUGHT", "reasoning_content", "continuation_meter"))
    finally:
        owner.close()
        gateway.stop()


@pytest.mark.parametrize("meter", [None, {}, {"not-opaque": 100}, {"b" * 32: True},
                                    {"b" * 32: 0}, {"b" * 32: 80_000, "c" * 32: 80_000}])
def test_missing_or_invalid_private_meter_does_not_discard_the_handle(meter):
    observer = SimpleNamespace(interactive=InteractiveWireOptions(output_limit=None, expose_items=False, compact=False))
    result = _result_data(Operation.CHAT, {"text": "visible", "continuation": "a" * 32, "continuation_meter": meter},
                          observer, SimpleNamespace(options={}))
    assert result == {"text": "visible"}
    assert observer.interactive.protocol_output == {"furnace_continuation": "a" * 32}


def test_responses_native_tool_decoder_and_opaque_replay(tmp_path, monkeypatch):
    from core.llm_core.remote_call.http_transport import HttpTransport
    from core.llm_core.remote_call.providers.openai import adapter

    def unexpected_http(_request):
        raise AssertionError("the fixture permits only its offline SSE")

    monkeypatch.setattr(adapter, "HttpTransport", lambda **kwargs: HttpTransport(
        **kwargs, transport=httpx.MockTransport(unexpected_http)))
    channel = _row("a", endpoint="https://api.openai.com/v1", operations={Operation.CHAT}).model_copy(update={
        "provider_id": "openai", "options": {"api_variant": "responses"}})
    owner, core, gateway, checkpoint, calls, release = _setup(tmp_path, monkeypatch, [channel], stub=False)
    try:
        relay, selected, cache, _ = _ready((owner, core, checkpoint, calls, release), tmp_path)
        codec = InteractiveCodec((create_data_chart_descriptor(checked_at_unix_ms=1),),
                                 native=True, responses=True, structured=False)
        _, tools = codec.start()
        name = tools["tools"][0]["function"]["name"]
        args = {"action": "read_guide", "chart_type": "reading"}
        output = [
            {"type": "reasoning", "id": "rs_1", "summary": [], "encrypted_content": "ONLY-AT-FURNACE"},
            {"type": "message", "id": "msg_1", "role": "assistant", "phase": "commentary",
             "content": [{"type": "output_text", "text": "checking", "annotations": []}]},
            {"type": "message", "id": "msg_2", "role": "assistant",
             "content": [{"type": "output_text", "text": "checking", "annotations": []}]},
            {"type": "message", "id": "msg_3", "role": "assistant", "phase": "final_answer",
             "content": [{"type": "output_text", "text": "checking", "annotations": []}]},
            {"type": "function_call", "id": "fc_1", "call_id": "call_1", "name": name, "arguments": json.dumps(args)},
        ]
        frames = [*({"type": "response.output_item.added", "output_index": i, "item": item}
                    for i, item in enumerate(output)),
                  {"type": "response.output_text.delta", "output_index": 1, "item_id": "msg_1", "delta": "checking"},
                  {"type": "response.output_item.done", "output_index": 1, "item": output[1]},
                  {"type": "response.output_item.done", "output_index": 3, "item": output[3]},
                  {"type": "response.function_call_arguments.delta", "output_index": 4, "item_id": "fc_1", "delta": '{"action":'},
                  {"type": "response.completed", "response": {"id": "resp_1", "status": "completed", "output": output,
                        "usage": {"input_tokens": 4, "output_tokens": 6, "total_tokens": 10,
                                  "output_tokens_details": {"reasoning_tokens": 2}}}}]
        body = "".join("data: " + json.dumps(frame) + "\n\n" for frame in frames).encode()
        sent, events = [], []

        @contextmanager
        def fake_wire(_transport, path, *, json_body, timeout_seconds):
            assert path == "/responses" and json_body["store"] is False and json_body["stream"] is True
            sent.append(json_body)
            yield [body], type("Observation", (), {"report": lambda _self, usage: None})()

        def observe(kind, value):
            events.append((kind, value))

        observe.interactive = InteractiveWireOptions(output_limit=None, expose_items=True, compact=False)
        monkeypatch.setattr(HttpTransport, "bounded_event_body", fake_wire)
        snapshot = relay.transport.bind(kind="interactive", scope_id="accepted-turn", parent_id="conversation",
            catalog_generation=1, furnace_generation=3, routes=[("a", "m", Operation.CHAT)])
        record = _execute(relay, selected, cache, snapshot, Operation.CHAT,
            {"messages": [{"role": "user", "content": "perform the tool"}], INTERNAL_NATIVE_TOOL_STATE_KEY: True}, observer=observe)
        record.request.parameters.update(tools)
        result = record.execute(None, None)
        call = codec.decode(result["data"]).tool
        assert call.call_id == "call_1" and call.arguments == args
        assert result["usage"]["provider_usage"]["output_tokens_details"]["reasoning_tokens"] == 2
        assert "ONLY-AT-FURNACE" not in json.dumps([result, events, relay.requests])
        assert any(kind == "interactive_item_added" for kind, _ in events)
        completed = [value for kind, value in events if kind == "interactive_item_completed"]
        assert all("arguments" not in value for kind, value in events if kind.startswith("interactive_"))
        opaque = observe.interactive.protocol_output
        assert set(opaque) == {"furnace_continuation", "furnace_continuation_meter"}
        assert "rs_1" not in json.dumps(opaque)
        history = [{"role": "assistant", "content": "checking", "_interactive_item_id": f"owner-item-{index}",
                    **({"phase": phase} if phase else {})}
                   for index, phase in enumerate(("commentary", None, "final_answer"))]
        runtime, turn = _furnace_context(snapshot, {item[PRIVATE_ITEM_ID]: opaque for item in history})
        sampled = runtime._prepare_provider_material(turn, history, enabled=True)
        observe.interactive.protocol_material = dict(turn.provider_material)
        replay_input = {INTERNAL_NATIVE_TOOL_STATE_KEY: True,
                        "messages": [*sampled, {"role": "user", "content": "continue"}]}
        replay = _execute(relay, selected, cache, snapshot, Operation.CHAT, replay_input, observer=observe)
        replay.request.parameters.update(tools)
        replay.execute(None, None)
        assert any(item.get("encrypted_content") == "ONLY-AT-FURNACE" for item in sent[1]["input"])
        assert [item.get("phase") for item in sent[1]["input"] if item.get("role") == "assistant"] == [
            "commentary", None, "final_answer"]
        without_reason = {**sent[1], "input": [item for item in sent[1]["input"] if item.get("type") != "reasoning"]}
        added = _wire_size(sent[1]) - _wire_size(without_reason)
        assert list(opaque["furnace_continuation_meter"].values()) == [added]
        assert [item[PRIVATE_REASONING_COST] for item in sampled] == [added, 0, 0]
        assert "continuation_meter" not in json.dumps([result, events, relay.requests, sent])
        old_token = observe.interactive.protocol_output
        assert old_token["furnace_continuation"] != opaque["furnace_continuation"]
        assert old_token["furnace_continuation_meter"] == opaque["furnace_continuation_meter"]
        runtime._write_provider_material(turn, history[-1][PRIVATE_ITEM_ID], old_token)
        mixed_sample = runtime._prepare_provider_material(turn, history, enabled=True)
        assert [item[PRIVATE_REASONING_COST] for item in mixed_sample] == [added, 0, 0]
        owner._continuations.pop(opaque["furnace_continuation"])
        expired = []
        observe.forget_furnace_continuations = expired.extend
        stale = _execute(relay, selected, cache, snapshot, Operation.CHAT, replay.request.input, observer=observe)
        stale.request.parameters.update(tools)
        with pytest.raises(ProviderExecutionError) as rejected:
            stale.execute(None, None)
        assert rejected.value.code == "llm.interactive.provider_protocol_unavailable"
        assert expired == [{"context_source_information_id": item["_interactive_item_id"],
                            "token": opaque["furnace_continuation"]} for item in history]
        assert len(sent) == 2 and not stale.submitted

        expired.clear()
        old_model = channel.models[0]
        core.config_store.update_channel("a", channel.model_copy(update={"models": [old_model.model_copy(update={
            "default_parameters": {"temperature": 0.25},
        })]}), expected_revision=1)
        latest = relay.transport.bind(kind="interactive", scope_id="fresh-turn", parent_id="conversation",
            catalog_generation=2, furnace_generation=3, routes=[("a", "m", Operation.CHAT)])
        observe.interactive.protocol_material = {}
        fresh = _execute(relay, selected, cache, latest, Operation.CHAT,
            {"messages": [{"role": "user", "content": "create a new continuation"}]}, observer=observe)
        fresh.execute(None, None)
        fresh_token = observe.interactive.protocol_output
        observe.interactive.protocol_material = {"fresh-item": fresh_token, "old-item": old_token}
        mixed = _execute(relay, selected, cache, latest, Operation.CHAT, {"messages": [
            {"role": "assistant", "content": "checking", "_interactive_item_id": "fresh-item"},
            {"role": "assistant", "content": "checking", "_interactive_item_id": "old-item"},
            {"role": "user", "content": "don't resubmit"}]}, observer=observe)
        with pytest.raises(ProviderExecutionError, match="continuation is no longer available"):
            mixed.execute(None, None)
        assert expired == [{"context_source_information_id": "old-item", "token": old_token["furnace_continuation"]}]
        assert len(sent) == 3 and not mixed.submitted

        # A cold turn can retain public item phases without reviving opaque state.
        observe.interactive.protocol_material = {}
        cold = _execute(relay, selected, cache, latest, Operation.CHAT, replay_input, observer=observe)
        cold.execute(None, None)
        assert [item.get("phase") for item in sent[3]["input"] if item.get("role") == "assistant"] == [
            "commentary", None, "final_answer"]
        assert all(item.get("type") != "reasoning" for item in sent[3]["input"])
        assert completed == [{"index": 1, "item_type": "assistant_message", "channel": "commentary", "text": "checking"}]
    finally:
        owner.close()
        gateway.stop()


@pytest.mark.parametrize("permanent_child_unknown", [False, True], ids=["replacement", "abandon-unknown-child"])
def test_standard_task_and_descendant_dispatch_under_the_original_furnace_scope(tmp_path, monkeypatch, permanent_child_unknown):
    from core.llm_core.channel_registry import channel_safety_projection
    from core.llm_core.remote_call.http_transport import HttpTransport
    from core.llm_core.remote_call.providers.openai import adapter
    from core.llm_core.search_channels import BeichenSearchChannels
    from core.shared.sequence_skill_wire import SKILL_OPERATION, SKILL_ROUTE
    from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
    from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway, SidecarRequest
    from core.yichen_llm_workbench.v2.browser_service_transport import BROWSER_SERVICE_HOST_OPERATION, BROWSER_SERVICE_HOST_ROUTE
    from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
    from core.yichen_llm_workbench.v2.shared_channel_state import CHANNEL_CACHE_REFRESH
    from core.yichen_llm_workbench.v2.sidecar_runtime import SIDECAR_TASK_PORT_REF, WorkbenchV2SidecarRuntime
    from core.yichen_llm_workbench.v2.task_runtime_kernel import CurrentTaskProductionKernel
    from tests.yichen_llm_workbench.current_runtime.test_current_child_diagnostics import OBJECTIVES, allocate
    from tests.yichen_llm_workbench.current_runtime.test_current_task_flow import proposal_response, response, task_state

    admitted_provider, finish_admitted = Event(), Event()
    root_finishing, finish_root, child_abandoned = Event(), Event(), Event()
    sent, checks, kernels, wire_errors = [], [], [], []

    def respond(http_request):
        state = task_state(http_request)
        sent.append((state["goal"], http_request.url.host, http_request.headers["Authorization"]))
        if state["goal"] == "Finish a fresh task after replacement.":
            return response("Fresh Task completed.")
        if state["goal"] == OBJECTIVES["child-a"]:
            return response("Original child completed.")
        if not state["history"]:
            admitted_provider.set()
            assert finish_admitted.wait(10)
            assert state["child_guidance"] is not None, "the real Task budget did not disclose a child allocation"
            return allocate(state, ["child-a"])
        if any(row["kind"] == "child" for row in state["history"]):
            return response("Original parent completed.")
        return proposal_response({"kind": "progress", "proposal": {"summary": "Wait for the original child."}})

    def physical_wire(http_request):
        try:
            return respond(http_request)
        except Exception as error:
            wire_errors.append(f"{type(error).__name__}: {error}")
            raise

    monkeypatch.setattr(adapter, "HttpTransport", lambda **kwargs: HttpTransport(
        **kwargs, transport=httpx.MockTransport(physical_wire)))
    channels = [_row("a", endpoint="https://root.invalid/v1", operations={Operation.CHAT}),
                _row("b", endpoint="https://child.invalid/v1", api_key="old-child-key", operations={Operation.CHAT})]
    owner, core, core_gateway, checkpoint, _, _ = _setup(tmp_path, monkeypatch, channels, stub=False)
    relay = _Relay(owner, checkpoint)
    host_gateway = SidecarHostGateway()

    def native_gateway(*, parent_request_id, operation, payload, timeout_seconds):
        if (parent_request_id, operation) == (BROWSER_SERVICE_HOST_ROUTE, BROWSER_SERVICE_HOST_OPERATION):
            assert payload["kind"] == "sequence_visibility"
            return {"state": "unavailable"}
        if (parent_request_id, operation) == (SKILL_ROUTE, SKILL_OPERATION):
            assert payload["kind"] == "offer"
            return {"state": "unavailable"}
        return relay.request(parent_request_id=parent_request_id, operation=operation, payload=payload,
                             timeout_seconds=timeout_seconds)

    monkeypatch.setattr(host_gateway, "request", native_gateway)
    roots = WorkbenchRoots.resolve(str(tmp_path / "workbench"), str(Path(__file__).resolve().parents[2]),
        channel_config_root=str(core.config_store.channel_config_root),
        search_channel_config=str(tmp_path / "search" / "channels.json"),
        channel_permit_root=str(tmp_path / "channel-permits"))
    runtime = WorkbenchV2SidecarRuntime(roots, session_token="s" * 64, host_gateway=host_gateway)

    def check(*, payload, **_):
        proof = runtime.check_furnace_effect(payload)
        checks.append((payload, proof))
        return proof

    monkeypatch.setattr(checkpoint, "request", check)
    activate = CurrentTaskProductionKernel._activate

    def observe_activation(kernel):
        activate(kernel)
        kernels.append(kernel)

    monkeypatch.setattr(CurrentTaskProductionKernel, "_activate", observe_activation)
    search = BeichenSearchChannels(roots.search_channel_config)

    def publish():
        fence = runtime._channel_cache.fence
        fence.publish({"state_revision": fence.current().state_revision + 1, "status": "ready",
                       **channel_safety_projection(core.config_store.load_registered_channels()),
                       **search.safety_projection(search.read_configuration())})

    def dispatch(operation, **payload):
        results = []

        class Response:
            def complete(self, value):
                results.append(value)

            def fail(self, code, **_):
                results.append(code)

        runtime.handle(SidecarRequest(uuid4().hex, operation, {}, {"schema_version": "2.0", "operation": operation, **payload},
                                      1024 * 1024), Response(), Event())
        [result] = results
        assert isinstance(result, dict), result
        return result

    def choose(main, child):
        status = dispatch("llm.control.snapshot")
        applied = dispatch("llm.control.apply", expected_settings_revision=status["settings"]["settings_revision"],
            caller_idempotency_key=uuid4().hex, patch={"default_main_model_ref": provider_model_option_ref(main, "m"),
                "allowed_child_model_refs": [provider_model_option_ref(child, "m")], "child_slots_per_main": 2})
        assert applied["disposition"] == "applied", applied

    try:
        publish()
        runtime.start()
        choose("a", "b")
        result = dispatch("llm.task.submit", task_port_ref=SIDECAR_TASK_PORT_REF, caller_idempotency_key="original-root",
            goal="Finish the original parent and its child.", acceptance_contract={"summary": "Finish both scopes",
                                                                                     "criteria": ["Finish the child"]})
        assert result["admitted"], result
        [kernel] = kernels
        [parent] = kernel.coordinator.sessions()
        assert admitted_provider.wait(5), (parent.summary, parent.errors, relay.requests)
        [bind] = [body for action, body in relay.requests if action == "bind"]
        scope = {"kind": "task", "id": parent.execution_id}
        assert bind["binding"]["scope"] == scope
        assert {(route["channel_id"], route["operation"]) for route in bind["routes"]} == {("a", "chat"), ("b", "chat")}
        core.config_store.update_channel("b", channels[1].model_copy(update={
            "base_url": "https://edited.invalid/v1", "api_key": "edited-child-key",
        }), expected_revision=1)
        publish()
        assert dispatch(CHANNEL_CACHE_REFRESH)["catalog_revision"] == 2
        choose("b", "a")
        if permanent_child_unknown:
            relay.corrupt_channel = "b"
            finish = kernel.coordinator._finish
            abandon = kernel.coordinator._abandon_model_delivery

            def hold_root_finish(session, *args):
                if session is parent:
                    root_finishing.set()
                    assert finish_root.wait(10)
                return finish(session, *args)

            def observe_abandoned(session, **kwargs):
                retired = abandon(session, **kwargs)
                if retired and session is not parent:
                    child_abandoned.set()
                return retired

            monkeypatch.setattr(kernel.coordinator, "_finish", hold_root_finish)
            monkeypatch.setattr(kernel.coordinator, "_abandon_model_delivery", observe_abandoned)
        finish_admitted.set()
        if permanent_child_unknown:
            assert root_finishing.wait(8)
            [child] = parent.children.values()
            assert child.done.is_set() and child.owner.snapshot().unknown_attempt_count == 1
            observer = kernel.responsibility_observer
            clock = observer._clock
            monkeypatch.setattr(observer, "_clock", lambda: clock() + 7400)
            with observer._condition:
                observer._condition.notify_all()
            assert child_abandoned.wait(5)
            assert not parent.done.is_set() and not relay.released.is_set()
            finish_root.set()
        assert parent.done.wait(15), parent.summary
        assert parent.terminal_disposition.value == ("failed" if permanent_child_unknown else "completed"), (
            parent.summary, parent.errors, sent, wire_errors)
        [child] = parent.children.values()
        assert child.done.is_set()
        if permanent_child_unknown:
            assert relay.released.wait(5) and child.owner.snapshot().unknown_attempt_count == 1
            assert parent.owner.snapshot().unknown_attempt_count == 1
            assert [goal for goal, _, _ in sent] == ["Finish the original parent and its child.", OBJECTIVES["child-a"]]
        else:
            assert child.summary == "Original child completed."
        assert (OBJECTIVES["child-a"], "child.invalid", "Bearer old-child-key") in sent
        assert all(payload["binding"]["scope"] == scope and proof == {"allowed": True} for payload, proof in checks)
        submission = [body for action, body in relay.requests if action == "submit"]
        acks = [body for action, body in relay.requests if action == "ack"]
        assert len(checks) == len(submission) == len(sent) == len(acks) + int(permanent_child_unknown)
        assert len({body["snapshot_id"] for body in (*submission, *acks)}) == 1
        assert {body["attempt_id"] for body in submission} - {body["attempt_id"] for body in acks} == relay.corrupt_attempts
        events = [event for event in kernel.journal.read(parent.execution_id).events
                  if event.location.execution_id == parent.execution_id]
        requests = [event.payload for event in events if event.location.kind == "model_request"]
        responses = [event.payload for event in events if event.location.kind == "model_response"
                     and event.payload.get("transport_call_id") is not None]
        assert requests and {event["transport_call_id"] for event in requests} == {event["transport_call_id"] for event in responses}
        assert all(event["transport"] == "furnace" and event["operation"] == "chat" and "body" not in event for event in requests)
        assert "old-child-key" not in json.dumps([relay.requests, requests, responses])

        if permanent_child_unknown:
            relay.corrupt_channel = None
        else:
            owner.close()
            relay.owner = type(owner)(core, core_gateway, checkpoint, person=lambda: "person-id", ready=lambda: True,
                                     catalog_ready=lambda: True)
            relay.generation = 4
            publish()
            assert dispatch(CHANNEL_CACHE_REFRESH)["catalog_revision"] == 2  # Same channel definition and revision.
            assert {row.furnace_catalog_revision for row in kernel._provider_routes} == {(2, 4)}
        next_task = dispatch("llm.task.submit", task_port_ref=SIDECAR_TASK_PORT_REF, caller_idempotency_key="fresh-root",
            goal="Finish a fresh task after replacement.", acceptance_contract={"summary": "Finish fresh task",
                                                                                  "criteria": ["Finish once"]})
        assert next_task["admitted"], next_task
        fresh = next(session for session in kernel.coordinator.sessions()
                     if session.spec.request.goal == "Finish a fresh task after replacement.")
        assert fresh.done.wait(10) and fresh.terminal_disposition.value == "completed", (fresh.summary, fresh.errors)
        assert sent[-1] == ("Finish a fresh task after replacement.", "edited.invalid", "Bearer edited-child-key")
        assert checks[-1][0]["binding"]["furnace_generation"] == (3 if permanent_child_unknown else 4)
    finally:
        finish_admitted.set()
        finish_root.set()
        runtime.stop()
        relay.owner.close()
        core_gateway.stop()
