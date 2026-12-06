from __future__ import annotations

import json
import threading
import traceback
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from pathlib import Path
from unittest.mock import patch

import httpx
import pytest

from core.llm_core import runtime as runtime_module
from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import LLMRequest
from core.llm_core.remote_call.base import ProviderError
from core.llm_core.remote_call.http_transport import HttpTransport, provider_request_timeout
from core.llm_core.remote_call.providers.openai import adapter as openai_module
from tests.fixtures.beichen_bounded_provider_runtime import (
    FixtureError, Limits, ReadOnlySourceStore, build_runtime,
)

SECRET = "sk-test-bounded"


def source_config(tmp_path, **updates):
    root = tmp_path / "source"
    root.mkdir()
    channel = {"channel_id": "fixture_volc", "provider_id": "volcengine",
               "adapter": "volcengine", "channel_role": "chat", "enabled": True,
               "auth_kind": "bearer", "api_key": SECRET,
               "base_url": "https://fixture.invalid/v1",
               "options": {"api_variant": "openai_chat_completions"},
               "models": [{"model_id": "fixture_model", "provider_model": "fixture_model",
                           "operations": ["chat"], "capabilities": ["tool_calling"]}]}
    channel.update(updates)
    (root / "channels.json").write_text(json.dumps({"channels": [channel]}), encoding="utf-8")
    return root


def request(run="run-1", **updates):
    payload = {"route": {"channel_id": "fixture_volc", "model_id": "fixture_model"},
               "operation": "chat", "trace_id": run,
               "input": {"messages": [{"role": "user", "content": [{"type": "text", "text": "Synthetic"}]}]}}
    payload.update(updates)
    return LLMRequest.model_validate(payload)


