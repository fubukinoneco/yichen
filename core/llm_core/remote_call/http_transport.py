from __future__ import annotations

import json
import asyncio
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

from ..contracts import ErrorInfo
from ..retry import classify_exception, classify_http_error
from .base import ProviderError
from ._async_client_owner import AsyncClientOwner, ClientInitializationError


@dataclass(frozen=True, slots=True)
class _ProviderRequestBudget:
    deadline: float
    cancellation_check: Callable[[], bool] | None


_REQUEST_BUDGET: ContextVar[_ProviderRequestBudget | None] = ContextVar(
    "llm_core_request_budget",
    default=None,
)


@contextmanager
def provider_request_timeout(
    timeout_seconds: float | None,
    *,
    cancellation_check: Callable[[], bool] | None = None,
) -> Iterator[None]:
    """Bound one provider attempt without changing its request payload."""

    budget = (
        None
        if timeout_seconds is None
        else _ProviderRequestBudget(
            deadline=time.monotonic() + timeout_seconds,
            cancellation_check=cancellation_check,
        )
    )
    token = _REQUEST_BUDGET.set(budget)
    try:
        yield
    finally:
        _REQUEST_BUDGET.reset(token)


def _effective_timeout(configured_seconds: float) -> float:
    budget = _REQUEST_BUDGET.get()
    if budget is None:
        return configured_seconds
    return min(configured_seconds, max(0.001, budget.deadline - time.monotonic()))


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
            response = client.request(
                **request_kwargs,
            )
            self._raise_for_status(response)
            if expected_binary:
                return response.content
            return response.json()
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
            "timeout": httpx.Timeout(
                min(
                    remaining,
                    self.timeout_seconds
                    if timeout_seconds is None
                    else timeout_seconds,
                )
            ),
        }
        self._check_budget(budget)
        request_task = asyncio.create_task(client.request(**request_kwargs))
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
        try:
            done, _ = await asyncio.wait(
                waiters,
                timeout=max(0.0, budget.deadline - time.monotonic()),
                return_when=asyncio.FIRST_COMPLETED,
            )
            if request_task not in done:
                self._check_budget(budget)
                raise self._total_budget_error()
            response = await request_task
        finally:
            for task in waiters:
                if not task.done():
                    task.cancel()
            await asyncio.gather(*waiters, return_exceptions=True)
        self._raise_for_status(response)
        if expected_binary:
            return response.content
        return response.json()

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
            with client.stream(**stream_kwargs) as response:
                self._raise_for_status(response)
                data_lines: list[str] = []
                for line in response.iter_lines():
                    if not line:
                        if data_lines:
                            payload = "\n".join(data_lines)
                            data_lines.clear()
                            if payload == "[DONE]":
                                return
                            yield json.loads(payload)
                        continue
                    if line.startswith(":"):
                        continue
                    if line.startswith("data:"):
                        data_lines.append(line[5:].lstrip())
                if data_lines:
                    payload = "\n".join(data_lines)
                    if payload != "[DONE]":
                        yield json.loads(payload)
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
            with client.stream(
                method,
                self._url(path),
                json=json_body,
                headers=self._request_headers(),
                timeout=httpx.Timeout(_effective_timeout(self.timeout_seconds)),
            ) as response:
                self._raise_for_status(response)
                for line in response.iter_lines():
                    if not line:
                        continue
                    payload = json.loads(line)
                    if not isinstance(payload, dict):
                        raise ValueError("JSON-lines response item must be an object")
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
                        headers=generation.headers, transport=generation.transport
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
        raise ProviderError(
            classify_http_error(response.status_code, message),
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
