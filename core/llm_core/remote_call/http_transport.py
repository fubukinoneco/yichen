from __future__ import annotations

import json
import asyncio
import ipaddress
import re
import threading
import time
from collections.abc import Iterable, Iterator
from contextlib import contextmanager
from contextvars import ContextVar
from datetime import datetime, timezone
from email.utils import parsedate_to_datetime
from typing import Any, Callable
from dataclasses import dataclass, field

import httpx

from core.shared.provider_observation import ModelHttpExchange

from ..contracts import ErrorInfo
from ..retry import classify_exception, classify_http_error
from .base import ProviderError
from ._async_client_owner import AsyncClientOwner, ClientInitializationError


_CONTEXT_REJECTION_STATUSES = {400, 413, 422}
_CONTEXT_ERROR_BODY_LIMIT = 16 * 1024
_EXPLICIT_CONTEXT_ERRORS = {
    "context_length_exceeded", "context_window_exceeded", "input_length_exceeded",
    "input_token_limit_exceeded", "input_too_long", "prompt_too_long",
}
_OUTPUT_LENGTH_FIELDS = {"max_tokens", "max_completion_tokens", "max_output_tokens", "num_predict"}
_RATE_LIMIT_MARKERS = ("rate limit", "quota", "per minute", "per second", "per day", "too many requests")
_CONTEXT_OVERFLOW_MESSAGE = re.compile(
    r"\b(?:context (?:window|length)|(?:input|prompt) (?:length|tokens?|token (?:count|length)))"
    r"(?: (?:of )?[0-9,]+(?: tokens?)?)? (?:(?:is|are|would) )?"
    r"(?:exceed(?:s|ed)?|too (?:long|many)|greater than)\b"
    r"|\b(?:input|prompt|messages) (?:is |are |would )?"
    r"(?:exceed(?:s|ed)?|too (?:long|large))\b[^.;]{0,60}\bcontext (?:window|length)\b"
)


def _context_rejected(body: bytes) -> bool:
    if not 0 < len(body) <= _CONTEXT_ERROR_BODY_LIMIT:
        return False
    try:
        value = json.loads(body)
    except (ValueError, RecursionError):
        value = body.decode("utf-8", errors="replace")
    if isinstance(value, dict):
        nested = value.get("error")
        error = nested if isinstance(nested, dict) else value
        identifiers = {item.strip().casefold().replace("-", "_") for item in (error.get("code"), error.get("type"))
                       if isinstance(item, str)}
        parameter = error.get("param")
        parameter = parameter.strip().casefold().replace("-", "_") if isinstance(parameter, str) else ""
        if (parameter in _OUTPUT_LENGTH_FIELDS
                or any(marker in item.replace("_", " ") for item in identifiers | {parameter} for marker in _RATE_LIMIT_MARKERS)):
            return False
        if identifiers & _EXPLICIT_CONTEXT_ERRORS:
            return True
        value = error.get("message") or nested
    if not isinstance(value, str):
        return False
    raw = value.casefold().replace("-", "_")
    message = " ".join(raw.replace("_", " ").split())
    return (not any(marker in message for marker in (*_RATE_LIMIT_MARKERS, "output limit"))
            and not any(field in raw for field in _OUTPUT_LENGTH_FIELDS)
            and _CONTEXT_OVERFLOW_MESSAGE.search(message) is not None)


async def _stream_context_rejected(body, remaining: float) -> bool:
    async def read():
        raw = bytearray()
        async for chunk in body:
            if len(raw) + len(chunk) > _CONTEXT_ERROR_BODY_LIMIT:
                return False
            raw.extend(chunk)
        return _context_rejected(bytes(raw))

    # The status already settled the failure. Never wait for a slow error
    # body beyond a small diagnostic allowance or the attempt's deadline.
    try:
        return await asyncio.wait_for(read(), timeout=min(0.5, max(0.0, remaining)))
    except (TimeoutError, httpx.HTTPError, httpx.StreamError):
        return False


@dataclass(frozen=True, slots=True)
class _ProviderRequestBudget:
    deadline: float
    cancellation_check: Callable[[], bool] | None
    owner_read_deadline: bool = False
    owner_io_timeout: float | None = None
    owner_response_limit: int | None = None
    classify_context_rejection: bool = False
    approval_deadline: float | None = None


_REQUEST_BUDGET: ContextVar[_ProviderRequestBudget | None] = ContextVar(
    "llm_core_request_budget",
    default=None,
)

