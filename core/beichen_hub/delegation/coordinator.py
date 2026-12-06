from __future__ import annotations

import threading
import time
from concurrent.futures import Future, ThreadPoolExecutor
from typing import Any, Protocol

from pydantic import ValidationError

from core.llm_core import LLMRequest

from ..contracts import LLMInvocationOutcome, RunId
from ..errors import HubRuntimeError
from ..llm_gateway import InvocationHandle, LLMCoreGateway
from .contracts import (
    DelegationBatchId,
    DelegationBatchRequest,
    DelegationBatchSnapshot,
    DelegationChildRequest,
    DelegationChildTaskId,
    DelegationCorrelation,
    DelegationError,
    DelegationInvocationOutput,
)
from .repository import DelegationRepository, InMemoryDelegationRepository


class DelegationInvocationError(RuntimeError):
    def __init__(self, error: DelegationError) -> None:
        super().__init__(error.message)
        self.error = error


class DelegationAbandoned(RuntimeError):
    def __init__(self, error: DelegationError) -> None:
        super().__init__(error.message)
        self.error = error


class DelegationInvocation(Protocol):
    @property
    def correlation(self) -> DelegationCorrelation:
        ...

    def wait(
        self,
        *,
        timeout_seconds: float,
        cancellation_requested: threading.Event,
    ) -> DelegationInvocationOutput:
        ...


class DelegationInvoker(Protocol):
    def submit(
        self,
        child: DelegationChildRequest,
        *,
        batch_id: DelegationBatchId,
        parent_run_id: RunId,
    ) -> DelegationInvocation:
        ...


class LLMGatewayDelegationInvoker:
    """Adapts the existing correlated single-invocation gateway."""

    def __init__(
        self,
        gateway: LLMCoreGateway,
        *,
        poll_seconds: float = 0.05,
    ) -> None:
        if poll_seconds <= 0:
            raise ValueError("poll_seconds must be positive")
        self._gateway = gateway
        self._poll_seconds = poll_seconds

    def submit(
        self,
        child: DelegationChildRequest,
        *,
        batch_id: DelegationBatchId,
        parent_run_id: RunId,
    ) -> DelegationInvocation:
        request = child.request.model_copy(
            update={
                "metadata": {
                    **child.request.metadata,
                    "beichen_delegation": {
                        "batch_id": batch_id,
                        "child_task_id": child.child_task_id,
                    },
                }
            },
            deep=True,
        )
        try:
            handle = self._gateway.submit(request, run_id=parent_run_id)
        except HubRuntimeError as exc:
            raise DelegationInvocationError(_hub_error(exc)) from exc
        return _GatewayInvocation(
            handle=handle,
            request=request,
            poll_seconds=self._poll_seconds,
        )


class _GatewayInvocation:
    def __init__(
        self,
        *,
        handle: InvocationHandle,
        request: LLMRequest,
        poll_seconds: float,
    ) -> None:
        self._handle = handle
        self._request = request
        self._poll_seconds = poll_seconds

    @property
    def correlation(self) -> DelegationCorrelation:
        return DelegationCorrelation(
            request_id=self._handle.request_id,
            channel_id=self._request.route.channel_id,
            model_id=self._request.route.model_id,
            invocation_id=self._handle.invocation_id,
            llm_task_id=self._handle.llm_task_id,
        )

    def wait(
        self,
        *,
        timeout_seconds: float,
        cancellation_requested: threading.Event,
    ) -> DelegationInvocationOutput:
        deadline = time.monotonic() + timeout_seconds
        while True:
            if cancellation_requested.is_set():
                abandoned = self._handle.abandon(
                    message=(
                        "The delegation coordinator stopped waiting after "
                        "cancellation was requested. The provider request may continue."
                    )
                )
                if abandoned:
                    raise DelegationAbandoned(
                        DelegationError(
                            code="delegation.wait_abandoned",
                            message=(
                                "Waiting stopped after cancellation was requested; "
                                "provider cancellation was not confirmed."
                            ),
                            details={"provider_request_may_continue": True},
                        )
                    )
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                abandoned = self._handle.abandon(
                    message=(
                        "The delegation child exceeded its wait timeout. "
                        "The provider request may continue."
                    )
                )
                if abandoned:
                    raise DelegationAbandoned(
                        DelegationError(
                            code="delegation.child_timeout",
                            message="The delegation child exceeded its wait timeout.",
                            retryable=True,
                            details={"provider_request_may_continue": True},
                        )
                    )
            try:
                result = self._handle.wait(
                    timeout=max(0, min(remaining, self._poll_seconds))
                )
            except TimeoutError:
                continue
            except HubRuntimeError as exc:
                raise DelegationInvocationError(_hub_error(exc)) from exc

            if result.outcome == LLMInvocationOutcome.FAILED:
                provider_error = result.terminal_event.error
                raise DelegationInvocationError(
                    DelegationError(
                        code=(
                            provider_error.code
                            if provider_error is not None
                            else "delegation.invocation_failed"
                        ),
                        message=(
                            provider_error.message
                            if provider_error is not None
                            else "The delegated LLM invocation failed."
                        ),
                        retryable=(
                            provider_error.retryable
                            if provider_error is not None
                            else False
                        ),
                        details=(
                            provider_error.details
                            if provider_error is not None
                            else {}
                        ),
                    )
                )
            event = result.terminal_event
            try:
                return DelegationInvocationOutput(
                    data=event.data,
                    artifacts=[
                        artifact.model_dump(mode="json") for artifact in event.artifacts
                    ],
                    usage=(
                        event.usage.model_dump(mode="json")
                        if event.usage is not None
                        else None
                    ),
                )
            except ValidationError as exc:
                raise DelegationInvocationError(
                    DelegationError(
                        code="delegation.output_invalid",
                        message="The delegated invocation returned invalid output.",
                        details={"validation_error_count": exc.error_count()},
                    )
                ) from exc


