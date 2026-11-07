from __future__ import annotations

import json
import io
import threading
from pathlib import Path
from types import SimpleNamespace

import httpx
import pytest

from core.llm_core.config_store import ConfigStore
from core.shared.model_connection_test import ConnectionTestUnavailable, ModelConnectionTester
from core.llm_core.contracts import RuntimeConfig
from core.llm_core.remote_call.http_transport import HttpTransport
from core.llm_core.remote_call.base import ProviderResult
from core.beichen_hub import model_connection_test as native_probe
from core.beichen_hub.native_frontend import NativePseudoFrontend
from core.yichen_llm_workbench.providers import ProviderClient
from core.yichen_llm_workbench.v2 import provider_connection_test as workbench_probe
from core.yichen_llm_workbench.v2.config import atomic_write_json
from core.yichen_llm_workbench.v2.provider_management import ProviderCatalogAuthority


def _channel(role="chat", operation="chat", **extra):
    return {"channel_id": "saved", "provider_id": "openai", "adapter": "openai",
            "channel_role": role, "enabled": False, "base_url": "https://example.invalid/v1",
            "auth_kind": "bearer", "api_key": "private-test-key", "options": {},
            "models": [{"model_id": "model", "provider_model": "user-model",
                        "operations": [operation], "capabilities": [], "default_parameters": {}}], **extra}


def _native(tmp_path, channel):
    store = ConfigStore(tmp_path, channels_default_available=True)
    atomic_write_json(store.channels_path, {"channels": [channel]})
    return SimpleNamespace(llm_core_runtime=SimpleNamespace(config_store=store, runtime_config=RuntimeConfig()),
                           _llm_channel_credential_ready=lambda value: bool(value.api_key) or value.auth_kind == "none")


def _workbench(tmp_path, role="chat", operation="chat"):
    channel = _channel(role, operation)
    if role == "vision":
        channel["models"][0]["capabilities"] = ["vision_input"]
    authority = ProviderCatalogAuthority(tmp_path, _allow_unconfigured=True)
    authority.credential_store.bootstrap_legacy_catalogs(
        channels_payload={"schema_version": "1.0", "channels": [channel]},
        search_payload={"schema_version": "1.0", "backend": "local_no_api", "api_key": ""},
    )
    authority.initialize()
    return authority


def test_native_legacy_flag_is_memory_only_and_writes_preserve_other_rows(tmp_path):
    raw = {"channels": [_channel(), _channel(channel_id="other", base_url="https://other.invalid", api_key="other-key")]}
    path = tmp_path / "channels.json"
    atomic_write_json(path, raw)
    before = path.read_bytes()
    store = ConfigStore(tmp_path, channels_default_available=True)
    loaded = store.load_channels()
    assert all(channel.enabled for channel in loaded.channels)
    assert path.read_bytes() == before
    assert not any(channel.enabled for channel in ConfigStore(tmp_path).load_channels().channels)
    first = loaded.channels[0].model_copy(update={"max_concurrent": 2})
    store.update_channel("saved", first)
    saved = json.loads(path.read_text(encoding="utf-8"))
    assert saved["channels"][1]["enabled"] is False
    assert saved["channels"][1]["base_url"] == "https://other.invalid"
    assert saved["channels"][1]["api_key"] == "other-key"


def test_workbench_legacy_flag_becomes_candidate_without_catalog_rewrite(tmp_path):
    authority = _workbench(tmp_path)
    before = authority.channels_path.read_bytes()
    snapshot = authority.snapshot()
    assert snapshot.channels[0].channel.enabled is False
    assert snapshot.has_enabled_chat_routes
    catalog = snapshot.route_catalog()
    assert catalog.channels[0].enabled is True
    assert catalog.routes[0].model_id == "model"
    assert authority.channels_path.read_bytes() == before


def test_default_availability_keeps_quarantine_but_recognizes_configured_remote_model(tmp_path):
    store = ConfigStore(tmp_path, channels_default_available=True)
    raw = {"channels": [
        _channel(channel_id="missing", options={"configuration_state": "missing_model"}),
        _channel(channel_id="quarantined", options={"configuration_state": "unavailable"}),
        _channel(channel_id="empty", models=[]),
    ]}
    atomic_write_json(store.channels_path, raw)
    before = store.channels_path.read_bytes()
    by_id = {item.channel_id: item for item in store.load_channels().channels}
    assert by_id["missing"].enabled is True
    assert by_id["quarantined"].enabled is False
    assert by_id["empty"].enabled is False
    assert store.channels_path.read_bytes() == before


