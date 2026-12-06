from __future__ import annotations

from dataclasses import dataclass

import httpx

from .contracts import ErrorInfo, RetrySettings


@dataclass(slots=True)
class RetryDecision:
    retry: bool
    delay_seconds: float
    reconnect: bool


def classify_http_error(status_code: int, message: str) -> ErrorInfo:
    if status_code in {401, 403}:
        return ErrorInfo(code="REMOTE-001", module="REMOTE", message=message)
    if status_code in {400, 404, 409, 422}:
        return ErrorInfo(code="REMOTE-002", module="REMOTE", message=message)
    if status_code == 429:
        return ErrorInfo(
            code="REMOTE-003",
            module="REMOTE",
            message=message,
            retryable=True,
        )
    if status_code >= 500:
        return ErrorInfo(
            code="REMOTE-004",
            module="REMOTE",
            message=message,
            retryable=True,
        )
    return ErrorInfo(code="REMOTE-004", module="REMOTE", message=message)


def classify_exception(exc: Exception) -> ErrorInfo:
    if isinstance(exc, httpx.TimeoutException):
        timeout_subtype = next(
            (
                label
                for exception_type, label in (
                    (httpx.ConnectTimeout, "connect"),
                    (httpx.ReadTimeout, "read"),
                    (httpx.WriteTimeout, "write"),
                    (httpx.PoolTimeout, "pool"),
                )
                if isinstance(exc, exception_type)
            ),
            "unknown",
        )
        return ErrorInfo(
            code="QUEUE-003",
            module="QUEUE",
            message=str(exc) or "request timed out",
            retryable=True,
            details={"timeout_subtype": timeout_subtype},
        )
    if isinstance(
        exc,
        (httpx.NetworkError, httpx.ProxyError, httpx.RemoteProtocolError),
    ):
        return ErrorInfo(
            code="REMOTE-005",
            module="REMOTE",
            message=str(exc) or "transport error",
            retryable=True,
        )
    return ErrorInfo(
        code="REMOTE-004",
        module="REMOTE",
        message=str(exc) or exc.__class__.__name__,
    )


def retry_decision(
    error: ErrorInfo,
    attempt: int,
    settings: RetrySettings,
    *,
    retry_after: float | None = None,
) -> RetryDecision:
    can_retry = error.retryable and attempt <= settings.max_retries
    return RetryDecision(
        retry=can_retry,
        delay_seconds=retry_after
        if retry_after is not None
        else settings.retry_interval_seconds,
        reconnect=can_retry and attempt <= settings.max_reconnects,
    )
