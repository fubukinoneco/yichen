from __future__ import annotations

import asyncio
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextvars import ContextVar
from http.server import BaseHTTPRequestHandler, HTTPServer
from types import SimpleNamespace

import httpx
import pytest

from core.llm_core.remote_call import http_transport
from core.llm_core.remote_call.base import ProviderError
from core.llm_core.remote_call.http_transport import (
    HttpTransport,
    provider_request_timeout,
)
from core.shared.provider_observation import ModelRequestCollector, observe_model_route


@pytest.fixture
def clients(monkeypatch):
    sync_clients = []
    async_clients = []
    original_sync = httpx.Client
    original_async = httpx.AsyncClient

    class SyncClient(original_sync):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            self.close_count = 0
            sync_clients.append(self)

        def close(self):
            self.close_count += 1
            super().close()

    class AsyncClient(original_async):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            self.owner_thread = threading.current_thread()
            self.owner_loop = asyncio.get_running_loop()
            self.close_count = 0
            async_clients.append(self)

        async def aclose(self):
            assert threading.current_thread() is self.owner_thread
            assert asyncio.get_running_loop() is self.owner_loop
            self.close_count += 1
            await super().aclose()

    monkeypatch.setattr(httpx, "Client", SyncClient)
    monkeypatch.setattr(httpx, "AsyncClient", AsyncClient)
    return sync_clients, async_clients


def make_transport(handler, **kwargs):
    return HttpTransport(
        base_url="https://example.test",
        headers={"X-Static": "initial"},
        timeout_seconds=2,
        transport=httpx.MockTransport(handler),
        **kwargs,
    )


def bounded_request(transport, path="/", *, cancel=None, timeout=2):
    with provider_request_timeout(timeout, cancellation_check=cancel):
        return transport.request_json("GET", path)


def assert_stopped(client):
    assert client.close_count == 1
    assert not client.owner_thread.is_alive()
    assert client.owner_loop.is_closed()


def test_owner_nonstream_preserves_generation_wait_and_enforces_decoded_response_limit():
    sends = []
    limit = 1024 * 1024

    async def handler(request):
        sends.append(request.url.path)
        assert request.extensions["timeout"]["connect"] == 0.02
        assert request.extensions["timeout"]["read"] > 0.5
        await asyncio.sleep(0.08)
        if request.url.path == "/ok":
            assert len(request.content) > (512 << 10)
            return httpx.Response(200, json={"text": "x" * (limit - 100)})
        return httpx.Response(200, content=b"x" * (limit + 1))

    transport = make_transport(handler)
    try:
        with provider_request_timeout(1, owner_read_deadline=True, owner_io_timeout=0.02, owner_response_limit=limit):
            result = transport.request_json("POST", "/ok", json_body={"prompt": "x" * (limit - 100)})
            assert len(result["text"]) == limit - 100
        with provider_request_timeout(1, owner_read_deadline=True, owner_io_timeout=0.02, owner_response_limit=limit):
            with pytest.raises(ProviderError) as failure:
                transport.request_json("POST", "/over-limit")
        assert failure.value.error.code == "furnace.response_capacity"
        assert sends == ["/ok", "/over-limit"]
    finally:
        transport.close()


@pytest.mark.parametrize("timeout, expected_deadline", [(None, 5.0), (4.0, 5.0), (1.0, 3.0)])
def test_private_approval_transport_budget_keeps_absolute_deadline(monkeypatch, timeout, expected_deadline):
    # Four seconds remaining at t=1 must not extend the cutoff when entered at t=2.
    monkeypatch.setattr(http_transport, "time", SimpleNamespace(monotonic=lambda: 2.0))
    with provider_request_timeout(timeout, approval_deadline=5.0):
        assert http_transport.current_provider_request_budget().deadline == expected_deadline


