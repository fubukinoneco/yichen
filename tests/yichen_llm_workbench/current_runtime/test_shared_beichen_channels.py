from __future__ import annotations

import json
import subprocess
import sys
import threading
from io import BytesIO
from shutil import copytree
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from queue import Queue
from types import SimpleNamespace

import pytest

from core.llm_core.artifacts import ArtifactManager
from core.llm_core.channel_permit import ChannelPermitUnavailable, physical_channel_permit
from core.llm_core.channel_registry import ChannelRegistry, ChannelRegistryError
from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import LLMRequest, RuntimeConfig as BeichenRuntimeConfig
from core.llm_core.llm_manager import LLMManager
from core.llm_core.search_channels import BeichenSearchChannels
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.contracts import ChannelsConfig, RuntimeConfig
from core.yichen_llm_workbench.runtime import WorkbenchRuntime
from core.yichen_llm_workbench.sidecar_protocol import (
    SIDECAR_MAX_IN_FLIGHT, SidecarHostGateway, SidecarProtocolServer, SidecarRequest, _FrameWriter,
)
from core.yichen_llm_workbench.v2.config import atomic_write_json
from core.yichen_llm_workbench.v2.credential_store import CredentialNotConfigured
from core.yichen_llm_workbench.v2.furnace_client import FurnaceTransportError
from core.yichen_llm_workbench.v2.shared_channel_catalog import SharedWorkbenchChannelCache, SharedWorkbenchProviderCatalog
from core.yichen_llm_workbench.v2.shared_channel_state import (
    CHANNEL_CACHE_REFRESH, CHANNEL_CACHE_STATUS, HOST_CHANNEL_STATE_OPERATION, SharedChannelStateError,
)
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from core.yichen_llm_workbench.v2.web_management import SharedWorkbenchWebConfiguration


ROOT = Path(__file__).resolve().parents[3]
SECRET = "local-only-fixture-key-123"


def channel(channel_id="chat-shared", *, role="chat", adapter="openai", url="https://example.invalid/v1"):
    operation = {"vision": "image_understanding"}.get(role, role)
    return {"channel_id": channel_id, "provider_id": adapter, "adapter": adapter,
            "channel_role": role, "enabled": False, "base_url": url, "auth_kind": "bearer",
            "max_concurrent": 1, "models": [{"model_id": "fixture-model", "provider_model": "Fixture",
                "operations": [operation], "capabilities": ["tool_calling"] if role == "chat" else []}]}


def put(value, *, revision=1, key="put-command"):
    return {"expected_revision": revision, "caller_idempotency_key": key, "mutation": {
        "mutation_kind": "put_channel", "channel": value, "credential_action": "set",
        "expected_credential_generation": 0, "credential_value": SECRET,
    }}


def channel_state(cache, owner, search=None, *, status="ready"):
    payload = {"state_revision": cache.fence.current().state_revision + 1,
               "status": status, "catalog_revision": None, "channel_grants": {},
               "search_revision": None, "search_grant": None}
    if status == "ready":
        search = search or BeichenSearchChannels(owner.store.channel_config_root.parent / "search_channels.json")
        payload.update(owner.safety_projection())
        payload.update(search.safety_projection(search.read_configuration()))
    return payload


def owner_state(cache, owner, search=None, *, status="ready"):
    return cache.fence.publish(channel_state(cache, owner, search, status=status))


def snapshot_reader(root):
    reader = SharedWorkbenchProviderCatalog(root)
    reader.publish(reader.capture())
    return reader


def test_authority_cas_receipt_and_exact_credential(tmp_path):
    root = tmp_path / "beichen"
    owner = ChannelRegistry(root)
    owner.initialize()
    operation = put(channel())
    saved = owner.apply(operation)
    assert saved["catalog"]["disposition"] == "applied"
    assert SECRET not in json.dumps(saved)
    shared = snapshot_reader(root)
    snapshot = shared.snapshot()
    assert snapshot.has_enabled_chat_routes
    binding = snapshot.route_catalog().channels[0]
    assert shared.resolve_for_provider(binding.credential_ref, expected_generation=1).get_secret_value() == SECRET
    assert ChannelRegistry(root).apply(operation)["catalog"]["disposition"] == "replayed"
    operation["mutation"]["credential_value"] = "wrong-secret"
    with pytest.raises(ChannelRegistryError, match="idempotency_conflict"):
        owner.apply(operation)
    with pytest.raises(ChannelRegistryError, match="revision_conflict"):
        owner.apply(put(channel("another"), key="another"))
    native = ConfigStore(root)
    record = native.load_registered_channels().channels[0]
    native.update_channel(record.channel_id, record.model_copy(update={"api_key": "new-native-key"}), expected_revision=2)
    assert owner.snapshot()["catalog_revision"] == 3
    assert shared.resolve_for_provider(binding.credential_ref, expected_generation=1).get_secret_value() == SECRET
    shared.publish(shared.capture())
    with pytest.raises(CredentialNotConfigured):
        shared.resolve_for_provider(binding.credential_ref, expected_generation=1)
    assert not (tmp_path / "v2_control").exists()


def test_actual_image_video_registrations_are_not_chat_aliases(tmp_path):
    owner = ChannelRegistry(tmp_path / "beichen")
    owner.initialize()
    owner.apply(put(channel("image", role="image_generation"), key="image"))
    saved = owner.apply(put(channel("video", role="video_generation", adapter="glm"), revision=2, key="video"))
    assert [item["channel"]["channel_role"] for item in saved["catalog"]["snapshot"]["channels"]] == [
        "image_generation", "video_generation"]
    assert not snapshot_reader(owner.store.config_dir).snapshot().has_enabled_chat_routes
    with pytest.raises(ChannelRegistryError, match="channel_operation_unsupported"):
        owner.apply(put(channel("bad-video", role="video_generation"), revision=3, key="bad-video"))