_REQUEST_CANCELLATION_CHECK: ContextVar[Callable[[], bool] | None] = ContextVar(
    "llm_core_request_cancellation_check",
    default=None,
)


def current_provider_request_budget() -> _ProviderRequestBudget | None:
    """Read the immutable host attempt budget; capture before starting a thread."""

    return _REQUEST_BUDGET.get()


def current_provider_cancellation_check() -> Callable[[], bool] | None:
    """Read the trusted cancellation callback; capture before starting a thread."""

    return _REQUEST_CANCELLATION_CHECK.get()


@contextmanager
def provider_request_timeout(
    timeout_seconds: float | None,
    *,
    cancellation_check: Callable[[], bool] | None = None,
    owner_read_deadline: bool = False,
    owner_io_timeout: float | None = None,
    owner_response_limit: int | None = None,
    classify_context_rejection: bool = False,
    approval_deadline: float | None = None,
) -> Iterator[None]:
    """Bound one provider attempt without changing its request payload."""

    deadline = None if timeout_seconds is None else time.monotonic() + timeout_seconds
    if approval_deadline is not None:
        deadline = approval_deadline if deadline is None else min(deadline, approval_deadline)
    budget = (
        None
        if deadline is None
        else _ProviderRequestBudget(
            deadline=deadline,
            cancellation_check=cancellation_check,
            owner_read_deadline=owner_read_deadline,
            owner_io_timeout=owner_io_timeout,
            owner_response_limit=owner_response_limit,
            classify_context_rejection=classify_context_rejection,
            approval_deadline=approval_deadline,
        )
    )
    token = _REQUEST_BUDGET.set(budget)
    cancellation_token = _REQUEST_CANCELLATION_CHECK.set(cancellation_check)
    try:
        yield
    finally:
        _REQUEST_CANCELLATION_CHECK.reset(cancellation_token)
        _REQUEST_BUDGET.reset(token)


def _effective_timeout(configured_seconds: float) -> float:
    budget = _REQUEST_BUDGET.get()
    if budget is None:
        return configured_seconds
    remaining = max(0.001, budget.deadline - time.monotonic())
    return min(configured_seconds, remaining)


def _phase_timeout(configured_seconds: float) -> httpx.Timeout:
    budget = _REQUEST_BUDGET.get()
    if budget is not None and budget.owner_read_deadline:
        remaining = max(0.001, budget.deadline - time.monotonic())
        setup = min(float(budget.owner_io_timeout or 120.0), remaining)
        return httpx.Timeout(connect=setup, read=remaining, write=setup, pool=setup)
    return httpx.Timeout(_effective_timeout(configured_seconds))


def _loopback_proxy_mounts(base_url: str) -> dict[str, None]:
    """Keep environment proxies except for the exact loopback base host."""
    try:
        url = httpx.URL(base_url)
        host = url.host
    except (httpx.InvalidURL, ValueError):
        return {}
    if url.scheme not in ("http", "https") or not host:
        return {}
    host = host.lower()
    if host != "localhost":
        try:
            if not ipaddress.ip_address(host).is_loopback:
                return {}
        except ValueError:
            return {}
    mount_host = f"[{host}]" if ":" in host else host
    # None reuses the default transport, including an injected custom transport.
    return {f"all://{mount_host}": None}


@dataclass(eq=False, slots=True)
class _TransportGeneration:
    headers: dict[str, str]
    transport: httpx.BaseTransport | None
    lock: Any = field(default_factory=threading.Lock)
    client: httpx.Client | None = None
    async_owner: AsyncClientOwner | None = None
    leases: int = 0
    retired: bool = False
    disposed: bool = False