class DelegationCoordinator:
    """Runs bounded, all-settled child invocations without agent semantics."""

    def __init__(
        self,
        invoker: DelegationInvoker,
        *,
        repository: DelegationRepository | None = None,
        max_workers: int = 16,
    ) -> None:
        if max_workers < 1:
            raise ValueError("max_workers must be positive")
        self._invoker = invoker
        self._repository = repository or InMemoryDelegationRepository()
        self._executor = ThreadPoolExecutor(
            max_workers=max_workers,
            thread_name_prefix="beichen-delegation",
        )
        self._lock = threading.RLock()
        self._closed = False
        self._cancellation: dict[
            tuple[DelegationBatchId, DelegationChildTaskId], threading.Event
        ] = {}
        self._futures: set[Future[None]] = set()

    def submit_batch(
        self,
        request: DelegationBatchRequest,
    ) -> DelegationBatchSnapshot:
        with self._lock:
            if self._closed:
                raise RuntimeError("delegation coordinator is closed")
            request = request.model_copy(deep=True)
            snapshot = self._repository.create_batch(request)
            semaphore = threading.BoundedSemaphore(request.max_parallel)
            for child in request.children:
                key = (request.batch_id, child.child_task_id)
                cancellation_requested = threading.Event()
                self._cancellation[key] = cancellation_requested
                try:
                    future = self._executor.submit(
                        self._run_child,
                        request,
                        child,
                        semaphore,
                        cancellation_requested,
                    )
                except Exception as exc:
                    self._cancellation.pop(key, None)
                    self._repository.fail_child(
                        request.batch_id,
                        child.child_task_id,
                        _unexpected_error("delegation.submit_failed", exc),
                    )
                    continue
                self._futures.add(future)
                future.add_done_callback(self._discard_future)
            return snapshot

    def poll_batch(
        self,
        batch_id: DelegationBatchId,
    ) -> DelegationBatchSnapshot:
        return self._repository.get_batch(batch_id)

    def await_batch(
        self,
        batch_id: DelegationBatchId,
        *,
        timeout: float | None = None,
    ) -> DelegationBatchSnapshot:
        return self._repository.wait_until_settled(batch_id, timeout=timeout)

    def request_child_cancellation(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
    ) -> DelegationBatchSnapshot:
        requested = self._repository.request_cancellation(batch_id, child_task_id)
        if requested:
            with self._lock:
                event = self._cancellation.get((batch_id, child_task_id))
                if event is not None:
                    event.set()
        return self._repository.get_batch(batch_id)

    def request_batch_cancellation(
        self,
        batch_id: DelegationBatchId,
    ) -> DelegationBatchSnapshot:
        snapshot = self._repository.get_batch(batch_id)
        for child in snapshot.children:
            if not child.state.terminal:
                self.request_child_cancellation(batch_id, child.child_task_id)
        return self._repository.get_batch(batch_id)

    def close(self, *, wait: bool = True) -> None:
        with self._lock:
            if self._closed:
                return
            self._closed = True
        self._executor.shutdown(wait=wait, cancel_futures=False)

    def __enter__(self) -> "DelegationCoordinator":
        return self

    def __exit__(self, *_: Any) -> None:
        self.close()

    def _run_child(
        self,
        batch: DelegationBatchRequest,
        child: DelegationChildRequest,
        semaphore: threading.BoundedSemaphore,
        cancellation_requested: threading.Event,
    ) -> None:
        correlation: DelegationCorrelation | None = None
        invocation: DelegationInvocation | None = None
        with semaphore:
            if not self._repository.start_child(batch.batch_id, child.child_task_id):
                self._repository.abandon_child(
                    batch.batch_id,
                    child.child_task_id,
                    DelegationError(
                        code="delegation.cancelled_before_submit",
                        message=(
                            "The child was not submitted because cancellation "
                            "was requested while it was queued."
                        ),
                    ),
                )
                return
            try:
                if cancellation_requested.is_set():
                    raise DelegationAbandoned(
                        DelegationError(
                            code="delegation.cancelled_before_submit",
                            message=(
                                "The child was not submitted because cancellation "
                                "was requested before provider submission."
                            ),
                        )
                    )
                invocation = self._invoker.submit(
                    child,
                    batch_id=batch.batch_id,
                    parent_run_id=batch.parent_run_id,
                )
                correlation = _require_correlation(child, invocation.correlation)
                self._repository.update_correlation(
                    batch.batch_id,
                    child.child_task_id,
                    correlation,
                )
                output = invocation.wait(
                    timeout_seconds=child.timeout_seconds,
                    cancellation_requested=cancellation_requested,
                )
                correlation = _require_correlation(
                    child,
                    invocation.correlation,
                    previous=correlation,
                )
                self._repository.succeed_child(
                    batch.batch_id,
                    child.child_task_id,
                    output,
                    correlation,
                )
            except DelegationAbandoned as exc:
                correlation = _latest_correlation(invocation, child, correlation)
                self._repository.abandon_child(
                    batch.batch_id,
                    child.child_task_id,
                    exc.error,
                    correlation,
                )
            except DelegationInvocationError as exc:
                correlation = _latest_correlation(invocation, child, correlation)
                self._repository.fail_child(
                    batch.batch_id,
                    child.child_task_id,
                    exc.error,
                    correlation,
                )
            except Exception as exc:
                correlation = _latest_correlation(invocation, child, correlation)
                self._repository.fail_child(
                    batch.batch_id,
                    child.child_task_id,
                    _unexpected_error("delegation.invocation_unexpected", exc),
                    correlation,
                )
            finally:
                with self._lock:
                    self._cancellation.pop(
                        (batch.batch_id, child.child_task_id),
                        None,
                    )

    def _discard_future(self, future: Future[None]) -> None:
        with self._lock:
            self._futures.discard(future)