@pytest.mark.parametrize("child_start", [1.0, 2.0], ids=["before-cutoff", "at-cutoff"])
def test_private_approval_checks_absolute_deadline_when_owner_child_starts(monkeypatch, child_start):
    deadline = 2.0
    clock = 0.0
    child_entries, stream_entries = [], []
    monkeypatch.setattr(http_transport, "time", SimpleNamespace(monotonic=lambda: clock))
    transport = make_transport(lambda _: httpx.Response(200, json={"decision": "approve"}))
    original_child = transport._bounded_owner_response
    original_stream = httpx.AsyncClient.stream

    async def resume_child(*args, **kwargs):
        nonlocal clock
        child_entries.append(clock)
        clock = child_start
        return await original_child(*args, **kwargs)

    def enter_stream(client, *args, **kwargs):
        stream_entries.append(clock)
        return original_stream(client, *args, **kwargs)

    monkeypatch.setattr(transport, "_bounded_owner_response", resume_child)
    monkeypatch.setattr(httpx.AsyncClient, "stream", enter_stream)
    try:
        with provider_request_timeout(None, owner_read_deadline=True, owner_response_limit=65536,
                                      approval_deadline=deadline):
            if child_start < deadline:
                assert transport.request_json("POST", "/review") == {"decision": "approve"}
                assert stream_entries == [child_start]
            else:
                with pytest.raises(ProviderError) as failure:
                    transport.request_json("POST", "/review")
                assert failure.value.error.code == "QUEUE-003"
                assert failure.value.error.details["timeout_subtype"] == "total_budget"
                assert stream_entries == []
        assert child_entries == [0.0]
    finally:
        transport.close()


@pytest.mark.parametrize("stop, code", [(None, None), ("cancel", "TASK-CANCELLED"), ("deadline", "QUEUE-003")])
def test_owner_nonstream_checks_budget_before_delivering_received_response(monkeypatch, stop, code):
    sends, statuses = [], []
    cancel = threading.Event()
    clock = 0.0
    monkeypatch.setattr(http_transport, "time", SimpleNamespace(monotonic=lambda: clock))
    received = http_transport.ModelHttpExchange.received

    def count_status(exchange, status):
        statuses.append(status)
        received(exchange, status)

    monkeypatch.setattr(http_transport.ModelHttpExchange, "received", count_status)

    async def handler(request):
        nonlocal clock
        sends.append((request.method, request.url.path))
        if stop == "cancel":
            cancel.set()
        elif stop == "deadline":
            clock = 2.0
        return httpx.Response(200, json={"decision": "approve"})

    transport = make_transport(handler)
    collector = ModelRequestCollector()
    try:
        with observe_model_route(collector, "test", "route", "model"), provider_request_timeout(
            2, cancellation_check=cancel.is_set, owner_read_deadline=True, owner_response_limit=65536,
        ):
            if code is None:
                assert transport.request_json("POST", "/review") == {"decision": "approve"}
            else:
                with pytest.raises(ProviderError) as failure:
                    transport.request_json("POST", "/review")
                assert failure.value.error.code == code
        collection = collector.seal()
        fact, = collection.requests
        assert collection.complete and fact.http_status == 200
        assert fact.outcome == ("succeeded" if code is None else "failed")
        assert sends == [("POST", "/review")] and statuses == [200]
    finally:
        transport.close()


@pytest.mark.parametrize("stop", ["first_output", "total_budget", "cancel"])
def test_owner_stream_has_absolute_deadline_and_cancellation_even_while_receiving(stop):
    sends = []
    cancel, closed, reading = threading.Event(), threading.Event(), threading.Event()

    class Body(httpx.AsyncByteStream):
        async def __aiter__(self):
            for _ in range(100):
                reading.set()
                await asyncio.sleep(0.04)
                yield b"partial"

        async def aclose(self):
            closed.set()

    async def handler(request):
        sends.append(request.url.path)
        return httpx.Response(200, stream=Body())

    def cancel_during_read():
        if reading.wait(2):
            cancel.set()

    transport = make_transport(handler)
    canceller = threading.Thread(target=cancel_during_read) if stop == "cancel" else None
    last_progress = None
    if canceller is not None:
        canceller.start()
    try:
        total = 2 if stop == "cancel" else 0.35
        with provider_request_timeout(total, cancellation_check=cancel.is_set, owner_read_deadline=True,
                                      owner_io_timeout=0.18):
            with pytest.raises(ProviderError) as failure:
                with transport.bounded_event_body("/sse", json_body={}, timeout_seconds=2,
                                                  stream_progress_ns=lambda: last_progress) as (body, _):
                    for _ in body:
                        if stop == "total_budget":
                            last_progress = time.monotonic_ns()
        error = failure.value.error
        if stop == "cancel":
            assert error.code == "TASK-CANCELLED"
        else:
            assert error.code == "QUEUE-003" and error.details["timeout_subtype"] == "total_budget"
            assert error.details["diagnostic_provider_phase"] == (
                "stream_waiting_output" if stop == "first_output" else "stream_after_output")
            assert error.details["diagnostic_http_status"] == 200
        assert closed.is_set() and sends == ["/sse"]
    finally:
        if canceller is not None:
            canceller.join(timeout=3)
        transport.close()


