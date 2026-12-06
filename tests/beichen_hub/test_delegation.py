from __future__ import annotations

import threading
import time
from types import SimpleNamespace
from typing import Any

import pytest
from pydantic import ValidationError

from core.beichen_hub.contracts import (
    LLMInvocationOutcome,
    new_invocation_id,
    new_run_id,
)
from core.beichen_hub.delegation import (
    DelegationAbandoned,
    DelegationBatchRequest,
    DelegationBatchState,
    DelegationChildRequest,
    DelegationChildState,
    DelegationCoordinator,
    DelegationCorrelation,
    DelegationError,
    DelegationInvocationError,
    DelegationInvocationOutput,
    InMemoryDelegationRepository,
    LLMGatewayDelegationInvoker,
    MAX_DELEGATION_OUTPUT_BYTES,
)
from core.llm_core import (
    ChatMessage,
    ContentPart,
    LLMInput,
    LLMRequest,
    LLMRoute,
    Operation,
)


def llm_request(model_id: str) -> LLMRequest:
    return LLMRequest(
        route=LLMRoute(channel_id="test-channel", model_id=model_id),
        operation=Operation.CHAT,
        input=LLMInput(
            messages=[
                ChatMessage(
                    role="user",
                    content=[ContentPart(type="text", text="work")],
                )
            ]
        ),
    )


def child(model_id: str) -> DelegationChildRequest:
    return DelegationChildRequest(request=llm_request(model_id))


class _TimedInvoker:
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self.active = 0
        self.max_active = 0

    def submit(
        self,
        value: DelegationChildRequest,
        *,
        batch_id: str,
        parent_run_id: str,
    ) -> "_TimedInvocation":
        return _TimedInvocation(self, value)


class _TimedInvocation:
    def __init__(self, owner: _TimedInvoker, child_request: DelegationChildRequest) -> None:
        self._owner = owner
        self._child = child_request
        self._correlation = DelegationCorrelation(
            request_id=child_request.request.request_id,
            channel_id=child_request.request.route.channel_id,
            model_id=child_request.request.route.model_id,
            invocation_id=new_invocation_id(),
            llm_task_id=f"task-{child_request.child_task_id}",
        )

    @property
    def correlation(self) -> DelegationCorrelation:
        return self._correlation

    def wait(
        self,
        *,
        timeout_seconds: float,
        cancellation_requested: threading.Event,
    ) -> DelegationInvocationOutput:
        with self._owner._lock:
            self._owner.active += 1
            self._owner.max_active = max(
                self._owner.max_active,
                self._owner.active,
            )
        try:
            time.sleep(0.03)
            if self._child.request.route.model_id == "fail":
                raise DelegationInvocationError(
                    DelegationError(
                        code="test.failure",
                        message="expected child failure",
                    )
                )
            return DelegationInvocationOutput(
                data={"model": self._child.request.route.model_id}
            )
        finally:
            with self._owner._lock:
                self._owner.active -= 1


def test_batch_runs_in_parallel_and_isolates_child_failure() -> None:
    invoker = _TimedInvoker()
    batch = DelegationBatchRequest(
        parent_run_id=new_run_id(),
        children=[child("one"), child("fail"), child("three")],
        max_parallel=2,
    )

    with DelegationCoordinator(invoker, max_workers=4) as coordinator:
        receipt = coordinator.submit_batch(batch)
        assert receipt.state == DelegationBatchState.RUNNING
        settled = coordinator.await_batch(batch.batch_id, timeout=2)

    assert settled.state == DelegationBatchState.SETTLED
    assert [item.state for item in settled.children].count(
        DelegationChildState.SUCCEEDED
    ) == 2
    assert [item.state for item in settled.children].count(
        DelegationChildState.FAILED
    ) == 1
    assert invoker.max_active == 2
    assert len({item.correlation.request_id for item in settled.children}) == 3
    assert all(item.correlation.invocation_id for item in settled.children)


class _CancellationInvoker:
    def __init__(self) -> None:
        self.waiting = threading.Event()
        self.cancellation_seen = threading.Event()
        self.release = threading.Event()

    def submit(
        self,
        value: DelegationChildRequest,
        *,
        batch_id: str,
        parent_run_id: str,
    ) -> "_CancellationInvocation":
        return _CancellationInvocation(self, value)