class HttpTransport:
    def __init__(
        self,
        *,
        base_url: str,
        headers: dict[str, str],
        timeout_seconds: float,
        transport: httpx.BaseTransport | None = None,
        dynamic_headers: Callable[[], dict[str, str]] | None = None,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.headers = headers
        self.timeout_seconds = timeout_seconds
        self._transport = transport
        self._dynamic_headers = dynamic_headers
        self._lock = threading.RLock()
        self._generation: _TransportGeneration | None = self._new_generation()

    def request_json(
        self,
        method: str,
        path: str,
        *,
        json_body: dict[str, Any] | None = None,
        data: dict[str, Any] | None = None,
        files: dict[str, Any] | None = None,
        expected_binary: bool = False,
        timeout_seconds: float | None = None,
    ) -> dict[str, Any] | bytes:
        budget = _REQUEST_BUDGET.get()
        if budget is not None:
            return self._request_json_with_budget(
                method,
                path,
                json_body=json_body,
                data=data,
                files=files,
                expected_binary=expected_binary,
                timeout_seconds=timeout_seconds,
                budget=budget,
            )
        generation = self._borrow_generation()
        try:
            client = self._sync_client(generation)
            request_kwargs: dict[str, Any] = {
                "method": method,
                "url": self._url(path),
                "json": json_body,
                "data": data,
                "files": files,
                "headers": self._request_headers(),
            }
            request_kwargs["timeout"] = httpx.Timeout(
                _effective_timeout(
                    self.timeout_seconds
                    if timeout_seconds is None
                    else timeout_seconds
                )
            )
            with ModelHttpExchange(method, json_payload=json_body if data is None and files is None else None,
                                   native_ollama=path == "/api/chat") as exchange:
                response = client.request(**request_kwargs, **exchange.options)
                exchange.received(response.status_code)
                return self._observed_json(response, exchange, expected_binary=expected_binary)
        except ProviderError:
            raise
        except (httpx.HTTPError, ValueError) as exc:
            error = classify_exception(exc)
            if isinstance(exc, ValueError):
                error = ErrorInfo(
                    code="REMOTE-006",
                    module="REMOTE",
                    message=f"invalid JSON response: {exc}",
                )
            raise ProviderError(error) from exc
        finally:
            self._release_generation(generation)

    def _request_json_with_budget(
        self,
        method: str,
        path: str,
        *,
        json_body: dict[str, Any] | None,
        data: dict[str, Any] | None,
        files: dict[str, Any] | None,
        expected_binary: bool,
        timeout_seconds: float | None,
        budget: _ProviderRequestBudget,
    ) -> dict[str, Any] | bytes:
        generation = self._borrow_generation()
        try:
            self._check_budget(budget)
            owner = self._async_owner(generation)
            try:
                return owner.run(
                    lambda client: self._request_json_async(
                        client,
                        method,
                        path,
                        json_body=json_body,
                        data=data,
                        files=files,
                        expected_binary=expected_binary,
                        timeout_seconds=timeout_seconds,
                        budget=budget,
                    ),
                    before_initialization=lambda: self._check_budget(budget),
                )
            except ClientInitializationError as exc:
                self._replace_failed_generation(generation)
                raise exc.error
        except ProviderError:
            raise
        except (httpx.HTTPError, ValueError) as exc:
            error = classify_exception(exc)
            if isinstance(exc, ValueError):
                error = ErrorInfo(
                    code="REMOTE-006",
                    module="REMOTE",
                    message=f"invalid JSON response: {exc}",
                )
            raise ProviderError(error) from exc
        finally:
            self._release_generation(generation)

    async def _request_json_async(
        self,
        client: httpx.AsyncClient,
        method: str,
        path: str,
        *,
        json_body: dict[str, Any] | None,
        data: dict[str, Any] | None,
        files: dict[str, Any] | None,
        expected_binary: bool,
        timeout_seconds: float | None,
        budget: _ProviderRequestBudget,
    ) -> dict[str, Any] | bytes:
        self._check_budget(budget)
        remaining = budget.deadline - time.monotonic()
        request_kwargs: dict[str, Any] = {
            "method": method,
            "url": self._url(path),
            "json": json_body,
            "data": data,
            "files": files,
            "headers": self._request_headers(),
            "timeout": (httpx.Timeout(connect=min(remaining, budget.owner_io_timeout or 120.0), read=remaining,
                                      write=min(remaining, budget.owner_io_timeout or 120.0),
                                      pool=min(remaining, budget.owner_io_timeout or 120.0))
                        if budget.owner_read_deadline else httpx.Timeout(min(remaining,
                            self.timeout_seconds if timeout_seconds is None else timeout_seconds))),
        }
        self._check_budget(budget)
        exchange = ModelHttpExchange(method, asynchronous=True,
                                     json_payload=json_body if data is None and files is None else None,
                                     native_ollama=path == "/api/chat")
        response_limit = budget.owner_response_limit
        request_task = asyncio.create_task(
            client.request(**request_kwargs, **exchange.options) if response_limit is None
            else self._bounded_owner_response(client, request_kwargs, exchange, response_limit, budget))
        cancellation_task = (
            None
            if budget.cancellation_check is None
            else asyncio.create_task(
                self._wait_for_cancellation(budget.cancellation_check)
            )
        )
        waiters = {request_task}
        if cancellation_task is not None:
            waiters.add(cancellation_task)
        with exchange:
            response = None
            try:
                done, _ = await asyncio.wait(
                    waiters,
                    timeout=max(0.0, budget.deadline - time.monotonic()),
                    return_when=asyncio.FIRST_COMPLETED,
                )
                if request_task in done:
                    response = await request_task
            finally:
                for task in waiters:
                    if not task.done():
                        task.cancel()
                await asyncio.gather(*waiters, return_exceptions=True)
            if response is not None and response_limit is None:
                exchange.received(response.status_code)
            # Record the exchange even when cancellation or expiry wins delivery.
            self._check_budget(budget)
            if response is None:
                raise self._total_budget_error()
            return self._observed_json(response, exchange, expected_binary=expected_binary)

    async def _bounded_owner_response(self, client, request_kwargs, exchange, limit: int,
                                      budget: _ProviderRequestBudget):
        if budget.approval_deadline is not None:
            # Scheduling the child does not reserve time on the original deadline.
            self._check_budget(budget)
        async with client.stream(**request_kwargs, **exchange.options) as response:
            exchange.received(response.status_code)
            # Error bodies are supplementary; a known HTTP failure should not
            # allocate a provider-controlled arbitrarily large diagnostic.
            bound = limit if response.is_success else min(limit, 64 << 10)
            body = bytearray()
            async for chunk in response.aiter_bytes(64 << 10):
                if len(body) + len(chunk) > bound:
                    if response.is_success:
                        raise ProviderError(ErrorInfo(code="furnace.response_capacity", module="REMOTE",
                            message="The provider response exceeds its approved limit.",
                            details={"diagnostic_http_status": response.status_code}))
                    break
                body.extend(chunk)
            headers = {key: value for key, value in response.headers.items()
                       if key not in {"content-encoding", "content-length", "transfer-encoding"}}
            return httpx.Response(response.status_code, headers=headers, content=bytes(body), request=response.request)

    def _observed_json(self, response, exchange: ModelHttpExchange, *, expected_binary: bool):
        self._raise_for_status(response)
        if expected_binary:
            return response.content
        try:
            data = response.json()
        except (ValueError, RecursionError) as exc:
            budget = current_provider_request_budget()
            if budget is None or not budget.owner_read_deadline:
                raise
            raise ProviderError(ErrorInfo(code="REMOTE-006", module="REMOTE",
                message="The provider response was not valid JSON.",
                details={"diagnostic_response_stage": "http_json_decode",
                         "diagnostic_http_status": response.status_code})) from exc
        if type(data) is dict:
            exchange.report(data.get("usage"))
            if data.get("done") is True and "usage" not in data:
                exchange.report(data, ollama=True)
        return data

    def _check_budget(self, budget: _ProviderRequestBudget) -> None:
        if budget.cancellation_check is not None and budget.cancellation_check():
            raise ProviderError(
                ErrorInfo(
                    code="TASK-CANCELLED",
                    module="TASK",
                    message="provider request cancelled",
                )
            )
        if budget.deadline <= time.monotonic():
            raise self._total_budget_error()

    @staticmethod
    async def _wait_for_cancellation(check: Callable[[], bool]) -> None:
        while not check():
            await asyncio.sleep(0.05)

    @staticmethod
    def _total_budget_error() -> ProviderError:
        return ProviderError(
            ErrorInfo(
                code="QUEUE-003",
                module="QUEUE",
                message="provider request exceeded its total timeout budget",
                retryable=True,
                details={"timeout_subtype": "total_budget"},
            )
        )

    def stream_sse(
        self,
        method: str,
        path: str,
        *,
        json_body: dict[str, Any],
        timeout_seconds: float | None = None,
    ) -> Iterable[dict[str, Any]]:
        generation = self._borrow_generation()
        try:
            client = self._sync_client(generation)
            stream_kwargs: dict[str, Any] = {
                "method": method,
                "url": self._url(path),
                "json": json_body,
                "headers": self._request_headers(),
            }
            stream_kwargs["timeout"] = httpx.Timeout(
                _effective_timeout(
                    self.timeout_seconds
                    if timeout_seconds is None
                    else timeout_seconds
                )
            )
            with ModelHttpExchange(method, json_payload=json_body) as exchange, client.stream(**stream_kwargs, **exchange.options) as response:
                exchange.received(response.status_code)
                self._raise_for_status(response)
                data_lines: list[str] = []
                usage = None
                for line in response.iter_lines():
                    if not line:
                        if data_lines:
                            payload = "\n".join(data_lines)
                            data_lines.clear()
                            if payload == "[DONE]":
                                exchange.report(usage)
                                return
                            event = json.loads(payload)
                            if type(event) is dict:
                                if event.get("type") in {"response.completed", "response.failed", "response.incomplete"}:
                                    terminal = event.get("response")
                                    if type(terminal) is dict:
                                        exchange.report(terminal.get("usage"))
                                elif not event.get("choices") and type(event.get("usage")) is dict:
                                    usage = event["usage"]
                            yield event
                        continue
                    if line.startswith(":"):
                        continue
                    if line.startswith("data:"):
                        data_lines.append(line[5:].lstrip())
                if data_lines:
                    payload = "\n".join(data_lines)
                    if payload != "[DONE]":
                        yield json.loads(payload)
                    else:
                        exchange.report(usage)
        except ProviderError:
            raise
        except (httpx.HTTPError, ValueError) as exc:
            error = classify_exception(exc)
            if isinstance(exc, ValueError):
                error = ErrorInfo(
                    code="REMOTE-006",
                    module="REMOTE",
                    message=f"invalid SSE response: {exc}",
                    retryable=True,
                )
            raise ProviderError(error) from exc
        finally:
            self._release_generation(generation)

    @contextmanager
    def bounded_event_body(self, path: str, *, json_body: dict[str, Any], timeout_seconds: float,
                           stream_progress_ns: Callable[[], int | None] | None = None):
        """Borrow this transport's stream and physical-send observation."""
        budget = current_provider_request_budget()
        if budget is not None and budget.owner_read_deadline and stream_progress_ns is not None:
            with self._bounded_owner_event_body(path, json_body, timeout_seconds, budget, stream_progress_ns) as result:
                yield result
            return
        generation = self._borrow_generation()
        try:
            client = self._sync_client(generation)
            with ModelHttpExchange("POST", json_payload=json_body) as exchange, client.stream(
                "POST", self._url(path), json=json_body, headers=self._request_headers(),
                timeout=_phase_timeout(timeout_seconds), **exchange.options,
            ) as response:
                exchange.received(response.status_code)
                self._raise_for_status(response)
                yield response.iter_bytes(), exchange
        except ProviderError:
            raise
        except httpx.HTTPError as exc:
            raise ProviderError(classify_exception(exc)) from exc
        finally:
            self._release_generation(generation)

    @contextmanager
    def _bounded_owner_event_body(self, path: str, json_body: dict[str, Any], timeout_seconds: float,
                                  budget: _ProviderRequestBudget, stream_progress_ns: Callable[[], int | None]):
        generation = self._borrow_generation()
        try:
            owner = self._async_owner(generation)

            def run(action, *, check_budget=False):
                return owner.run(action, before_initialization=(lambda: self._check_budget(budget))
                    if check_budget else lambda: None)

            opened = body = None
            with ModelHttpExchange("POST", asynchronous=True, json_payload=json_body) as exchange:
                async def open_stream(client):
                    request = client.build_request("POST", self._url(path), json=json_body,
                        headers=self._request_headers(), timeout=_phase_timeout(timeout_seconds), **exchange.options)

                    async def send():
                        nonlocal opened
                        opened = await client.send(request, stream=True)
                        exchange.received(opened.status_code)
                        return opened

                    return await self._await_stream_io(send, budget)

                try:
                    self._check_budget(budget)
                    response = run(open_stream, check_budget=True)
                    if not response.is_success:
                        context_rejected = False
                        if budget.classify_context_rejection and response.status_code in _CONTEXT_REJECTION_STATUSES:
                            if response.is_stream_consumed:
                                context_rejected = _context_rejected(response.content)
                            elif response.headers.get("content-encoding", "identity").lower() == "identity":
                                body = response.aiter_raw()
                                context_rejected = run(lambda _: _stream_context_rejected(
                                    body, budget.deadline - time.monotonic()))
                        raise self._response_status_error(response, "The provider did not accept the stream.",
                                                          context_rejected=context_rejected)
                    body = response.aiter_bytes()

                    def chunks():
                        while True:
                            last_progress_ns = stream_progress_ns()
                            try:
                                yield run(lambda _: self._await_stream_io(lambda: anext(body), budget,
                                    last_progress_ns=last_progress_ns, status=response.status_code))
                            except StopAsyncIteration:
                                return

                    yield chunks(), exchange
                finally:
                    async def close_stream(_):
                        try:
                            if body is not None:
                                await body.aclose()
                        finally:
                            await opened.aclose()

                    # The send may have returned headers just as its deadline
                    # won the race, before the consumer got the response.
                    if opened is not None:
                        run(close_stream)
        except ClientInitializationError as exc:
            self._replace_failed_generation(generation)
            raise exc.error
        except httpx.HTTPError as exc:
            raise ProviderError(classify_exception(exc)) from exc
        finally:
            self._release_generation(generation)

    async def _await_stream_io(self, action, budget: _ProviderRequestBudget, *, last_progress_ns: int | None = None,
                               status: int | None = None):
        # Only parsed model progress renews the idle timer; keep-alives and
        # HTTP reads cannot move the original owner's absolute deadline.
        idle_deadline = (float("inf") if last_progress_ns is None else
                         last_progress_ns / 1_000_000_000 + (budget.owner_io_timeout or 120.0))
        deadline = min(budget.deadline, idle_deadline)

        def check_deadline():
            if budget.cancellation_check is not None and budget.cancellation_check():
                self._check_budget(budget)
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                expired = "stream_idle" if idle_deadline < budget.deadline else "total_budget"
                phase = "stream_waiting_output" if last_progress_ns is None else "stream_after_output"
                raise ProviderError(ErrorInfo(code="QUEUE-003", module="QUEUE",
                    message="The provider stream exceeded its time budget.",
                    details={"timeout_subtype": expired, "diagnostic_provider_phase": phase,
                             "diagnostic_http_status": status}))
            return remaining

        remaining = check_deadline()
        request_task = asyncio.create_task(action())
        waiters = {request_task}
        if budget.cancellation_check is not None:
            waiters.add(asyncio.create_task(self._wait_for_cancellation(budget.cancellation_check)))
        try:
            while True:
                done, _ = await asyncio.wait(waiters, timeout=remaining, return_when=asyncio.FIRST_COMPLETED)
                remaining = check_deadline()
                if request_task in done:
                    return request_task.result()
        finally:
            for task in waiters:
                if not task.done():
                    task.cancel()
            await asyncio.gather(*waiters, return_exceptions=True)

    def stream_json_lines(
        self,
        method: str,
        path: str,
        *,
        json_body: dict[str, Any],
    ) -> Iterable[dict[str, Any]]:
        generation = self._borrow_generation()
        try:
            client = self._sync_client(generation)
            with ModelHttpExchange(method, json_payload=json_body, native_ollama=path == "/api/chat") as exchange, client.stream(
                method,
                self._url(path),
                json=json_body,
                headers=self._request_headers(),
                timeout=httpx.Timeout(_effective_timeout(self.timeout_seconds)),
                **exchange.options,
            ) as response:
                exchange.received(response.status_code)
                self._raise_for_status(response)
                for line in response.iter_lines():
                    if not line:
                        continue
                    payload = json.loads(line)
                    if not isinstance(payload, dict):
                        raise ValueError("JSON-lines response item must be an object")
                    if payload.get("done") is True:
                        exchange.report(payload, ollama=True)
                    yield payload
        except ProviderError:
            raise
        except (httpx.HTTPError, ValueError) as exc:
            error = classify_exception(exc)
            if isinstance(exc, ValueError):
                error = ErrorInfo(
                    code="REMOTE-006",
                    module="REMOTE",
                    message=f"invalid JSON-lines response: {exc}",
                    retryable=True,
                )
            raise ProviderError(error) from exc
        finally:
            self._release_generation(generation)

    def reconnect(self) -> None:
        with self._lock:
            old = self._generation
            if old is None:
                return
            self._generation = self._new_generation()
            close_now = self._retire_locked(old)
        if close_now:
            self._close_generation(old)

    def close(self) -> None:
        with self._lock:
            old = self._generation
            if old is None:
                return
            self._generation = None
            close_now = self._retire_locked(old)
        if close_now:
            self._close_generation(old)

    def _borrow_generation(self) -> _TransportGeneration:
        with self._lock:
            generation = self._generation
            if generation is None:
                raise ProviderError(
                    ErrorInfo(
                        code="REMOTE-005",
                        module="REMOTE",
                        message="HTTP transport is closed",
                        retryable=True,
                    )
                )
            generation.leases += 1
            return generation

    def _release_generation(self, generation: _TransportGeneration) -> None:
        with self._lock:
            generation.leases -= 1
            close_now = generation.retired and generation.leases == 0
            if close_now:
                generation.disposed = True
        if close_now:
            self._close_generation(generation)

    @staticmethod
    def _retire_locked(generation: _TransportGeneration) -> bool:
        generation.retired = True
        if generation.leases or generation.disposed:
            return False
        generation.disposed = True
        return True

    @staticmethod
    def _close_generation(generation: _TransportGeneration) -> None:
        for resource in (generation.client, generation.async_owner):
            if resource is not None:
                try:
                    resource.close()
                except Exception:
                    # Retiring a pool must not mask the request's outcome.
                    pass

    def _replace_failed_generation(self, generation: _TransportGeneration) -> None:
        with self._lock:
            if self._generation is generation:
                self._generation = self._new_generation()
                self._retire_locked(generation)

    def _new_generation(self) -> _TransportGeneration:
        return _TransportGeneration(
            headers=dict(self.headers), transport=self._transport
        )

    def _sync_client(self, generation: _TransportGeneration) -> httpx.Client:
        try:
            with generation.lock:
                if generation.client is None:
                    generation.client = httpx.Client(
                        headers=generation.headers,
                        timeout=self.timeout_seconds,
                        transport=generation.transport,
                        mounts=_loopback_proxy_mounts(self.base_url),
                    )
                return generation.client
        except Exception:
            self._replace_failed_generation(generation)
            raise

    def _async_owner(self, generation: _TransportGeneration) -> AsyncClientOwner:
        with generation.lock:
            if generation.async_owner is None:
                generation.async_owner = AsyncClientOwner(
                    lambda: httpx.AsyncClient(
                        headers=generation.headers,
                        transport=generation.transport,
                        mounts=_loopback_proxy_mounts(self.base_url),
                    )
                )
            return generation.async_owner

    def _request_headers(self) -> dict[str, str] | None:
        if self._dynamic_headers is None:
            return None
        return self._dynamic_headers()

    def _url(self, path: str) -> str:
        if path.startswith("http://") or path.startswith("https://"):
            return path
        return f"{self.base_url}/{path.lstrip('/')}"

    def _raise_for_status(self, response: httpx.Response) -> None:
        if response.is_success:
            return
        if not response.is_stream_consumed:
            response.read()
        budget = current_provider_request_budget()
        if (budget is not None and budget.classify_context_rejection
                and response.status_code in _CONTEXT_REJECTION_STATUSES and _context_rejected(response.content)):
            raise self._response_status_error(response, "The provider rejected the input context length.", context_rejected=True)
        message = response.text[:1000]
        try:
            payload = response.json()
            if isinstance(payload, dict):
                error = payload.get("error")
                if isinstance(error, dict):
                    message = error.get("message") or message
                elif error:
                    message = str(error)
                message = payload.get("message") or message
        except ValueError:
            pass
        raise self._response_status_error(response, message)

    def _response_status_error(self, response: httpx.Response, message: str, *, context_rejected=False) -> ProviderError:
        error = (ErrorInfo(code="llm.provider_context_length_unsupported", module="REMOTE",
                           message="The provider rejected the input context length.")
                 if context_rejected else classify_http_error(response.status_code, message))
        budget = current_provider_request_budget()
        if budget is not None and budget.owner_read_deadline:
            error = error.model_copy(update={"details": {"diagnostic_http_status": response.status_code}})
        return ProviderError(
            error,
            status_code=response.status_code,
            retry_after=self._retry_after_seconds(response.headers.get("Retry-After")),
        )

    @staticmethod
    def _retry_after_seconds(value: str | None) -> float | None:
        if not value:
            return None
        try:
            return max(0.0, float(value))
        except ValueError:
            try:
                retry_at = parsedate_to_datetime(value)
            except (TypeError, ValueError, OverflowError):
                return None
            if retry_at.tzinfo is None:
                retry_at = retry_at.replace(tzinfo=timezone.utc)
            return max(
                0.0,
                (retry_at - datetime.now(timezone.utc)).total_seconds(),
            )
