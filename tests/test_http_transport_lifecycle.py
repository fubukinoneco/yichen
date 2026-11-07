from __future__ import annotations

import asyncio
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextvars import ContextVar

import httpx
import pytest

from core.llm_core.remote_call.base import ProviderError
from core.llm_core.remote_call.http_transport import (
    HttpTransport,
    provider_request_timeout,
)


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