def test_safety_grants_ignore_model_defaults_but_revoke_exact_transport_change(tmp_path):
    owner = ChannelRegistry(tmp_path / "beichen")
    owner.initialize()
    owner.apply(put(channel()))
    owner.apply(put(channel("other"), revision=2, key="other"))
    grants = owner.safety_projection()["channel_grants"]
    store = owner.store
    current = next(item for item in store.load_registered_channels().channels if item.channel_id == "chat-shared")
    changed = current.model_copy(update={"models": [
        current.models[0].model_copy(update={"default_parameters": {"temperature": 0.2}}),
    ]})
    store.update_channel("chat-shared", changed, expected_revision=3)
    assert owner.safety_projection()["channel_grants"] == grants
    store.update_channel("chat-shared", changed.model_copy(update={"headers": {"X-Client": "private-value"}}),
                         expected_revision=4)
    latest = owner.safety_projection()["channel_grants"]
    assert latest["chat-shared"] != grants["chat-shared"] and latest["other"] == grants["other"]
    assert "private-value" not in json.dumps(latest)


def test_search_captures_same_beichen_file_only_on_refresh(tmp_path):
    path = tmp_path / "beichen" / "search_channels.json"
    owner = BeichenSearchChannels(path)
    reader = SharedWorkbenchWebConfiguration(path)
    reader.publish(reader.capture())
    assert reader.freeze_snapshot().backend == "local_no_api"
    assert not path.exists()
    owner.apply({"expected_revision": 0, "mutation_kind": "replace_policy", "backend": "deepseek_api",
                 "default_limit": 7, "request_timeout_seconds": 12.0})
    assert reader.freeze_snapshot().backend == "local_no_api"
    reader.publish(reader.capture())
    assert reader.freeze_snapshot().availability == "dormant"
    owner.apply({"expected_revision": 1, "mutation_kind": "set_credential", "credential_value": SECRET})
    reader.publish(reader.capture())
    snapshot = reader.freeze_snapshot()
    assert snapshot.credential_present and snapshot.default_limit == 7
    assert SECRET not in snapshot.model_dump_json()
    with reader.execution_permit(cancelled=None, timeout_seconds=1) as value:
        assert reader.service_settings(value).api_key == SECRET


def test_process_crash_releases_same_channel_permit(tmp_path):
    code = ("import sys; from pathlib import Path; "
            "from core.llm_core.channel_permit import physical_channel_permit; "
            "gate=physical_channel_permit(Path(sys.argv[1]),'one',1,timeout_seconds=1); "
            "gate.__enter__(); print('leased',flush=True); sys.stdin.read()")
    with subprocess.Popen([sys.executable, "-B", "-c", code, str(tmp_path)],
                          cwd=ROOT, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as child:
        try:
            assert child.stdout.readline().strip() == "leased"
            with pytest.raises(ChannelPermitUnavailable):
                with physical_channel_permit(tmp_path, "one", 1, timeout_seconds=0.08):
                    pytest.fail("one registered channel was concurrently dispatched")
            with physical_channel_permit(tmp_path, "other", 1, timeout_seconds=0.08):
                pass
        finally:
            child.kill()
            child.wait(timeout=5)
    with physical_channel_permit(tmp_path, "one", 1, timeout_seconds=1):
        pass


def test_lowered_capacity_counts_slots_still_held_under_prior_limit(tmp_path):
    with physical_channel_permit(tmp_path, "one", 2, timeout_seconds=1):
        with physical_channel_permit(tmp_path, "one", 2, timeout_seconds=1):
            with pytest.raises(ChannelPermitUnavailable):
                with physical_channel_permit(tmp_path, "one", 1, timeout_seconds=0.08):
                    pytest.fail("reduced channel capacity ignored in-flight work")


def test_beichen_source_rotation_leaves_only_permits_outside_canonical(tmp_path):
    from core.beichen_hub.sidecar import SidecarRoots
    from core.beichen_hub.sidecar_application import _prepare_llm_config

    resources = tmp_path / "resources"
    source_config = resources / "core" / "llm_core" / "config"
    copytree(ROOT / "core" / "llm_core" / "config", source_config)
    generation = tmp_path / "generation"
    config = generation / "config" / "llm_core"
    copytree(source_config, config)
    legacy_model = config / "channels.json"
    legacy_search = generation / "runtime_state" / "beichen_hub" / "search_channels.json"
    atomic_write_json(legacy_model, {"channels": [{**channel(), "api_key": SECRET}]})
    atomic_write_json(legacy_search, {"backend": "deepseek_api", "api_key": SECRET})

    def assert_migrated_search_routes():
        selected = {
            "beichen": BeichenSearchChannels(legacy_search).read_configuration().primary_channel("beichen"),
            "workbench": SharedWorkbenchWebConfiguration(legacy_search).capture(),
        }
        for consumer, route in selected.items():
            assert route.consumer == consumer
            assert route.backend == "deepseek_api"
            assert route.api_key.get_secret_value() == SECRET

    lease_root = tmp_path / "stable-permits"
    roots = SidecarRoots.resolve(str(generation), str(resources)).with_channel_permit_root(str(lease_root))
    _prepare_llm_config(roots)
    owner = ChannelRegistry(config, channel_permit_root=lease_root)
    assert owner.snapshot()["channels"] and not (lease_root / "channels.json").exists()
    assert_migrated_search_routes()
    old = tmp_path / "generation-old"
    assert generation.resolve().parent == old.resolve().parent == tmp_path.resolve()
    with physical_channel_permit(lease_root, "chat-shared", 1, timeout_seconds=1):
        assert not (config / ".channel-permits").exists()
        generation.rename(old)
        copytree(old, generation)
        reader = snapshot_reader(config)
        assert reader.channel_for_dispatch("chat-shared").api_key == SECRET
        assert_migrated_search_routes()
        with pytest.raises(ChannelPermitUnavailable):
            with physical_channel_permit(lease_root, "chat-shared", 1, timeout_seconds=0.02):
                pytest.fail("rotation dropped the in-flight physical permit")


def test_two_actual_adapters_queue_same_channel(tmp_path):
    calls = []
    first, release, second = (threading.Event() for _ in range(3))

    class Loopback(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_POST(self):
            calls.append((self.path, self.headers.get("Authorization")))
            self.rfile.read(int(self.headers["Content-Length"]))
            if len(calls) == 1:
                first.set()
                assert release.wait(5)
            else:
                second.set()
            response = b'{"choices":[{"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}]}'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(response)))
            self.end_headers()
            self.wfile.write(response)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Loopback)
    server_thread = threading.Thread(target=server.serve_forever)
    server_thread.start()
    worker = None
    try:
        owner = ChannelRegistry(tmp_path / "beichen")
        owner.initialize()
        owner.apply(put(channel(url=f"http://127.0.0.1:{server.server_port}/v1")))
        cache = SharedWorkbenchChannelCache(owner.store.config_dir, tmp_path / "search_channels.json")
        owner_state(cache, owner)
        cache.publish(cache.capture())
        reader = cache.providers
        runtime = BeichenRuntimeConfig()
        runtime.media.artifact_dir = str(tmp_path / "native-artifacts")
        native = LLMManager(owner.store.load_channels(), runtime, ArtifactManager(runtime.media),
                            shared_channel_store=owner.store)
        wb = WorkbenchRuntime(RuntimeConfig(), ChannelsConfig(channels=[reader.channel_for_dispatch("chat-shared")]),
                              shared_channel_catalog=reader)
        wb.start()
        native_results = []
        request = LLMRequest.model_validate({"route": {"channel_id": "chat-shared", "model_id": "fixture-model"},
            "operation": "chat", "input": {"messages": [{"role": "user", "content": [{"type": "text", "text": "first"}]}]}})
        worker = threading.Thread(target=lambda: native_results.append(native.execute(request)))
        worker.start()
        try:
            assert first.wait(4)
            wb.submit({"job_id": "workbench", "step_id": "one", "operation": "chat", "channel_id": "chat-shared",
                "model_id": "fixture-model", "input": {"messages": [{"role": "user", "content": "second"}]}})
            assert not second.wait(0.2)
            release.set()
            assert second.wait(4)
            worker.join(4)
            assert native_results[0].data["text"] == "OK"
            assert calls == [("/v1/chat/completions", f"Bearer {SECRET}")] * 2
        finally:
            release.set()
            wb.stop()
            worker.join(5)
            native.close()
    finally:
        release.set()
        server.shutdown()
        server_thread.join(5)
        server.server_close()