def test_owner_stream_closes_late_response_even_if_no_reader_is_created(monkeypatch):
    closed = threading.Event()

    class LateHeaders(httpx.AsyncByteStream):
        async def __aiter__(self):
            pytest.fail("a timed-out response must not be read")
            yield b""

        async def aclose(self):
            closed.set()

    transport = make_transport(lambda _: httpx.Response(200, stream=LateHeaders()))

    async def finish_after_deadline(action, budget):
        await action()
        raise transport._total_budget_error()

    monkeypatch.setattr(transport, "_await_stream_io", finish_after_deadline)
    try:
        with provider_request_timeout(2, owner_read_deadline=True):
            with pytest.raises(ProviderError, match="total timeout budget"):
                with transport.bounded_event_body("/sse", json_body={}, timeout_seconds=2,
                                                  stream_progress_ns=lambda: None):
                    pytest.fail("a timed-out response must not be delivered")
        assert closed.is_set()
    finally:
        transport.close()


def test_unused_generations_are_lazy_and_closed_transport_never_reopens(clients):
    transport = make_transport(lambda request: httpx.Response(200, json={}))
    transport.reconnect()
    transport.reconnect()
    transport.close()
    transport.close()
    transport.reconnect()
    assert clients == ([], [])
    for request in (lambda: transport.request_json("GET", "/"),
                    lambda: bounded_request(transport)):
        with pytest.raises(ProviderError) as raised:
            request()
        assert raised.value.error.code == "REMOTE-005"
    assert clients == ([], [])


def test_budget_calls_reuse_one_loop_client_and_refresh_dynamic_headers(clients):
    credential = {"value": "first"}
    observed = []

    async def handler(request):
        observed.append((asyncio.get_running_loop(), threading.current_thread()))
        return httpx.Response(200, json={"credential": request.headers["X-Dynamic"]})

    transport = make_transport(handler, dynamic_headers=lambda: {"X-Dynamic": credential["value"]})
    try:
        assert bounded_request(transport) == {"credential": "first"}
        credential["value"] = "second"
        assert bounded_request(transport) == {"credential": "second"}
        assert clients[0] == []
        assert len(clients[1]) == 1
        assert observed == [(clients[1][0].owner_loop, clients[1][0].owner_thread)] * 2
    finally:
        transport.close()
    assert_stopped(clients[1][0])


def test_concurrent_contexts_are_isolated_on_the_shared_loop(clients):
    marker = ContextVar("transport_test_marker", default="outside")

    async def handler(request):
        before = marker.get()
        await asyncio.sleep(0.01)
        return httpx.Response(200, json={"before": before, "after": marker.get()})

    transport = make_transport(handler)

    def invoke(value):
        token = marker.set(value)
        try:
            return bounded_request(transport)
        finally:
            marker.reset(token)

    try:
        with ThreadPoolExecutor(max_workers=4) as pool:
            results = list(pool.map(invoke, ["one", "two", "three", "four"]))
        assert results == [{"before": value, "after": value} for value in ["one", "two", "three", "four"]]
        assert marker.get() == "outside"
        assert len(clients[1]) == 1
    finally:
        transport.close()
    assert_stopped(clients[1][0])


@pytest.mark.parametrize("action", ["reconnect", "close"])
def test_retirement_keeps_active_generation_alive_without_blocking(clients, action):
    started = threading.Event()
    release = threading.Event()

    async def handler(request):
        if request.url.path == "/old":
            started.set()
            while not release.is_set():
                await asyncio.sleep(0.005)
        return httpx.Response(200, json={"path": request.url.path})

    transport = make_transport(handler)
    try:
        with ThreadPoolExecutor(max_workers=1) as pool:
            pending = pool.submit(bounded_request, transport, "/old")
            try:
                assert started.wait(1)
                old = clients[1][0]
                before = time.monotonic()
                getattr(transport, action)()
                assert time.monotonic() - before < 0.2
                assert old.close_count == 0
                assert old.owner_thread.is_alive()
                if action == "reconnect":
                    assert bounded_request(transport, "/new") == {"path": "/new"}
                    assert len(clients[1]) == 2
                    assert clients[1][1].owner_loop is not old.owner_loop
                else:
                    with pytest.raises(ProviderError):
                        bounded_request(transport)
            finally:
                release.set()
            assert pending.result(timeout=1) == {"path": "/old"}
            assert_stopped(old)
    finally:
        release.set()
        transport.close()
    for client in clients[1]:
        assert_stopped(client)