def mock_runtime(tmp_path, limits=Limits(), *, handler=None):
    calls = []
    def receive(http_request):
        calls.append(json.loads(http_request.content))
        assert http_request.headers["Authorization"] == "Bearer " + SECRET
        if handler is not None:
            return handler(http_request)
        return httpx.Response(200, json={"id": "fake-response", "choices": [{
            "message": {"role": "assistant", "content": "SYNTHETIC_OK"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 12, "completion_tokens": 5, "total_tokens": 17}})
    source = source_config(tmp_path)
    with patch.object(openai_module, "HttpTransport",
                      lambda **kwargs: HttpTransport(**kwargs, transport=httpx.MockTransport(receive))):
        runtime, guard = build_runtime(source, tmp_path / "owned", "fixture_volc", "fixture_model", limits)
    return runtime, guard, calls


def assert_no_secret(root: Path, captured=""):
    assert SECRET not in captured
    for path in root.rglob("*"):
        if path.is_file():
            assert SECRET.encode() not in path.read_bytes(), path.name


def test_original_adapter_cap_and_readonly_configuration(tmp_path, capsys):
    original_store = runtime_module.ConfigStore
    runtime, guard, calls = mock_runtime(tmp_path)
    try:
        assert runtime_module.ConfigStore is original_store
        before = (tmp_path / "source" / "channels.json").read_bytes()
        result = runtime.manager.execute(request())
        assert result.usage.output_tokens == 5
        assert calls[0]["max_tokens"] == 1000
        assert runtime.runtime_config.retry.max_retries == 0
        assert runtime.runtime_config.retry.max_reconnects == 0
        assert guard.snapshot()["attempt_reservations"] == 1
        assert (tmp_path / "source" / "channels.json").read_bytes() == before
        with pytest.raises(FixtureError, match="source_write_refused"):
            runtime.config_store.replace_channels(runtime.channels_config)
        with pytest.raises(FixtureError, match="runtime_restart_refused"):
            runtime.full_restart()
        output = capsys.readouterr()
        assert_no_secret(tmp_path / "owned", output.out + output.err + json.dumps(guard.snapshot()))
    finally:
        runtime.manager.close()


@pytest.mark.parametrize("migration", [False, True])
def test_loader_validates_or_reconciles_roles_without_writing_source(tmp_path, migration):
    source = source_config(tmp_path)
    path = source / "channels.json"
    data = json.loads(path.read_text())
    if migration:
        del data["channels"][0]["channel_role"]
    else:
        data["channels"][0]["models"][0]["model_id"] = SECRET + " invalid"
    path.write_text(json.dumps(data), encoding="utf-8")
    before = path.read_bytes()
    original_store = runtime_module.ConfigStore
    if migration:
        runtime, _ = build_runtime(source, tmp_path / "owned", "fixture_volc", "fixture_model")
        try:
            assert runtime.channels_config.channels[0].channel_role == "chat"
        finally:
            runtime.manager.close()
    else:
        with pytest.raises(FixtureError, match="fixture.source_or_route_invalid") as error:
            build_runtime(source, tmp_path / "owned", "fixture_volc", "fixture_model")
        assert SECRET not in "".join(traceback.format_exception(error.value))
    assert path.read_bytes() == before
    assert runtime_module.ConfigStore is original_store


def test_source_all_write_sinks_are_guarded(tmp_path):
    source = source_config(tmp_path)
    store = ReadOnlySourceStore(source)
    before = (source / "channels.json").read_bytes()
    for method in (store._write_model, store._write_raw_json, store.copy_template_directory):
        with pytest.raises(FixtureError, match="source_write_refused"):
            method(source / "channels.json", {"api_key": SECRET})
    assert (source / "channels.json").read_bytes() == before


@pytest.mark.parametrize("scope", ["default_catalog", "foreign_permits", "foreign_configuration"])
def test_owned_store_refuses_runtime_scope_expansion(tmp_path, monkeypatch, scope):
    original_runtime = runtime_module.LLMCoreRuntime
    foreign = tmp_path / "not-owned"

    def runtime_with_extra_scope(config_dir):
        if scope == "default_catalog":
            return original_runtime(config_dir, channels_default_available=True)
        if scope == "foreign_permits":
            return original_runtime(config_dir, channel_permit_root=foreign)
        return original_runtime(foreign)

    monkeypatch.setattr(runtime_module, "LLMCoreRuntime", runtime_with_extra_scope)
    with pytest.raises(FixtureError, match="fixture.runtime_construct_failed") as error:
        build_runtime(source_config(tmp_path), tmp_path / "owned", "fixture_volc", "fixture_model")
    assert isinstance(error.value.__context__, FixtureError)
    assert str(error.value.__context__) == "fixture.owned_store_scope_refused"
    assert not foreign.exists()


def test_fifth_and_thirteenth_calls_never_reach_transport(tmp_path):
    runtime, guard, calls = mock_runtime(tmp_path)
    try:
        for run in ("run-1", "run-2", "run-3"):
            for _ in range(4):
                runtime.manager.execute(request(run))
            with pytest.raises(ProviderError):
                runtime.manager.execute(request(run))
        with pytest.raises(ProviderError):
            runtime.manager.execute(request("run-4"))
        assert len(calls) == 12
        assert guard.snapshot()["attempt_reservations"] == 12
    finally:
        runtime.manager.close()


def test_parallel_reservation_is_atomic(tmp_path):
    runtime, guard, calls = mock_runtime(tmp_path)
    def attempt(_):
        try:
            runtime.manager.execute(request())
        except ProviderError:
            return False
        return True
    try:
        with ThreadPoolExecutor(max_workers=8) as executor:
            results = list(executor.map(attempt, range(8)))
        assert sum(results) == 4
        assert len(calls) == 4
    finally:
        runtime.manager.close()


@pytest.mark.parametrize("kind", ["route", "deadline", "bytes", "output", "stream", "options"])
def test_rejections_precede_dispatch(tmp_path, kind):
    limits = Limits()
    if kind == "bytes":
        limits = replace(limits, input_bytes_per_call=1)
    if kind == "output":
        limits = replace(limits, output_total=999)
    runtime, guard, calls = mock_runtime(tmp_path, limits)
    value = request()
    if kind == "route":
        value = request(route={"channel_id": "another", "model_id": "fixture_model"})
    if kind == "deadline":
        guard._start -= limits.batch_seconds + 1
    if kind == "stream":
        value = request(stream=True)
    if kind == "options":
        value = request(parameters={"provider_options": {"web_search_options": {}}})
    try:
        with pytest.raises(ProviderError):
            runtime.manager.execute(value)
        assert calls == []
    finally:
        runtime.manager.close()


def test_provider_error_is_sanitized_and_batch_stops(tmp_path, capsys):
    def fail(_):
        raise RuntimeError(SECRET)
    runtime, guard, calls = mock_runtime(tmp_path, handler=fail)
    try:
        with pytest.raises(ProviderError, match="fixture.provider_failed"):
            runtime.manager.execute(request())
        with pytest.raises(ProviderError, match="fixture.batch_stopped"):
            runtime.manager.execute(request())
        assert len(calls) == 1
        output = capsys.readouterr()
        assert_no_secret(tmp_path / "owned", output.out + output.err)
    finally:
        runtime.manager.close()


def test_upstream_cancellation_is_not_masked(tmp_path):
    runtime, guard, calls = mock_runtime(tmp_path)
    try:
        with provider_request_timeout(10, cancellation_check=lambda: True):
            with pytest.raises(ProviderError, match="fixture.provider_failed"):
                runtime.manager.execute(request())
        assert calls == []
    finally:
        runtime.manager.close()


def test_attempt_guard_preserves_native_pre_dispatch_admission(tmp_path):
    runtime, _, calls = mock_runtime(tmp_path)
    admissions = []

    def refuse():
        admissions.append(True)
        raise RuntimeError("admission refused")

    try:
        with pytest.raises(ProviderError, match="fixture.provider_failed"):
            runtime.manager.execute(request(), before_call=refuse)
        assert admissions == [True]
        assert calls == []
    finally:
        runtime.manager.close()


def test_owned_application_uses_real_runner_gateway_and_adapter(tmp_path, capsys):
    from tools.diagnostics.beichen_synthetic_provider_batch import run_checkpoint
    runtime, guard, calls = mock_runtime(tmp_path, Limits(calls=4, runs=1))
    try:
        report = run_checkpoint(runtime, guard, tmp_path / "owned", "fixture_volc", "fixture_model", "smoke")
        assert report["run_status"] == "completed"
        assert len(calls) == 1
        assert report["budget"]["attempt_reservations"] == 1
        output = capsys.readouterr()
        assert_no_secret(tmp_path / "owned", output.out + output.err + json.dumps(report))
    finally:
        runtime.manager.close()