class _CancellationInvocation:
    def __init__(
        self,
        owner: _CancellationInvoker,
        child_request: DelegationChildRequest,
    ) -> None:
        self._owner = owner
        self._correlation = DelegationCorrelation(
            request_id=child_request.request.request_id,
            channel_id=child_request.request.route.channel_id,
            model_id=child_request.request.route.model_id,
            invocation_id=new_invocation_id(),
            llm_task_id="task-blocking",
        )

    @property
    def correlation(self) -> DelegationCorrelation:
        return self._correlation

    def wait(
        self,
        *,
        timeout_seconds: float,
        cancellation_requested: threading.Event,
    ) -> DelegationInvocationOutput:
        self._owner.waiting.set()
        assert cancellation_requested.wait(timeout=1)
        self._owner.cancellation_seen.set()
        assert self._owner.release.wait(timeout=1)
        raise DelegationAbandoned(
            DelegationError(
                code="test.abandoned",
                message="the caller stopped waiting",
                details={"provider_request_may_continue": True},
            )
        )


def test_cancellation_is_requested_then_truthfully_abandoned() -> None:
    invoker = _CancellationInvoker()
    only_child = child("blocking")
    batch = DelegationBatchRequest(
        parent_run_id=new_run_id(),
        children=[only_child],
    )

    with DelegationCoordinator(invoker) as coordinator:
        coordinator.submit_batch(batch)
        assert invoker.waiting.wait(timeout=1)
        requested = coordinator.request_child_cancellation(
            batch.batch_id,
            only_child.child_task_id,
        )
        assert invoker.cancellation_seen.wait(timeout=1)
        current = requested.children[0]
        assert current.state == DelegationChildState.CANCEL_REQUESTED
        assert current.cancellation_requested is True
        assert current.state.value != "cancelled"
        invoker.release.set()
        settled = coordinator.await_batch(batch.batch_id, timeout=1)

    final = settled.children[0]
    assert final.state == DelegationChildState.ABANDONED
    assert final.cancellation_requested is True
    assert final.error is not None
    assert final.error.details["provider_request_may_continue"] is True


def test_batch_contract_rejects_duplicate_child_and_request_ids() -> None:
    repeated = child("one")
    with pytest.raises(ValidationError):
        DelegationBatchRequest(
            parent_run_id=new_run_id(),
            children=[repeated, repeated],
        )


def test_repository_snapshots_do_not_expose_nested_mutable_state() -> None:
    repository = InMemoryDelegationRepository()
    value = DelegationChildRequest(
        request=llm_request("model"),
        metadata={"nested": {"value": "stored"}},
    )
    batch = DelegationBatchRequest(
        parent_run_id=new_run_id(),
        children=[value],
    )
    repository.create_batch(batch)
    assert repository.start_child(batch.batch_id, value.child_task_id)
    running = repository.get_batch(batch.batch_id).children[0]
    repository.succeed_child(
        batch.batch_id,
        value.child_task_id,
        DelegationInvocationOutput(data={"nested": {"value": "stored"}}),
        running.correlation,
    )

    exposed = repository.get_batch(batch.batch_id)
    exposed.children[0].metadata["nested"]["value"] = "caller mutation"
    assert exposed.children[0].output is not None
    exposed.children[0].output.data["nested"]["value"] = "caller mutation"

    stored = repository.get_batch(batch.batch_id).children[0]
    assert stored.metadata == {"nested": {"value": "stored"}}
    assert stored.output is not None
    assert stored.output.data == {"nested": {"value": "stored"}}


def test_delegation_output_is_bounded() -> None:
    with pytest.raises(ValidationError, match="delegation invocation output exceeds"):
        DelegationInvocationOutput(
            data={"text": "x" * (MAX_DELEGATION_OUTPUT_BYTES + 1)}
        )


class _MismatchedInvoker:
    def submit(
        self,
        value: DelegationChildRequest,
        *,
        batch_id: str,
        parent_run_id: str,
    ) -> "_MismatchedInvocation":
        return _MismatchedInvocation(value)


class _MismatchedInvocation:
    def __init__(self, value: DelegationChildRequest) -> None:
        self._correlation = DelegationCorrelation(
            request_id="wrong-request",
            channel_id=value.request.route.channel_id,
            model_id=value.request.route.model_id,
        )

    @property
    def correlation(self) -> DelegationCorrelation:
        return self._correlation

    def wait(
        self,
        *,
        timeout_seconds: float,
        cancellation_requested: threading.Event,
    ) -> DelegationInvocationOutput:
        raise AssertionError("a mismatched invocation must not be awaited")