def test_cancelling_one_request_awaits_cleanup_and_preserves_its_peer(clients):
    cancel = threading.Event()
    started = {name: threading.Event() for name in ("cancel", "peer")}
    peer_release = threading.Event()
    cleaned = threading.Event()

    async def handler(request):
        name = request.url.path[1:]
        if name == "cancel":
            started[name].set()
            try:
                await asyncio.sleep(10)
            finally:
                await asyncio.sleep(0.02)
                cleaned.set()
        elif name == "peer":
            started[name].set()
            while not peer_release.is_set():
                await asyncio.sleep(0.005)
        return httpx.Response(200, json={"name": name})

    transport = make_transport(handler)
    try:
        with ThreadPoolExecutor(max_workers=2) as pool:
            cancelled = pool.submit(bounded_request, transport, "/cancel", cancel=cancel.is_set)
            peer = pool.submit(bounded_request, transport, "/peer")
            try:
                assert all(event.wait(1) for event in started.values())
                cancel.set()
                with pytest.raises(ProviderError) as raised:
                    cancelled.result(timeout=1)
                assert raised.value.error.code == "TASK-CANCELLED"
                assert cleaned.is_set()
                assert not peer.done()
                assert clients[1][0].close_count == 0
                assert bounded_request(transport, "/next") == {"name": "next"}
            finally:
                cancel.set()
                peer_release.set()
            assert peer.result(timeout=1) == {"name": "peer"}
        assert len(clients[1]) == 1
    finally:
        transport.close()
    assert_stopped(clients[1][0])


@pytest.mark.parametrize("failure", ["constructor", "loop"])
def test_initialization_failure_retires_owner_and_next_call_recovers(monkeypatch, clients, failure):
    original = httpx.AsyncClient if failure == "constructor" else asyncio.events.new_event_loop
    error = RuntimeError("initialization failure")
    calls = 0

    def fail_once(*args, **kwargs):
        nonlocal calls
        calls += 1
        if calls == 1:
            raise error
        return original(*args, **kwargs)

    monkeypatch.setattr(httpx if failure == "constructor" else asyncio.events,
                        "AsyncClient" if failure == "constructor" else "new_event_loop", fail_once)
    transport = make_transport(lambda request: httpx.Response(200, json={"ok": True}))
    failed_generation = transport._generation
    try:
        with pytest.raises(RuntimeError) as raised:
            bounded_request(transport)
        assert raised.value is error
        assert failed_generation.disposed
        assert not failed_generation.async_owner._thread.is_alive()
        assert bounded_request(transport) == {"ok": True}
    finally:
        transport.close()
    assert_stopped(clients[1][0])


@pytest.mark.parametrize("expired_by", ["timeout", "cancel"])
def test_expiry_during_native_initialization_prevents_http(monkeypatch, clients, expired_by):
    original = httpx.AsyncClient
    cancel = threading.Event()
    requests = []

    def slow_constructor(*args, **kwargs):
        time.sleep(0.04)
        if expired_by == "cancel":
            cancel.set()
        return original(*args, **kwargs)

    monkeypatch.setattr(httpx, "AsyncClient", slow_constructor)
    transport = make_transport(lambda request: requests.append(request) or httpx.Response(200, json={}))
    try:
        with pytest.raises(ProviderError) as raised:
            bounded_request(transport, timeout=0.01 if expired_by == "timeout" else 2,
                            cancel=cancel.is_set)
        assert raised.value.error.code == ("QUEUE-003" if expired_by == "timeout" else "TASK-CANCELLED")
        assert requests == []
        cancel.clear()
        assert bounded_request(transport) == {}
        assert len(clients[1]) == 1
    finally:
        transport.close()
    assert_stopped(clients[1][0])


def test_reentrant_budget_request_is_rejected_without_deadlock(clients):
    async def handler(request):
        if request.url.path == "/outer":
            bounded_request(transport, "/inner")
        return httpx.Response(200, json={})

    transport = make_transport(handler)
    try:
        with pytest.raises(RuntimeError, match="reenter"):
            bounded_request(transport, "/outer")
        assert bounded_request(transport, "/next") == {}
    finally:
        transport.close()
    assert_stopped(clients[1][0])


