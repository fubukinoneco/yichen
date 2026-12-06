from __future__ import annotations

import asyncio
import threading
import time
from types import SimpleNamespace

import httpx
import pytest

from core.llm_core.contracts import ErrorInfo, RetrySettings
from core.llm_core.remote_call.base import ProviderError, dynamic_http_timeout_seconds
from core.llm_core.remote_call.http_transport import (
    HttpTransport,
    provider_request_timeout,
)
from core.llm_core.retry import classify_exception, retry_decision
from core.llm_core.runtime import _retry_within_deadline


def test_remote_protocol_disconnect_is_a_retryable_transport_error() -> None:
    request = httpx.Request("POST", "https://example.test/chat")
    error = classify_exception(
        httpx.RemoteProtocolError(
            "Server disconnected without sending a response.",
            request=request,
        )
    )

    assert error.code == "REMOTE-005"
    assert error.module == "REMOTE"
    assert error.retryable is True
    decision = retry_decision(
        error,
        attempt=1,
        settings=RetrySettings(max_retries=1, max_reconnects=1),
    )
    assert decision.retry is True
    assert decision.reconnect is True


def test_transport_classification_preserves_timeout_contract() -> None:
    request = httpx.Request("POST", "https://example.test/chat")
    error = classify_exception(httpx.ReadTimeout("read timed out", request=request))

    assert error.code == "QUEUE-003"
    assert error.module == "QUEUE"
    assert error.retryable is True
    assert error.details == {"timeout_subtype": "read"}


def test_dynamic_http_timeout_preserves_expandable_default_semantics() -> None:
    request = SimpleNamespace(
        parameters=SimpleNamespace(max_tokens=100_000),
        input=SimpleNamespace(messages=[]),
    )

    assert dynamic_http_timeout_seconds(request, 45) == 1800


def test_dynamic_http_timeout_honors_opt_in_hard_ceiling() -> None:
    request = SimpleNamespace(
        parameters=SimpleNamespace(max_tokens=100_000),
        input=SimpleNamespace(messages=[]),
    )

    assert dynamic_http_timeout_seconds(request, 45, hard_ceiling=True) == 45


def test_fixed_http_budget_does_not_guess_model_speed_from_token_count() -> None:
    request = SimpleNamespace(
        parameters=SimpleNamespace(max_tokens=1),
        input=SimpleNamespace(messages=[]),
    )

    assert dynamic_http_timeout_seconds(request, 300, fixed_budget=True) == 300


def test_total_timeout_is_opt_in() -> None:
    assert RetrySettings().total_timeout_seconds is None
    assert RetrySettings(total_timeout_seconds=300).total_timeout_seconds == 300


def test_provider_request_timeout_bounds_one_attempt_and_then_resets() -> None:
    observed: list[float] = []

    def handler(request: httpx.Request) -> httpx.Response:
        observed.append(float(request.extensions["timeout"]["read"]))
        return httpx.Response(200, json={})

    transport = HttpTransport(
        base_url="https://example.test",
        headers={},
        timeout_seconds=30,
        transport=httpx.MockTransport(handler),
    )
    try:
        with provider_request_timeout(5):
            assert transport.request_json("POST", "/chat", json_body={}) == {}
        assert transport.request_json("POST", "/chat", json_body={}) == {}
    finally:
        transport.close()

    assert observed[0] == pytest.approx(5.0, abs=0.05)
    assert observed[1] == 30.0


def test_retry_must_fit_inside_the_shared_total_budget() -> None:
    decision = retry_decision(
        ErrorInfo(
            code="REMOTE-005",
            module="REMOTE",
            message="disconnected",
            retryable=True,
        ),
        attempt=1,
        settings=RetrySettings(max_retries=2, retry_interval_seconds=2),
    )

    allowed = _retry_within_deadline(decision, time.monotonic() + 10)
    exhausted = _retry_within_deadline(decision, time.monotonic() + 0.01)

    assert allowed.retry is True
    assert exhausted.retry is False
    assert exhausted.reconnect is False


def test_total_budget_cancels_a_slow_http_exchange() -> None:
    request_cancelled = threading.Event()

    async def handler(_request: httpx.Request) -> httpx.Response:
        try:
            await asyncio.sleep(1)
        except asyncio.CancelledError:
            request_cancelled.set()
            raise
        return httpx.Response(200, json={})

    transport = HttpTransport(
        base_url="https://example.test",
        headers={},
        timeout_seconds=30,
        transport=httpx.MockTransport(handler),
    )
    started = time.monotonic()
    try:
        with provider_request_timeout(0.05):
            with pytest.raises(ProviderError) as caught:
                transport.request_json("POST", "/chat", json_body={})
    finally:
        transport.close()

    assert time.monotonic() - started < 0.5
    assert caught.value.error.details == {"timeout_subtype": "total_budget"}
    assert request_cancelled.is_set()


