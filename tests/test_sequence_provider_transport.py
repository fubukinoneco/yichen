from __future__ import annotations

import json
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from time import monotonic, sleep

import pytest

from core.llm_core.contracts import EventType, LLMRoute
from core.llm_core.runtime import LLMCoreRuntime
from core.shared.provider_observation import (
    MAX_CAPTURED_MODEL_REQUESTS, ModelHttpExchange, ModelRequestCollector,
    capture_model_requests, observe_model_route,
)
from core.yichen_llm_workbench import contracts as wb
from core.yichen_llm_workbench.runtime import WorkbenchRuntime

from test_runtime import chat_request, terminal_events


@contextmanager
def _chat_server(*, first_retries=False):
    seen = []

    class Endpoint(BaseHTTPRequestHandler):
        def do_POST(self):
            seen.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            if len(seen) == 1 and first_retries:
                body, status = {"error": {"message": "private response body"}}, 503
            else:
                body = {"id": "same-provider-id", "model": "wire-model", "choices": [
                    {"index": 0, "finish_reason": "stop",
                     "message": {"role": "assistant", "content": "private response"}}],
                    "usage": {"prompt_tokens": 11, "completion_tokens": 3}}
                status = 200
            payload = json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def log_message(self, *_):
            pass

    with ThreadingHTTPServer(("127.0.0.1", 0), Endpoint) as server:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}/v1", seen
        finally:
            server.shutdown()
            thread.join(timeout=2)


@pytest.mark.parametrize("budgeted", [False, True])
def test_core_records_actual_sends_after_preflight_and_each_retry(config_dir, budgeted):
    with _chat_server(first_retries=True) as (url, seen):
        path = config_dir / "channels.json"
        config = json.loads(path.read_text(encoding="utf-8"))
        config["channels"] = [{
            "channel_id": "monitor-core", "provider_id": "volcengine", "adapter": "volcengine",
            "channel_role": "chat", "enabled": True, "base_url": url, "auth_kind": "bearer", "api_key": "fixture",
            "models": [{"model_id": "chosen", "provider_model": "wire-model", "operations": ["chat"]}],
            "options": {"api_variant": "openai_chat_completions"},
        }]
        path.write_text(json.dumps(config), encoding="utf-8")
        runtime_path = config_dir / "runtime.json"
        settings = json.loads(runtime_path.read_text(encoding="utf-8"))
        settings["retry"].update(total_timeout_seconds=5 if budgeted else None, max_retries=2,
                                 retry_interval_seconds=0.01)
        runtime_path.write_text(json.dumps(settings), encoding="utf-8")
        runtime = LLMCoreRuntime(config_dir)
        runtime.start()
        admitted = ModelRequestCollector()
        rejected = ModelRequestCollector()
        try:
            with capture_model_requests(rejected):
                refused = runtime.submit(chat_request("no-route"))
            assert terminal_events(runtime, {refused})[-1].event_type == EventType.TASK_FAILED
            assert rejected.seal().requests == () and rejected.seal().complete
            request = chat_request("monitor-core").model_copy(update={
                "route": LLMRoute(channel_id="monitor-core", model_id="chosen")})
            with capture_model_requests(admitted):
                accepted = runtime.submit(request)
            assert terminal_events(runtime, {accepted}, timeout=6)[-1].event_type == EventType.TASK_COMPLETED
            # Same runtime/worker, ordinary parent call: physical send is real
            # but this child cannot get a second resource's/shared main usage.
            unrelated = runtime.submit(request)
            assert terminal_events(runtime, {unrelated})[-1].event_type == EventType.TASK_COMPLETED
        finally:
            runtime.stop()
        receipt = admitted.seal()
        assert receipt.complete and len(receipt.requests) == 2 and len(seen) == 3
        bad, good = receipt.requests
        assert bad.http_status == 503 and bad.outcome == "failed" and bad.total_tokens is None
        assert good.http_status == 200 and good.outcome == "succeeded"
        assert (good.channel_ref, good.model_ref, good.input_tokens, good.output_tokens, good.total_tokens) == (
            "monitor-core", "chosen", 11, 3, None)
        assert good.request_id != bad.request_id and "private" not in receipt.model_dump_json()
        assert admitted.seal() is receipt