def test_reconnect_does_not_wait_for_client_initialization(monkeypatch, clients):
    original = httpx.AsyncClient
    initializing = threading.Event()
    release = threading.Event()
    calls = 0

    def slow_first_constructor(*args, **kwargs):
        nonlocal calls
        calls += 1
        if calls == 1:
            initializing.set()
            assert release.wait(2)
        return original(*args, **kwargs)

    monkeypatch.setattr(httpx, "AsyncClient", slow_first_constructor)
    transport = make_transport(lambda request: httpx.Response(200, json={"ok": True}))
    try:
        with ThreadPoolExecutor(max_workers=1) as pool:
            pending = pool.submit(bounded_request, transport)
            try:
                assert initializing.wait(1)
                before = time.monotonic()
                transport.reconnect()
                assert time.monotonic() - before < 0.2
                assert bounded_request(transport) == {"ok": True}
                assert not pending.done()
            finally:
                release.set()
            assert pending.result(timeout=1) == {"ok": True}
        assert len(clients[1]) == 2
        assert_stopped(clients[1][1])
    finally:
        release.set()
        transport.close()
    for client in clients[1]:
        assert_stopped(client)


@pytest.mark.parametrize("stream_kind", ["sse", "json_lines"])
def test_sync_stream_acquires_lazily_and_releases_retired_generation(clients, stream_kind):
    body = b'data: {"ok":true}\n\ndata: [DONE]\n\n' if stream_kind == "sse" else b'{"ok":true}\n'
    transport = make_transport(lambda request: httpx.Response(200, content=body))
    iterator = (transport.stream_sse("POST", "/", json_body={}) if stream_kind == "sse"
                else transport.stream_json_lines("POST", "/", json_body={}))
    try:
        assert clients == ([], [])
        assert next(iterator) == {"ok": True}
        old = clients[0][0]
        transport.reconnect()
        assert old.close_count == 0
        iterator.close()
        assert old.close_count == 1
        assert clients[1] == []
        assert len(clients[0]) == 1
    finally:
        iterator.close()
        transport.close()


def test_async_errors_keep_mapping_and_do_not_discard_healthy_pool(clients):
    def handler(request):
        if request.url.path == "/retry":
            return httpx.Response(429, headers={"Retry-After": "0.25"}, json={"error": {"message": "busy"}})
        if request.url.path == "/invalid":
            return httpx.Response(200, content=b"not json")
        return httpx.Response(200, content=b"binary")

    transport = make_transport(handler)
    try:
        with pytest.raises(ProviderError) as raised:
            bounded_request(transport, "/retry")
        assert raised.value.error.code == "REMOTE-003"
        assert raised.value.retry_after == 0.25
        with pytest.raises(ProviderError) as raised:
            bounded_request(transport, "/invalid")
        assert raised.value.error.code == "REMOTE-006"
        with provider_request_timeout(2):
            assert transport.request_json("GET", "/binary", expected_binary=True) == b"binary"
        assert len(clients[1]) == 1
    finally:
        transport.close()
    assert_stopped(clients[1][0])


@pytest.fixture
def explicit_proxy_env(monkeypatch):
    # Clear aliases before setting uppercase names on case-insensitive Windows.
    for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"):
        monkeypatch.delenv(name, raising=False)
        monkeypatch.delenv(name.lower(), raising=False)
    monkeypatch.delenv("REQUEST_METHOD", raising=False)
    for name in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"):
        monkeypatch.setenv(name, "http://127.0.0.1:9")


def _inspect_client(transport, use_async, inspect):
    generation = transport._borrow_generation()
    try:
        if use_async:
            async def check(client):
                inspect(client)

            transport._async_owner(generation).run(
                check, before_initialization=lambda: None
            )
        else:
            inspect(transport._sync_client(generation))
    finally:
        transport._release_generation(generation)