def _hub_error(exc: HubRuntimeError) -> DelegationError:
    return DelegationError(
        code=exc.code,
        message=exc.message,
        retryable=exc.retryable,
        details=exc.details,
    )


def _unexpected_error(code: str, exc: Exception) -> DelegationError:
    return DelegationError(
        code=code,
        message="The delegated invocation failed unexpectedly.",
        details={"exception_type": type(exc).__name__},
    )


def _latest_correlation(
    invocation: DelegationInvocation | None,
    child: DelegationChildRequest,
    fallback: DelegationCorrelation | None,
) -> DelegationCorrelation | None:
    if invocation is None:
        return fallback
    try:
        return _require_correlation(
            child,
            invocation.correlation,
            previous=fallback,
        )
    except Exception:
        return fallback


def _require_correlation(
    child: DelegationChildRequest,
    correlation: DelegationCorrelation,
    *,
    previous: DelegationCorrelation | None = None,
) -> DelegationCorrelation:
    request = child.request
    if (
        correlation.request_id != request.request_id
        or correlation.channel_id != request.route.channel_id
        or correlation.model_id != request.route.model_id
        or (
            previous is not None
            and previous.invocation_id is not None
            and correlation.invocation_id != previous.invocation_id
        )
        or (
            previous is not None
            and previous.llm_task_id is not None
            and correlation.llm_task_id != previous.llm_task_id
        )
    ):
        raise DelegationInvocationError(
            DelegationError(
                code="delegation.correlation_mismatch",
                message="The child invocation returned conflicting correlation IDs.",
            )
        )
    return correlation