@pytest.mark.parametrize(("role", "operation", "path", "response"), [
    ("chat", "chat", "/v1/chat/completions", {"choices": [{"message": {"role": "assistant", "content": "OK"}, "finish_reason": "stop"}]}),
    ("vision", "chat", "/v1/chat/completions", {"choices": [{"message": {"role": "assistant", "content": "OK"}, "finish_reason": "stop"}]}),
    ("embedding", "embedding", "/v1/embeddings", {"data": [{"embedding": [0.1, 0.2], "index": 0}]}),
    ("rerank", "rerank", "/v1/rerank", {"results": [{"index": 0, "relevance_score": 1}]}),
])
def test_workbench_uses_real_provider_wire_and_discards_content(tmp_path, monkeypatch, role, operation, path, response):
    authority = _workbench(tmp_path, role, operation)
    calls = []

    def respond(request):
        calls.append(request)
        assert request.url.path == path
        assert request.headers["Authorization"] == "Bearer private-test-key"
        body = json.loads(request.content)
        assert body["model"] == "user-model"
        assert "tools" not in body and "enable_search" not in body
        return httpx.Response(200, json=response)

    monkeypatch.setattr(workbench_probe, "ProviderClient", lambda channel, runtime: ProviderClient(channel, runtime, transport=httpx.MockTransport(respond)))
    before = authority.channels_path.read_bytes()
    result = ModelConnectionTester().run({"channel_id": "saved", "model_id": "model"},
        lambda channel, model: workbench_probe.prepare_provider_connection_test(authority, channel, model))
    assert result["status"] == "success", result
    assert result["operation"] == operation
    assert len(calls) == 1
    assert "private-test-key" not in json.dumps(result)
    assert "choices" not in result and "text" not in result
    assert authority.channels_path.read_bytes() == before


@pytest.mark.parametrize(("role", "operation"), [("text_to_speech", "text_to_speech"), ("speech_to_text", "speech_to_text"), ("image_generation", "image_generation"), ("video_generation", "video_generation")])
def test_workbench_non_text_probes_are_honestly_unsupported(tmp_path, monkeypatch, role, operation):
    authority = _workbench(tmp_path, role, operation)
    monkeypatch.setattr(workbench_probe, "ProviderClient", lambda *args, **kwargs: pytest.fail("unsupported test must not dispatch"))
    result = ModelConnectionTester().run({"channel_id": "saved", "model_id": "model"},
        lambda channel, model: workbench_probe.prepare_provider_connection_test(authority, channel, model))
    assert result["status"] == "unsupported"


@pytest.mark.parametrize(("role", "operation", "expected"), [("chat", "chat", "chat"), ("vision", "image_understanding", "chat"), ("stt", "speech_to_text", "speech_to_text"), ("tts", "text_to_speech", "text_to_speech")])
def test_native_reuses_adapter_with_correct_type_and_ephemeral_artifacts(tmp_path, monkeypatch, role, operation, expected):
    app = _native(tmp_path, _channel(role, operation))
    requests = []
    artifacts = []
    original = native_probe.LLMManager

    class Manager(original):
        def _create_adapter(self, channel):
            adapter = super()._create_adapter(channel)
            artifacts.append(adapter.artifacts.artifact_dir)

            if expected == "chat":
                def response(request):
                    requests.append(request)
                    assert request.url.path == "/v1/chat/completions"
                    return httpx.Response(200, json={"choices": [{"message": {"role": "assistant", "content": "OK"}, "finish_reason": "stop"}]})
            elif expected == "speech_to_text":
                def response(request):
                    requests.append(request)
                    assert request.url.path == "/v1/audio/transcriptions"
                    assert b"connection-test.wav" in request.content and b"RIFF" in request.content
                    return httpx.Response(200, json={"text": ""})
            else:
                def response(request):
                    requests.append(request)
                    assert request.url.path == "/v1/audio/speech"
                    assert json.loads(request.content)["input"] == "OK"
                    return httpx.Response(200, content=b"ID3test-audio", headers={"Content-Type": "audio/mpeg"})
            adapter.transport.close()
            adapter.transport = HttpTransport(base_url=channel.base_url,
                headers={"Authorization": "Bearer " + channel.api_key}, timeout_seconds=30,
                transport=httpx.MockTransport(response))
            return adapter

    monkeypatch.setattr(native_probe, "LLMManager", Manager)
    result = ModelConnectionTester().run({"channel_id": "saved", "model_id": "model"},
        lambda channel, model: native_probe.prepare_model_connection_test(app, channel, model))
    assert result["status"] == "success", result
    assert result["operation"] == expected
    assert len(requests) == 1
    assert all(not path.exists() for path in artifacts)
    persisted = json.loads(app.llm_core_runtime.config_store.channels_path.read_text(encoding="utf-8"))
    assert persisted["channels"][0]["enabled"] is False
    assert persisted["channels"][0]["models"][0]["operations"] == [operation]