@pytest.mark.parametrize("use_async", [False, True], ids=["sync", "async"])
@pytest.mark.parametrize(
    ("base_url", "direct_host"),
    [
        ("http://127.0.0.1:43210/v1", "127.0.0.1"),
        ("https://LoCaLhOsT:43210/v1", "localhost"),
        ("http://127.42.0.9:43210/v1", "127.42.0.9"),
        ("http://[::1]:43210/v1", "[::1]"),
        ("https://api.example.test/v1", None),
        ("http://localhost.evil/v1", None),
        ("http://127.0.0.1.evil/v1", None),
        ("http://localhost./v1", None),
        ("http://10.0.0.1/v1", None),
        ("http://[::2]/v1", None),
        ("http://localhost@api.example.test/v1", None),
        ("localhost", None),
        ("http://[::1", None),
        ("http://localhost:not-a-port/v1", None),
    ],
)
def test_native_proxy_routes_only_bypass_exact_loopback_base_host(
    monkeypatch, clients, explicit_proxy_env, use_async, base_url, direct_host
):
    def unexpected_dns(*args, **kwargs):
        pytest.fail("loopback proxy routing must not resolve DNS")

    monkeypatch.setattr("socket.getaddrinfo", unexpected_dns)
    transport = HttpTransport(base_url=base_url, headers={}, timeout_seconds=2)

    def inspect(client):
        for host in (
            "localhost",
            "LOCALHOST",
            "127.0.0.1",
            "127.42.0.9",
            "[::1]",
            "127.0.0.2",
            "[::2]",
            "localhost.evil",
            "127.0.0.1.evil",
            "localhost.",
            "api.example.test",
            "10.0.0.1",
        ):
            for scheme in ("http", "https"):
                url = httpx.URL(transport._url(f"{scheme}://{host}:43211/check"))
                selected = client._transport_for_url(url)
                assert (selected is client._transport) == (host.lower() == direct_host)

    try:
        _inspect_client(transport, use_async, inspect)
    finally:
        transport.close()
    assert len(clients[1 if use_async else 0]) == 1
    assert clients[0 if use_async else 1] == []
    if use_async:
        assert_stopped(clients[1][0])
    else:
        assert clients[0][0].close_count == 1


@pytest.fixture
def loopback_http_server():
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            body = b'{"ok":true}'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = HTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}"
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)
        assert not thread.is_alive()


@pytest.mark.parametrize("use_async", [False, True], ids=["sync", "async"])
def test_native_loopback_requests_bypass_environment_proxy(
    clients, explicit_proxy_env, loopback_http_server, use_async
):
    transport = HttpTransport(
        base_url=loopback_http_server,
        headers={"X-Static": "initial"},
        timeout_seconds=2,
    )
    try:
        for _ in range(2):
            if use_async:
                assert bounded_request(transport) == {"ok": True}
            else:
                assert transport.request_json("GET", "/") == {"ok": True}
        assert len(clients[1 if use_async else 0]) == 1
        assert clients[0 if use_async else 1] == []
    finally:
        transport.close()
    if use_async:
        assert_stopped(clients[1][0])
    else:
        assert clients[0][0].close_count == 1


@pytest.mark.parametrize("use_async", [False, True], ids=["sync", "async"])
def test_loopback_proxy_mounts_preserve_custom_transport_ownership(
    clients, explicit_proxy_env, use_async
):
    closed = []

    class OwnedMockTransport(httpx.MockTransport):
        def close(self):
            closed.append("sync")
            super().close()

        async def aclose(self):
            closed.append("async")
            await super().aclose()

    mock = OwnedMockTransport(
        lambda request: httpx.Response(
            200,
            json={"host": request.url.host, "static": request.headers["X-Static"]},
        )
    )
    transport = HttpTransport(
        base_url="http://127.0.0.1:43210",
        headers={"X-Static": "initial"},
        timeout_seconds=2,
        transport=mock,
    )

    def inspect(client):
        assert client._transport is mock
        for url in ("http://127.0.0.1:43210/", "https://api.example.test/v1"):
            assert client._transport_for_url(httpx.URL(url)) is mock

    try:
        _inspect_client(transport, use_async, inspect)
        for path, host in (
            ("/", "127.0.0.1"),
            ("https://api.example.test/v1", "api.example.test"),
        ):
            result = (
                bounded_request(transport, path)
                if use_async
                else transport.request_json("GET", path)
            )
            assert result == {"host": host, "static": "initial"}
        assert closed == []
        assert len(clients[1 if use_async else 0]) == 1
        assert clients[0 if use_async else 1] == []
    finally:
        transport.close()
        transport.close()
    assert closed == ["async" if use_async else "sync"]
    if use_async:
        assert_stopped(clients[1][0])
    else:
        assert clients[0][0].close_count == 1