def test_mismatched_child_correlation_is_isolated_as_failure() -> None:
    value = child("model")
    batch = DelegationBatchRequest(
        parent_run_id=new_run_id(),
        children=[value],
    )
    with DelegationCoordinator(_MismatchedInvoker()) as coordinator:
        coordinator.submit_batch(batch)
        settled = coordinator.await_batch(batch.batch_id, timeout=1)

    result = settled.children[0]
    assert result.state == DelegationChildState.FAILED
    assert result.correlation.request_id == value.request.request_id
    assert result.error is not None
    assert result.error.code == "delegation.correlation_mismatch"


class _GatewayHandle:
    def __init__(self, request_id: str) -> None:
        self.request_id = request_id
        self.invocation_id = new_invocation_id()
        self.llm_task_id = "gateway-task"
        self.abandoned = False

    def wait(self, timeout: float | None = None) -> Any:
        return SimpleNamespace(
            outcome=LLMInvocationOutcome.COMPLETED,
            terminal_event=SimpleNamespace(data={"text": "done"}, artifacts=[], usage=None),
        )

    def abandon(self, **_: Any) -> bool:
        self.abandoned = True
        return True


class _Gateway:
    def __init__(self) -> None:
        self.handle: _GatewayHandle | None = None
        self.parent_run_id: str | None = None
        self.request: LLMRequest | None = None

    def submit(self, request: LLMRequest, *, run_id: str) -> _GatewayHandle:
        self.parent_run_id = run_id
        self.request = request
        self.handle = _GatewayHandle(request.request_id)
        return self.handle


def test_gateway_invoker_preserves_existing_gateway_correlation() -> None:
    gateway = _Gateway()
    adapter = LLMGatewayDelegationInvoker(gateway)  # type: ignore[arg-type]
    value = child("model")
    parent_run_id = new_run_id()

    batch = DelegationBatchRequest(
        parent_run_id=parent_run_id,
        children=[value],
    )
    invocation = adapter.submit(
        value,
        batch_id=batch.batch_id,
        parent_run_id=parent_run_id,
    )
    output = invocation.wait(
        timeout_seconds=1,
        cancellation_requested=threading.Event(),
    )

    assert gateway.parent_run_id == parent_run_id
    assert gateway.request is not None
    assert gateway.request.metadata["beichen_delegation"] == {
        "batch_id": batch.batch_id,
        "child_task_id": value.child_task_id,
    }
    assert invocation.correlation.request_id == value.request.request_id
    assert invocation.correlation.llm_task_id == "gateway-task"
    assert output.data == {"text": "done"}


class _PendingGatewayHandle(_GatewayHandle):
    def wait(self, timeout: float | None = None) -> Any:
        raise TimeoutError


class _PendingGateway(_Gateway):
    def submit(self, request: LLMRequest, *, run_id: str) -> _GatewayHandle:
        self.parent_run_id = run_id
        self.request = request
        self.handle = _PendingGatewayHandle(request.request_id)
        return self.handle


def test_gateway_cancellation_reports_abandoned_not_cancelled() -> None:
    gateway = _PendingGateway()
    adapter = LLMGatewayDelegationInvoker(gateway)  # type: ignore[arg-type]
    value = child("model")
    batch = DelegationBatchRequest(
        parent_run_id=new_run_id(),
        children=[value],
    )
    invocation = adapter.submit(
        value,
        batch_id=batch.batch_id,
        parent_run_id=batch.parent_run_id,
    )
    cancellation_requested = threading.Event()
    cancellation_requested.set()

    with pytest.raises(DelegationAbandoned) as captured:
        invocation.wait(
            timeout_seconds=1,
            cancellation_requested=cancellation_requested,
        )

    assert captured.value.error.code == "delegation.wait_abandoned"
    assert captured.value.error.details["provider_request_may_continue"] is True
    assert gateway.handle is not None
    assert gateway.handle.abandoned is True


def test_gateway_timeout_is_abandoned_when_provider_may_continue() -> None:
    gateway = _PendingGateway()
    adapter = LLMGatewayDelegationInvoker(gateway, poll_seconds=0.005)  # type: ignore[arg-type]
    value = DelegationChildRequest(
        request=llm_request("model"),
        timeout_seconds=0.02,
    )
    batch = DelegationBatchRequest(
        parent_run_id=new_run_id(),
        children=[value],
    )

    with DelegationCoordinator(adapter) as coordinator:
        coordinator.submit_batch(batch)
        settled = coordinator.await_batch(batch.batch_id, timeout=1)

    result = settled.children[0]
    assert result.state == DelegationChildState.ABANDONED
    assert result.error is not None
    assert result.error.code == "delegation.child_timeout"
    assert result.error.retryable is True
    assert result.error.details["provider_request_may_continue"] is True
    assert gateway.handle is not None
    assert gateway.handle.abandoned is True