def test_timeout_holds_duplicate_fence_until_worker_finishes_and_redacts_errors():
    tester = ModelConnectionTester(timeout_seconds=0.02)
    release = threading.Event()
    calls = []
    def prepare(channel, model):
        def call():
            calls.append((channel, model))
            release.wait(2)
            raise RuntimeError("raw provider error private-secret-key")
        return "chat", call
    payload = {"channel_id": "saved", "model_id": "model"}
    result = tester.run(payload, prepare)
    assert result["status"] == "timeout"
    assert tester.run(payload, prepare)["status"] == "busy"
    assert len(calls) == 1
    release.set()
    assert tester._in_flight.acquire(timeout=1)
    tester._in_flight.release()
    result = tester.run(payload, lambda *_: ("chat", lambda: (_ for _ in ()).throw(RuntimeError("private-secret"))))
    assert result["status"] == "failed"
    assert "private-secret" not in json.dumps(result)


def test_native_silent_stt_does_not_accept_missing_transcription_field(tmp_path, monkeypatch):
    app = _native(tmp_path, _channel("stt", "speech_to_text"))
    monkeypatch.setattr(native_probe, "LLMManager", lambda *args: SimpleNamespace(
        execute=lambda request: ProviderResult(data={"text": "", "provider": {}}), close=lambda: None))
    result = ModelConnectionTester().run({"channel_id": "saved", "model_id": "model"},
        lambda channel, model: native_probe.prepare_model_connection_test(app, channel, model))
    assert result["status"] == "failed" and result["code"] == "response_invalid"


def test_workbench_provider_error_body_never_crosses_settings_boundary(tmp_path, monkeypatch):
    authority = _workbench(tmp_path)
    calls = []
    def respond(request):
        calls.append(request)
        return httpx.Response(401, json={"error": {"message": "private-test-key raw vendor endpoint details"}})
    monkeypatch.setattr(workbench_probe, "ProviderClient", lambda channel, runtime: ProviderClient(channel, runtime, transport=httpx.MockTransport(respond)))
    result = ModelConnectionTester().run({"channel_id": "saved", "model_id": "model"},
        lambda channel, model: workbench_probe.prepare_provider_connection_test(authority, channel, model))
    assert len(calls) == 1
    assert result["status"] == "failed"
    assert "private-test-key" not in json.dumps(result) and "raw vendor" not in json.dumps(result)


def test_bad_selector_and_unsupported_operation_never_dispatch():
    tester = ModelConnectionTester()
    for payload in [{"channel_id": "a", "model_id": "b", "api_key": "secret"}, {"channel_id": "a", "model_id": ""}]:
        assert tester.run(payload, lambda *_: pytest.fail("invalid selectors"))["code"] == "request_invalid"
    def unsupported(*_):
        raise ConnectionTestUnavailable("operation_unsupported", unsupported=True)
    assert tester.run({"channel_id": "a", "model_id": "b"}, unsupported)["status"] == "unsupported"


def test_native_test_api_keeps_token_origin_and_local_management_boundaries(monkeypatch):
    frontend = object.__new__(NativePseudoFrontend)
    frontend.host = "127.0.0.1"
    frontend.access_token = "private-embed-token"
    frontend.application = object()
    frontend._model_connection_tester = ModelConnectionTester()
    responses = []
    frontend._json = lambda handler, payload, status=200, **kwargs: responses.append((payload, status))
    calls = []
    monkeypatch.setattr(native_probe, "prepare_model_connection_test", lambda *args: ("chat", lambda: calls.append(True)))

    def request(headers=None, peer="127.0.0.1", query="", extra=None):
        data = json.dumps({"channel_id": "saved", "model_id": "model", **(extra or {})}).encode()
        return SimpleNamespace(path="/api/llm/models/test" + query, client_address=(peer, 123),
            headers={"Content-Type": "application/json", "X-Yichen-Embed-Token": frontend.access_token,
                     "Host": "127.0.0.1:8765", "Content-Length": str(len(data)), **(headers or {})}, rfile=io.BytesIO(data))

    frontend._dispatch(request({"X-Yichen-Embed-Token": "wrong"}), "POST")
    assert responses[-1][1] == 401 and not calls
    frontend._dispatch(request({"Origin": "https://evil.invalid"}), "POST")
    assert responses[-1][1] == 403 and not calls
    frontend._dispatch(request(peer="192.0.2.1"), "POST")
    assert responses[-1][1] == 403 and not calls
    frontend._dispatch(request(extra={"api_key": "injected-secret"}), "POST")
    assert responses[-1][0]["code"] == "request_invalid" and not calls
    frontend._dispatch(request(query="?endpoint=https://evil.invalid"), "POST")
    assert responses[-1][1] == 400 and not calls
    frontend._dispatch(request(), "POST")
    assert responses[-1][0]["status"] == "success" and len(calls) == 1
    assert "injected-secret" not in json.dumps(responses)