def test_workbench_job_rebinds_only_the_admitted_collector():
    with _chat_server() as (url, seen):
        channel = wb.ChannelConfig(channel_id="monitor-wb", provider_id="openai", adapter="openai",
            enabled=True, base_url=url, auth_kind="bearer", api_key="fixture", models=[
                wb.ModelSpec(model_id="chosen", provider_model="wire-model", operations={wb.Operation.CHAT})])
        runtime = WorkbenchRuntime(wb.RuntimeConfig(worker_threads=1), wb.ChannelsConfig(channels=[channel]))
        runtime.start()
        collector = ModelRequestCollector()
        def send(job):
            runtime.submit(wb.JobRequest(job_id=job, step_id="step-1", channel_id="monitor-wb",
                model_id="chosen", operation=wb.Operation.CHAT,
                input={"messages": [{"role": "user", "content": "private prompt"}]}))
            deadline = monotonic() + 3
            while monotonic() < deadline:
                result = runtime.poll(job, "step-1")
                if result["state"] in {"succeeded", "failed", "cancelled"}:
                    return result
                sleep(0.01)
            pytest.fail("provider did not reach a terminal result")
        try:
            with capture_model_requests(collector):
                assert send("exact-child")["state"] == "succeeded"
            assert send("other-parent")["state"] == "succeeded"
        finally:
            runtime.stop()
        (fact,) = collector.seal().requests
        assert len(seen) == 2 and collector.seal().complete
        assert fact.channel_ref == "monitor-wb" and fact.total_tokens is None
        assert fact.input_tokens == 11 and fact.output_tokens == 3
        assert "private" not in collector.seal().model_dump_json()


def test_failed_send_and_overflow_keep_known_facts_without_claiming_complete_usage(monkeypatch):
    from types import SimpleNamespace

    collector = ModelRequestCollector()
    with observe_model_route(collector, "synthetic", "route", "model"):
        for _ in range(MAX_CAPTURED_MODEL_REQUESTS + 1):
            with ModelHttpExchange("POST") as exchange:
                trace = exchange.options["extensions"]["trace"]
                trace("http11.send_request_headers.started", {"request": SimpleNamespace(method=b"CONNECT")})
                trace("http11.send_request_headers.started", {"request": SimpleNamespace(method=b"POST")})
    evidence = collector.seal()
    assert not evidence.complete and len(evidence.requests) == MAX_CAPTURED_MODEL_REQUESTS
    assert all(fact.outcome == "unknown" and fact.total_tokens is None for fact in evidence.requests)

    isolated = ModelRequestCollector()
    def unavailable(*_):
        raise RuntimeError("observer exception")
    monkeypatch.setattr(isolated, "_begin", unavailable)
    with observe_model_route(isolated, "synthetic", "route", "model"):
        with ModelHttpExchange("POST") as exchange:
            exchange.received(200)
            exchange.report({"input_tokens": 1, "total_tokens": 8})
    assert not isolated.seal().complete and isolated.seal().requests == ()


def test_repeated_transport_send_never_reuses_previous_response_counters():
    from types import SimpleNamespace

    collector = ModelRequestCollector()
    with observe_model_route(collector, "synthetic", "route", "model"):
        with ModelHttpExchange("POST") as exchange:
            trace = exchange.options["extensions"]["trace"]
            info = {"request": SimpleNamespace(method=b"POST")}
            trace("http11.send_request_headers.started", info)
            exchange.received(200)
            exchange.report({"total_tokens": 11})
            trace("http11.send_request_headers.started", info)
    first, second = collector.seal().requests
    assert first.request_id != second.request_id and first.total_tokens == 11
    assert second.outcome == "unknown" and second.http_status is None and second.total_tokens is None
    assert not collector.seal().complete