def test_multiple_http_exchanges_share_one_absolute_total_budget() -> None:
    calls = 0
    second_cancelled = threading.Event()

    async def handler(_request: httpx.Request) -> httpx.Response:
        nonlocal calls
        calls += 1
        try:
            await asyncio.sleep(0.16)
        except asyncio.CancelledError:
            second_cancelled.set()
            raise
        return httpx.Response(200, json={})

    transport = HttpTransport(
        base_url="https://example.test",
        headers={},
        timeout_seconds=30,
        transport=httpx.MockTransport(handler),
    )
    started = time.monotonic()
    try:
        with provider_request_timeout(0.25):
            assert transport.request_json("POST", "/first", json_body={}) == {}
            with pytest.raises(ProviderError) as caught:
                transport.request_json("POST", "/second", json_body={})
    finally:
        transport.close()

    assert calls == 2
    assert time.monotonic() - started < 0.5
    assert caught.value.error.details == {"timeout_subtype": "total_budget"}
    assert second_cancelled.is_set()


def test_task_cancellation_stops_the_isolated_http_exchange() -> None:
    cancellation = threading.Event()
    request_cancelled = threading.Event()

    async def handler(_request: httpx.Request) -> httpx.Response:
        try:
            await asyncio.sleep(1)
        except asyncio.CancelledError:
            request_cancelled.set()
            raise
        return httpx.Response(200, json={})

    transport = HttpTransport(
        base_url="https://example.test",
        headers={},
        timeout_seconds=30,
        transport=httpx.MockTransport(handler),
    )
    timer = threading.Timer(0.05, cancellation.set)
    timer.start()
    started = time.monotonic()
    try:
        with provider_request_timeout(
            5,
            cancellation_check=cancellation.is_set,
        ):
            with pytest.raises(ProviderError):
                transport.request_json("POST", "/chat", json_body={})
    finally:
        timer.join(timeout=1)
        transport.close()

    assert time.monotonic() - started < 0.5
    assert request_cancelled.is_set()


@pytest.mark.parametrize(
    "exception",
    [
        httpx.LocalProtocolError("invalid local request"),
        httpx.UnsupportedProtocol("unsupported URL protocol"),
    ],
)
def test_deterministic_local_transport_errors_are_not_retried(
    exception: Exception,
) -> None:
    error = classify_exception(exception)

    assert error.code == "REMOTE-004"
    assert error.retryable is False


def test_http_transport_preserves_retryable_remote_protocol_error() -> None:
    def disconnect(request: httpx.Request) -> httpx.Response:
        raise httpx.RemoteProtocolError(
            "Server disconnected without sending a response.",
            request=request,
        )

    transport = HttpTransport(
        base_url="https://example.test",
        headers={},
        timeout_seconds=1,
        transport=httpx.MockTransport(disconnect),
    )
    try:
        with pytest.raises(ProviderError) as caught:
            transport.request_json("POST", "/chat", json_body={})

        assert caught.value.error.code == "REMOTE-005"
        assert caught.value.error.retryable is True
    finally:
        transport.close()


def test_reconnect_retires_inflight_client_without_blocking_next_request() -> None:
    first_entered = threading.Event()
    release_first = threading.Event()
    call_lock = threading.Lock()
    calls = 0

    def handler(_request: httpx.Request) -> httpx.Response:
        nonlocal calls
        with call_lock:
            calls += 1
            call = calls
        if call == 1:
            first_entered.set()
            assert release_first.wait(2)
        return httpx.Response(200, json={"call": call})

    transport = HttpTransport(
        base_url="https://example.test",
        headers={},
        timeout_seconds=1,
        transport=httpx.MockTransport(handler),
    )
    first_result: list[dict[str, object] | bytes] = []
    first_errors: list[BaseException] = []

    def run_first() -> None:
        try:
            first_result.append(transport.request_json("POST", "/chat", json_body={}))
        except BaseException as exc:  # pragma: no cover - surfaced by assertion
            first_errors.append(exc)

    worker = threading.Thread(target=run_first)
    worker.start()
    try:
        assert first_entered.wait(1)
        started = time.monotonic()
        transport.reconnect()
        assert time.monotonic() - started < 0.2

        assert transport.request_json("POST", "/chat", json_body={}) == {"call": 2}
    finally:
        release_first.set()
        worker.join(timeout=2)
        transport.close()

    assert not worker.is_alive()
    assert first_errors == []
    assert first_result == [{"call": 1}]