def test_sidecar_exposes_shared_settings_before_chat_and_never_writes_legacy(tmp_path, monkeypatch):
    roots = WorkbenchRoots.resolve(str(tmp_path / "workbench"), str(ROOT),
        channel_config_root=str(tmp_path / "beichen" / "config" / "llm_core"),
        search_channel_config=str(tmp_path / "beichen" / "search_channels.json"),
        channel_permit_root=str(tmp_path / "system" / "channel-permits"))
    owner = ChannelRegistry(roots.channel_config_root, channel_permit_root=roots.channel_permit_root)
    owner.initialize()
    search = BeichenSearchChannels(roots.search_channel_config, channel_permit_root=roots.channel_permit_root)
    for part, leaf in (("config", "channels.json"), ("v2_control", "channels.json"),
                       ("v2_control", "secrets.json"), ("v2_control", "search.json")):
        target = roots.data_root / part / leaf
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(b"unparseable retired source; do not read/write")
    old = {path: path.read_bytes() for path in (
        roots.data_root / "config" / "channels.json",
        *(roots.data_root / "v2_control" / leaf for leaf in ("channels.json", "secrets.json", "search.json")),
    )}
    runtime = WorkbenchV2SidecarRuntime(roots, session_token="s" * 64, host_gateway=SidecarHostGateway(),
                                       _isolated_test_provider=True)
    owner_state(runtime._channel_cache, owner, search)

    def update(value):
        changed = owner.apply(value)
        runtime.publish_host_channel_state(channel_state(runtime._channel_cache, owner, search))
        return changed

    def dispatch(operation, payload):
        results = []

        class Response:
            def complete(self, data):
                results.append(data)

            def fail(self, code, **_details):
                results.append(code)

        runtime.handle(SidecarRequest("r", operation, {}, payload, 1024 * 1024), Response(), threading.Event())
        assert len(results) == 1
        return results[0]

    runtime.start()
    try:
        health = dispatch("system.health", {})
        assert health["status"] == "ready" and health["chat"]["status"] == "unconfigured"
        assert dispatch("beichen.channels.snapshot", {}) == "beichen.channels.management_unavailable"
        assert dispatch("llm.management.catalog.snapshot", {
            "schema_version": "2.0", "operation": "llm.management.catalog.snapshot",
        }) == "llm.workbench.chat_unconfigured"
        attempted = put(channel())
        assert dispatch("beichen.channels.apply", attempted) == "beichen.channels.management_unavailable"
        assert owner.snapshot()["catalog_revision"] == 1
        update(attempted)
        snapshot_request = {"schema_version": "2.0", "operation": "llm.control.snapshot"}
        assert not dispatch("llm.control.snapshot", snapshot_request)["model_options"]["options"]
        cache_status = {"schema_version": "2.0", "operation": CHANNEL_CACHE_STATUS}
        assert dispatch(CHANNEL_CACHE_STATUS, cache_status)["stale"]
        refreshed = dispatch(CHANNEL_CACHE_REFRESH, {"schema_version": "2.0", "operation": CHANNEL_CACHE_REFRESH})
        assert refreshed["catalog_revision"] == 2 and not refreshed["stale"]
        settings = dispatch("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        assert settings["model_options"]["options"][0]["display_name"] == "Fixture"
        reference = settings["model_options"]["options"][0]["model_option_ref"]
        applied = dispatch("llm.control.apply", {
            "schema_version": "2.0", "operation": "llm.control.apply",
            "expected_settings_revision": settings["settings"]["settings_revision"],
            "caller_idempotency_key": "choose-shared-model", "patch": {"default_main_model_ref": reference},
        })
        assert isinstance(applied, dict), applied
        assert applied["disposition"] == "applied"
        assert "chat" not in dispatch("system.health", {})
        changed = update(put(channel("another"), revision=2, key="another"))
        assert changed["catalog"]["snapshot"]["catalog_revision"] == 3
        before_refresh = dispatch(CHANNEL_CACHE_STATUS, cache_status)
        with monkeypatch.context() as patch:
            def fail_publication(*_args, **_kwargs):
                raise RuntimeError("simulated route publication failure")

            patch.setattr(type(runtime._host), "publish_provider_catalog", fail_publication)
            assert dispatch(CHANNEL_CACHE_REFRESH, {"schema_version": "2.0", "operation": CHANNEL_CACHE_REFRESH}) == (
                "llm.workbench.channels.unavailable")
        assert dispatch(CHANNEL_CACHE_STATUS, cache_status) == before_refresh
        existing = dispatch("llm.control.snapshot", snapshot_request)
        assert existing["model_settings"]["default_main_model_ref"] == reference
        assert [item["model_option_ref"] for item in existing["model_options"]["options"]] == [reference]

        for offset, (role, adapter) in enumerate((
            ("vision", "openai"), ("embedding", "qwen"), ("rerank", "glm"),
            ("image_generation", "openai"), ("video_generation", "glm"), ("tts", "openai"),
        )):
            new = channel(role, role=role, adapter=adapter)
            if role == "tts":
                new["models"][0]["operations"] = ["text_to_speech"]
            assert update(put(new, revision=3 + offset, key=role))["catalog"]["disposition"] == "applied"
        assert dispatch(CHANNEL_CACHE_REFRESH, {"schema_version": "2.0", "operation": CHANNEL_CACHE_REFRESH})["catalog_revision"] == 9
        updated = dispatch("llm.control.snapshot", snapshot_request)
        purposes = {option["operations"][0]: option["model_option_ref"] for option in updated["model_options"]["options"]}
        assert {"chat", "image_understanding", "embedding", "rerank", "image_generation", "video_generation"} <= set(purposes)
        assert "text_to_speech" in purposes  # Only the concrete OpenAI TTS adapter is projected.
        roles = {role: purposes[role] for role in ("embedding", "rerank", "image_generation", "video_generation", "text_to_speech")}
        roles["vision"] = purposes["image_understanding"]
        configured = dispatch("llm.control.apply", {
            "schema_version": "2.0", "operation": "llm.control.apply",
            "expected_settings_revision": updated["settings"]["settings_revision"],
            "caller_idempotency_key": "choose-purpose-models", "patch": {"role_default_model_refs": roles},
        })
        assert isinstance(configured, dict) and configured["disposition"] == "applied", configured
        assert runtime._host.resolve_ocr_chat_route({})["channel_id"] == "vision"
        assert roles["vision"] not in runtime._host.interactive_model_refs()
        assert runtime._host._assembly.composition.settings_store.load().default_main_model_ref == reference
        assert dispatch("llm.management.providers.apply", {
            "schema_version": "2.0", "operation": "llm.management.providers.apply",
        }) == "llm.workbench.providers.beichen_managed"
        assert all(path.read_bytes() == data for path, data in old.items())
    finally:
        runtime.stop()


@pytest.mark.parametrize("stt_adapter", ("openai", "glm"))
def test_native_workbench_voice_real_shared_stt_and_tts_and_unknown_no_replay(tmp_path, monkeypatch, stt_adapter):
    import base64
    import hashlib
    import socket
    import time
    import wave
    from uuid import uuid4

    from core.conversation_framework.native_host import NATIVE_INVOKE
    from core.yichen_llm_workbench import providers as workbench_providers
    from core.yichen_llm_workbench.v2.interactive_voice import (
        VOICE_DISCARD, VOICE_SPEAK, VOICE_STAGE_CHUNK, VOICE_STATUS, VOICE_TRANSCRIBE,
    )
    from core.yichen_llm_workbench.v2.interactive_voice_settings import GET_VOICE_SETTINGS, SET_VOICE_SETTINGS
    from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref

    def wav(samples, seconds):
        stream = BytesIO()
        with wave.open(stream, "wb") as audio:
            audio.setnchannels(1)
            audio.setsampwidth(2)
            audio.setframerate(16_000)
            audio.writeframes(samples * 16_000 * seconds)
        return stream.getvalue()

    recording = wav(b"\x12\x34", 9)  # More than one ingress chunk.
    disconnected = wav(b"\xab\xcd", 1)
    speech = wav(b"\x11\x22", 1)
    seen = []
    block, before_wire, release = threading.Event(), threading.Event(), threading.Event()
    original_observation = workbench_providers.ProviderWireObservation

    def observe(observer, *, method, path, payload):
        if path == "audio/transcriptions" and block.is_set():
            before_wire.set()
            assert release.wait(6)
        return original_observation(observer, method=method, path=path, payload=payload)

    monkeypatch.setattr(workbench_providers, "ProviderWireObservation", observe)

    class Provider(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            payload = self.rfile.read(int(self.headers["Content-Length"]))
            assert self.headers["Authorization"] == f"Bearer {SECRET}"
            seen.append(self.path)
            if self.path == "/v1/audio/transcriptions":
                assert self.headers["Content-Type"].startswith("multipart/form-data;")
                assert b'filename="recording.wav"' in payload
                if disconnected in payload:
                    self.connection.shutdown(socket.SHUT_RDWR)
                    self.connection.close()
                    return
                assert recording in payload and b"Transcriber" in payload
                body = b'{"text":"verified local voice transcription"}'
                mime = "application/json"
            else:
                assert self.path == "/v1/audio/speech"
                assert json.loads(payload) == {"model": "Speaker", "input": "verified reply", "voice": "alloy",
                                                "response_format": "wav"}
                body, mime = speech, "audio/wav"
            self.send_response(200)
            self.send_header("Content-Type", mime)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    config = tmp_path / "beichen" / "config" / "llm_core"
    permits = tmp_path / "system" / "channel-permits"
    owner = ChannelRegistry(config, channel_permit_root=permits)
    owner.initialize()
    endpoint = f"http://127.0.0.1:{server.server_port}/v1"
    for index, (channel_id, role, operation, provider_model) in enumerate((
        ("chat-voice-fixture", "chat", "chat", "Chat"),
        ("stt-voice-fixture", "stt", "speech_to_text", "Transcriber"),
        ("tts-voice-fixture", "tts", "text_to_speech", "Speaker"),
    ), 1):
        row = channel(channel_id, role=role, url=endpoint, adapter=stt_adapter if role == "stt" else "openai")
        row["models"][0].update(operations=[operation], provider_model=provider_model)
        if role == "tts":
            row["models"][0]["default_parameters"] = {"audio_format": "wav"}
        owner.apply(put(row, revision=index, key=role))
    roots = WorkbenchRoots.resolve(str(tmp_path / "workbench"), str(ROOT), channel_config_root=str(config),
        search_channel_config=str(tmp_path / "beichen" / "search_channels.json"), channel_permit_root=str(permits))
    search = BeichenSearchChannels(roots.search_channel_config, channel_permit_root=permits)

    def owner_gateway(**request):
        assert request["operation"] == "conversation.framework.native"
        assert request["parent_request_id"] == "conversation-framework-native"
        assert request["payload"]["action"] == "voice.shared-defaults.read"
        assert request["payload"]["payload"] == {}
        return {"speech_to_text": ["stt-voice-fixture", "fixture-model"],
                "text_to_speech": ["tts-voice-fixture", "fixture-model"]}

    def make_runtime():
        gateway = SidecarHostGateway()
        gateway.request = owner_gateway
        runtime = WorkbenchV2SidecarRuntime(roots, session_token="s" * 64, host_gateway=gateway,
                                           _isolated_test_provider=True)
        owner_state(runtime._channel_cache, owner, search)
        return runtime

    runtime = make_runtime()

    def dispatch(operation, payload):
        results = []

        class Response:
            def complete(self, value):
                results.append(value)

            def fail(self, code, **_details):
                results.append(code)

        runtime.handle(SidecarRequest(uuid4().hex, operation, {}, payload, 1024 * 1024), Response(), threading.Event())
        assert len(results) == 1
        return results[0]

    def native_result(operation, /, **payload):
        return dispatch(NATIVE_INVOKE, {"owner_person_id": "native-person", "subject_id": "native-voice-fixture",
            "workspace_id": "native-workspace", "identity_epoch": "voice-epoch", "operation": operation,
            "payload": payload})

    def native(operation, /, **payload):
        result = native_result(operation, **payload)
        assert isinstance(result, dict), (operation, result)
        return result

    def start_session():
        row = native("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=None,
                     title="Voice test")["session"]
        return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}

    def stage(scope, source):
        request = {**scope, "request_id": uuid4().hex}
        for offset in range(0, len(source), 256 * 1024):
            payload = {**request, "offset": offset, "total_bytes": len(source), "duration_ms": (len(source) - 44) // 32,
                       "sha256": hashlib.sha256(source).hexdigest(),
                       "chunk_base64": base64.b64encode(source[offset:offset + 256 * 1024]).decode("ascii")}
            ack = native(VOICE_STAGE_CHUNK, **payload)
            assert native(VOICE_STAGE_CHUNK, **payload) == ack
        assert ack["complete"] and ack["received_bytes"] == len(source)
        return request

    def wait(request):
        end = time.monotonic() + 12
        while time.monotonic() < end:
            value = native(VOICE_STATUS, **request)["request"]
            if value["state"] not in {"pending", "staging"}:
                return value
            time.sleep(0.02)
        raise AssertionError(value)

    worker.start()
    try:
        runtime.start()
        before = dispatch("llm.control.snapshot", {"schema_version": "2.0", "operation": "llm.control.snapshot"})
        refs = {item["operations"][0]: item["model_option_ref"] for item in before["model_options"]["options"]}
        assert refs["speech_to_text"] == provider_model_option_ref("stt-voice-fixture", "fixture-model")
        assert refs["text_to_speech"] == provider_model_option_ref("tts-voice-fixture", "fixture-model")
        applied = dispatch("llm.control.apply", {"schema_version": "2.0", "operation": "llm.control.apply",
            "expected_settings_revision": before["settings"]["settings_revision"], "caller_idempotency_key": "voice-fixture",
            "patch": {"default_main_model_ref": refs["chat"]}})
        assert isinstance(applied, dict) and applied["disposition"] == "applied", applied
        scope = start_session()
        other = start_session()
        initial = native(GET_VOICE_SETTINGS)
        assert initial["shared_model_refs"] == {role: refs[role] for role in ("speech_to_text", "text_to_speech")}
        assert initial["enabled"] == {"speech_to_text": False, "text_to_speech": False}
        unavailable = native(VOICE_STATUS, **scope)
        assert not any(unavailable[key] for key in ("stt_enabled", "tts_enabled", "stt_available", "tts_available"))
        disabled = {**scope, "request_id": uuid4().hex}
        assert native_result(VOICE_STAGE_CHUNK, **disabled, offset=0, total_bytes=len(disconnected),
            duration_ms=1000, sha256=hashlib.sha256(disconnected).hexdigest(),
            chunk_base64=base64.b64encode(disconnected).decode("ascii")) == "llm.interactive.voice.stt_disabled"
        assert native_result(VOICE_SPEAK, **disabled, text="verified reply") == "llm.interactive.voice.tts_disabled"
        assert not seen and "request" not in native(VOICE_STATUS, **disabled)
        stt_on = native(SET_VOICE_SETTINGS, expected_revision=initial["revision"], model_overrides={},
                        enabled={"speech_to_text": True, "text_to_speech": False})
        assert native(VOICE_STATUS, **scope)["stt_available"]
        assert not native(VOICE_STATUS, **scope)["tts_available"]
        assert native_result(VOICE_SPEAK, **disabled, text="verified reply") == "llm.interactive.voice.tts_disabled"
        both_enabled = {"speech_to_text": True, "text_to_speech": True}
        cleared = native(SET_VOICE_SETTINGS, expected_revision=stt_on["revision"], enabled=both_enabled,
                         model_overrides={"text_to_speech": None})
        assert native(VOICE_STATUS, **scope)["tts_enabled"] and not native(VOICE_STATUS, **scope)["tts_available"]
        assert native_result(VOICE_SPEAK, **disabled, text="verified reply") == "llm.interactive.voice.model_unavailable"
        assert not seen
        assert native_result(SET_VOICE_SETTINGS, expected_revision=initial["revision"], enabled=both_enabled,
                             model_overrides={}) == "llm.interactive.voice.settings_conflict"
        assert native_result(SET_VOICE_SETTINGS, expected_revision=cleared["revision"], enabled=both_enabled,
                             model_overrides={"speech_to_text": refs["chat"]}) == "llm.interactive.voice.settings_model_unavailable"
        assert native_result(SET_VOICE_SETTINGS, expected_revision=cleared["revision"], enabled=both_enabled,
                             model_overrides={}, owner_person_id="forged") == "llm.interactive.voice.settings_request_invalid"
        active = native(SET_VOICE_SETTINGS, expected_revision=cleared["revision"], enabled=both_enabled, model_overrides={})
        assert native(VOICE_STATUS, **scope)["stt_available"]
        assert native(VOICE_STATUS, **scope)["tts_available"]
        assert dispatch(VOICE_STATUS, scope) == "sidecar.operation_unsupported"
        assert dispatch(GET_VOICE_SETTINGS, {}) == "sidecar.operation_unsupported"
        stop_first = {**scope, "request_id": uuid4().hex}
        assert native(VOICE_DISCARD, **stop_first, operation="text_to_speech")["state"] == "discarded"
        assert native(VOICE_SPEAK, **stop_first, text="verified reply")["state"] == "discarded"
        stop_upload = {**scope, "request_id": uuid4().hex}
        assert native(VOICE_DISCARD, **stop_upload, operation="speech_to_text")["state"] == "discarded"
        assert native_result(VOICE_STAGE_CHUNK, **stop_upload, offset=0, total_bytes=len(disconnected),
            duration_ms=1000, sha256=hashlib.sha256(disconnected).hexdigest(),
            chunk_base64=base64.b64encode(disconnected).decode("ascii")) == "llm.interactive.voice.request_already_admitted"
        invalid = stage(scope, b"bad!" + recording[4:])
        assert native_result(VOICE_TRANSCRIBE, **invalid) == "llm.interactive.voice.recording_invalid"
        assert native(VOICE_DISCARD, **invalid)["state"] == "discarded"
        request = stage(scope, recording)
        assert not seen and "request" not in native(VOICE_STATUS, **other, request_id=request["request_id"])
        assert native(VOICE_TRANSCRIBE, **request)["state"] == "pending"
        complete = wait(request)
        assert complete["state"] == "completed" and complete["text"] == "verified local voice transcription", complete
        assert native(VOICE_TRANSCRIBE, **request) == complete
        assert seen == ["/v1/audio/transcriptions"]
        tts = {**scope, "request_id": uuid4().hex}
        assert native(VOICE_SPEAK, **tts, text="verified reply")["state"] == "pending"
        spoken = wait(tts)
        assert spoken["state"] == "completed" and spoken["mime_type"] == "audio/wav", spoken
        assert base64.b64decode(spoken["audio_base64"]) == speech
        assert native(VOICE_DISCARD, **tts)["state"] == "discarded"
        cancelled = stage(scope, recording)
        block.set()
        assert native(VOICE_TRANSCRIBE, **cancelled)["state"] == "pending"
        assert before_wire.wait(6)
        assert native(VOICE_DISCARD, **cancelled)["state"] == "discarded"
        block.clear()
        release.set()
        assert native(VOICE_TRANSCRIBE, **cancelled)["state"] == "discarded"
        unknown = stage(scope, disconnected)
        assert native(VOICE_TRANSCRIBE, **unknown)["state"] == "pending"
        assert wait(unknown)["state"] == "unknown"
        assert seen == ["/v1/audio/transcriptions", "/v1/audio/speech", "/v1/audio/transcriptions"]
        runtime.stop()
        assert b"verified local voice transcription" not in (roots.data_root / "interactive_voice_receipts.sqlite3").read_bytes()
        runtime = make_runtime()
        runtime.start()
        assert native(GET_VOICE_SETTINGS)["revision"] == active["revision"]
        assert native(VOICE_TRANSCRIBE, **unknown)["state"] == "unknown"
        assert native(VOICE_SPEAK, **stop_first, text="verified reply")["state"] == "discarded"
        assert len(seen) == 3
    finally:
        release.set()
        runtime.stop()
        server.shutdown()
        worker.join(5)
        server.server_close()


def test_ready_update_bypasses_occupied_request_slots():
    received = []
    server = SidecarProtocolServer(lambda *_: pytest.fail("private control reached a public worker"),
        on_channel_state=lambda payload: received.append(payload) or {"state_revision": 3})
    server._active.update({f"busy-{i}": (threading.Event(), threading.current_thread())
                           for i in range(SIDECAR_MAX_IN_FLIGHT)})
    output = BytesIO()
    request = SidecarRequest("state", HOST_CHANNEL_STATE_OPERATION, {}, {"state_revision": 3}, 1024)
    server._start_request(request, _FrameWriter(output))
    assert received == [{"state_revision": 3}]
    frame = json.loads(output.getvalue())
    assert frame["type"] == "result" and frame["payload"] == {"state_revision": 3}


@pytest.fixture
def automatic_channel_capture(tmp_path, monkeypatch):
    roots = WorkbenchRoots.resolve(str(tmp_path / "workbench"), str(ROOT),
        channel_config_root=str(tmp_path / "beichen" / "config" / "llm_core"),
        search_channel_config=str(tmp_path / "beichen" / "search_channels.json"),
        channel_permit_root=str(tmp_path / "system" / "channel-permits"))
    runtime = WorkbenchV2SidecarRuntime(roots, session_token="s" * 64, host_gateway=SidecarHostGateway())
    runtime.start()
    cache = runtime._channel_cache
    search = BeichenSearchChannels(roots.search_channel_config)
    search_state = search.safety_projection(search.read_configuration())
    started, resume = threading.Event(), threading.Event()
    calls, workers, failures = [], [], set()
    launched = Queue()

    def catalog():
        state = cache.fence.current()
        revision = state.catalog_revision
        calls.append(revision)
        if len(calls) == 1:
            started.set()
            assert resume.wait(10)
        if revision in failures:
            raise FurnaceTransportError("furnace.unavailable")
        return {"catalog_generation": revision, "furnace_generation": 1,
                "channel_grants": dict(state.channel_grants), "channels": [{
                    "channel_id": "fixture", "provider_id": "fixture", "adapter": "ollama",
                    "channel_role": "chat", "enabled": True, "max_concurrent": 1, "auth_kind": "none",
                    "native_web_search_enabled": False, "system_managed": False,
                    "credential": None, "protocol": "chat", "options": {"api_variant": "native"},
                    "models": [{"model_id": f"fixture-{revision}", "operations": ["chat"],
                                "capabilities": [], "default_parameters": {}}],
                }]}

    worker = runtime._capture_pending_channel_cache

    def record_worker():
        thread = threading.current_thread()
        workers.append(thread)
        launched.put(thread)
        worker()

    def publish(revision, status="ready"):
        state = {"state_revision": revision, "status": status, "catalog_revision": None,
                 "channel_grants": {}, "search_revision": None, "search_grant": None}
        if status == "ready":
            state.update(catalog_revision=revision, channel_grants={"fixture": "b" * 64}, **search_state)
        return runtime.publish_host_channel_state(state)

    def finish_capture():
        resume.set()
        thread = launched.get(timeout=10)
        thread.join(10)
        assert not thread.is_alive()

    monkeypatch.setattr(runtime._furnace, "catalog", catalog)
    monkeypatch.setattr(runtime, "_capture_pending_channel_cache", record_worker)
    try:
        yield SimpleNamespace(runtime=runtime, cache=cache, publish=publish, started=started,
                              resume=resume, calls=calls, workers=workers,
                              failures=failures, finish_capture=finish_capture)
    finally:
        resume.set()
        for thread in workers:
            thread.join(10)
        runtime.stop()


def test_automatic_channel_capture_drains_only_latest_ready(automatic_channel_capture):
    fixture = automatic_channel_capture
    runtime, cache = fixture.runtime, fixture.cache
    assert fixture.publish(1) == {"state_revision": 1}
    assert fixture.started.wait(10)
    assert fixture.publish(2) == {"state_revision": 2}
    assert fixture.publish(3) == {"state_revision": 3}
    fixture.finish_capture()

    assert fixture.calls == [1, 3] and len(fixture.workers) == 1
    assert cache.status()["catalog_revision"] == 3 and not cache.status()["stale"]
    [channel] = cache.providers.snapshot().channels
    assert channel.channel.models[0].model_id == "fixture-3"
    assert runtime._control_port is not None


@pytest.mark.parametrize("closing", ["recovering", "unavailable", "shutdown"])
def test_automatic_channel_capture_discards_revoked_pending_ready(automatic_channel_capture, closing):
    fixture = automatic_channel_capture
    fixture.publish(1)
    assert fixture.started.wait(10)
    fixture.publish(2)
    if closing == "shutdown":
        fixture.runtime.close_channel_admission()
        with pytest.raises(SharedChannelStateError, match="unavailable"):
            fixture.publish(10)
    else:
        assert fixture.publish(3, status=closing) == {"state_revision": 3}
    fixture.finish_capture()

    status = fixture.cache.status()
    assert status["status"] == ("unavailable" if closing == "shutdown" else closing)
    assert status["refreshed_at_unix_ms"] is None
    assert fixture.calls == [1] and len(fixture.workers) == 1


def test_automatic_channel_capture_does_not_retry_unchanged_failure(automatic_channel_capture):
    fixture = automatic_channel_capture
    fixture.failures.add(1)
    fixture.publish(1)
    assert fixture.started.wait(10)
    fixture.finish_capture()

    assert fixture.calls == [1] and fixture.cache.status()["refreshed_at_unix_ms"] is None
    fixture.publish(2)
    fixture.finish_capture()
    assert fixture.calls == [1, 2] and len(fixture.workers) == 2
    assert fixture.cache.status()["catalog_revision"] == 2 and not fixture.cache.status()["stale"]


def test_recovery_pause_releases_permit_then_resumes_with_unchanged_grant(tmp_path):
    owner = ChannelRegistry(tmp_path / "beichen")
    owner.initialize()
    owner.apply(put(channel()))
    cache = SharedWorkbenchChannelCache(owner.store.config_dir, tmp_path / "search_channels.json")
    owner_state(cache, owner)
    cache.publish(cache.capture())
    chosen = cache.providers.channel_for_dispatch("chat-shared")
    grant = cache.providers.grant_for_dispatch(chosen)
    owner_state(cache, owner, status="recovering")
    waiting, dispatched = threading.Event(), threading.Event()

    def effect():
        waiting.set()
        with cache.fence.effect_permit(owner.store.config_dir, chosen.channel_id, 1, grant, timeout_seconds=2):
            dispatched.set()

    worker = threading.Thread(target=effect)
    worker.start()
    try:
        assert waiting.wait(1) and not dispatched.wait(0.1)
        assert not (owner.store.config_dir / ".channel-permits").exists()
        owner_state(cache, owner)
        assert dispatched.wait(1)
    finally:
        worker.join(3)


def test_ready_ack_does_not_wait_for_an_already_admitted_effect(tmp_path):
    owner = ChannelRegistry(tmp_path / "beichen")
    owner.initialize()
    owner.apply(put(channel()))
    cache = SharedWorkbenchChannelCache(owner.store.config_dir, tmp_path / "search_channels.json")
    owner_state(cache, owner)
    cache.publish(cache.capture())
    chosen = cache.providers.channel_for_dispatch("chat-shared")
    grant = cache.providers.grant_for_dispatch(chosen)
    admitted, release, completed = (threading.Event() for _ in range(3))

    def effect():
        with cache.fence.effect_permit(owner.store.config_dir, chosen.channel_id, 1, grant, timeout_seconds=2):
            admitted.set()
            assert release.wait(2)
            completed.set()

    worker = threading.Thread(target=effect)
    worker.start()
    try:
        assert admitted.wait(1)
        assert owner_state(cache, owner, status="recovering").status == "recovering"
        assert not completed.is_set()
        release.set()
        assert completed.wait(1)
        with pytest.raises(SharedChannelStateError, match="recovering"):
            with cache.fence.effect_permit(owner.store.config_dir, chosen.channel_id, 1, grant, timeout_seconds=0.01):
                pytest.fail("a new effect started while the owner was recovering")
    finally:
        release.set()
        worker.join(3)


def test_revocation_blocks_cached_dispatch_without_refresh_and_late_candidate_is_rejected(tmp_path, monkeypatch):
    owner = ChannelRegistry(tmp_path / "beichen")
    owner.initialize()
    owner.apply(put(channel()))
    cache = SharedWorkbenchChannelCache(owner.store.config_dir, tmp_path / "search_channels.json")
    owner_state(cache, owner)
    cache.publish(cache.capture())
    prior = cache.status()
    chosen = cache.providers.channel_for_dispatch("chat-shared")
    grant = cache.providers.grant_for_dispatch(chosen)
    candidate = cache.capture()
    owner_state(cache, owner, status="recovering")
    owner.apply({"expected_revision": 2, "mutation": {
        "mutation_kind": "clear_credential", "channel_id": "chat-shared", "expected_credential_generation": 1,
    }})
    owner_state(cache, owner)
    monkeypatch.setattr(cache.providers.store, "load_registered_channels",
        lambda: pytest.fail("ordinary Workbench operation read the Beichen channel catalog"))
    with pytest.raises(SharedChannelStateError, match="refresh_changed"):
        cache.publish(candidate)
    assert cache.status()["refreshed_at_unix_ms"] == prior["refreshed_at_unix_ms"]
    assert cache.status()["stale"] and cache.providers.channel_for_dispatch("chat-shared").api_key == SECRET
    with pytest.raises(SharedChannelStateError, match="revoked"):
        with cache.fence.effect_permit(owner.store.config_dir, chosen.channel_id, 1, grant, timeout_seconds=1):
            pytest.fail("a revoked cached key reached a physical effect")


def test_search_revoke_uses_fence_without_reloading_or_falling_back(tmp_path, monkeypatch):
    owner = ChannelRegistry(tmp_path / "beichen")
    owner.initialize()
    path = tmp_path / "search_channels.json"
    search = BeichenSearchChannels(path)
    search.apply({"expected_revision": 0, "mutation_kind": "replace_policy", "backend": "deepseek_api",
                  "default_limit": 5, "request_timeout_seconds": 10.0})
    search.apply({"expected_revision": 1, "mutation_kind": "set_credential", "credential_value": SECRET})
    cache = SharedWorkbenchChannelCache(owner.store.config_dir, path)
    owner_state(cache, owner, search)
    cache.publish(cache.capture())
    search.apply({"expected_revision": 2, "mutation_kind": "replace_policy", "backend": "deepseek_api",
                  "default_limit": 8, "request_timeout_seconds": 12.0})
    owner_state(cache, owner, search)
    with cache.web.execution_permit(cancelled=None, timeout_seconds=1) as config:
        assert cache.web.service_settings(config).default_limit == 5
    search.apply({"expected_revision": 3, "mutation_kind": "clear_credential"})
    owner_state(cache, owner, search)
    monkeypatch.setattr(cache.web._owner, "read_configuration",
                        lambda: pytest.fail("search dispatch reread owner configuration"))
    with pytest.raises(SharedChannelStateError, match="revoked"):
        with cache.web.execution_permit(cancelled=None, timeout_seconds=1):
            pytest.fail("revoked search credential reached a physical effect")
    assert cache.web.freeze_snapshot().backend == "deepseek_api"
