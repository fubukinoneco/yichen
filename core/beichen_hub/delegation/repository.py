from __future__ import annotations

import threading
import time
from dataclasses import dataclass
from datetime import datetime
from typing import Protocol

from ..contracts.common import utc_now
from .contracts import (
    DelegationBatchId,
    DelegationBatchRequest,
    DelegationBatchSnapshot,
    DelegationBatchState,
    DelegationChildRequest,
    DelegationChildSnapshot,
    DelegationChildState,
    DelegationChildTaskId,
    DelegationCorrelation,
    DelegationError,
    DelegationInvocationOutput,
)


class DelegationRepository(Protocol):
    def create_batch(self, request: DelegationBatchRequest) -> DelegationBatchSnapshot:
        ...

    def start_child(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
    ) -> bool:
        ...

    def update_correlation(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
        correlation: DelegationCorrelation,
    ) -> None:
        ...

    def succeed_child(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
        output: DelegationInvocationOutput,
        correlation: DelegationCorrelation,
    ) -> None:
        ...

    def fail_child(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
        error: DelegationError,
        correlation: DelegationCorrelation | None = None,
    ) -> None:
        ...

    def abandon_child(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
        error: DelegationError,
        correlation: DelegationCorrelation | None = None,
    ) -> None:
        ...

    def request_cancellation(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
    ) -> bool:
        ...

    def get_batch(self, batch_id: DelegationBatchId) -> DelegationBatchSnapshot:
        ...

    def wait_until_settled(
        self,
        batch_id: DelegationBatchId,
        timeout: float | None = None,
    ) -> DelegationBatchSnapshot:
        ...


@dataclass(slots=True)
class _ChildRecord:
    request: DelegationChildRequest
    state: DelegationChildState
    correlation: DelegationCorrelation
    submitted_at: datetime
    started_at: datetime | None = None
    cancellation_requested_at: datetime | None = None
    completed_at: datetime | None = None
    output: DelegationInvocationOutput | None = None
    error: DelegationError | None = None


@dataclass(slots=True)
class _BatchRecord:
    request: DelegationBatchRequest
    children: dict[DelegationChildTaskId, _ChildRecord]
    submitted_at: datetime
    settled_at: datetime | None = None


class InMemoryDelegationRepository:
    """Thread-safe prototype store; it deliberately makes no durability claim."""

    def __init__(self) -> None:
        self._condition = threading.Condition(threading.RLock())
        self._batches: dict[DelegationBatchId, _BatchRecord] = {}

    def create_batch(self, request: DelegationBatchRequest) -> DelegationBatchSnapshot:
        now = utc_now()
        with self._condition:
            if request.batch_id in self._batches:
                raise ValueError(f"delegation batch already exists: {request.batch_id}")
            stored_request = request.model_copy(deep=True)
            children = {
                child.child_task_id: _ChildRecord(
                    request=child,
                    state=DelegationChildState.QUEUED,
                    correlation=DelegationCorrelation(
                        request_id=child.request.request_id,
                        channel_id=child.request.route.channel_id,
                        model_id=child.request.route.model_id,
                    ),
                    submitted_at=now,
                )
                for child in stored_request.children
            }
            self._batches[request.batch_id] = _BatchRecord(
                request=stored_request,
                children=children,
                submitted_at=now,
            )
            self._condition.notify_all()
            return self._snapshot(self._batches[request.batch_id])

    def start_child(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
    ) -> bool:
        with self._condition:
            record = self._child(batch_id, child_task_id)
            if record.state != DelegationChildState.QUEUED:
                return False
            record.state = DelegationChildState.RUNNING
            record.started_at = utc_now()
            self._condition.notify_all()
            return True

    def update_correlation(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
        correlation: DelegationCorrelation,
    ) -> None:
        with self._condition:
            record = self._child(batch_id, child_task_id)
            if not record.state.terminal:
                record.correlation = correlation.model_copy(deep=True)
                self._condition.notify_all()

    def succeed_child(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
        output: DelegationInvocationOutput,
        correlation: DelegationCorrelation,
    ) -> None:
        self._finish_child(
            batch_id,
            child_task_id,
            state=DelegationChildState.SUCCEEDED,
            output=output,
            correlation=correlation,
        )

    def fail_child(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
        error: DelegationError,
        correlation: DelegationCorrelation | None = None,
    ) -> None:
        self._finish_child(
            batch_id,
            child_task_id,
            state=DelegationChildState.FAILED,
            error=error,
            correlation=correlation,
        )

    def abandon_child(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
        error: DelegationError,
        correlation: DelegationCorrelation | None = None,
    ) -> None:
        self._finish_child(
            batch_id,
            child_task_id,
            state=DelegationChildState.ABANDONED,
            error=error,
            correlation=correlation,
        )

    def request_cancellation(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
    ) -> bool:
        with self._condition:
            record = self._child(batch_id, child_task_id)
            if record.state.terminal:
                return False
            if record.cancellation_requested_at is None:
                record.cancellation_requested_at = utc_now()
            record.state = DelegationChildState.CANCEL_REQUESTED
            self._condition.notify_all()
            return True

    def get_batch(self, batch_id: DelegationBatchId) -> DelegationBatchSnapshot:
        with self._condition:
            return self._snapshot(self._batch(batch_id))

    def wait_until_settled(
        self,
        batch_id: DelegationBatchId,
        timeout: float | None = None,
    ) -> DelegationBatchSnapshot:
        if timeout is not None and timeout < 0:
            raise ValueError("timeout cannot be negative")
        deadline = None if timeout is None else time.monotonic() + timeout
        with self._condition:
            while True:
                record = self._batch(batch_id)
                if record.settled_at is not None:
                    return self._snapshot(record)
                if deadline is None:
                    self._condition.wait()
                    continue
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError("delegation batch did not settle before timeout")
                self._condition.wait(timeout=remaining)

    def _finish_child(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
        *,
        state: DelegationChildState,
        output: DelegationInvocationOutput | None = None,
        error: DelegationError | None = None,
        correlation: DelegationCorrelation | None = None,
    ) -> None:
        with self._condition:
            batch = self._batch(batch_id)
            record = self._child(batch_id, child_task_id)
            if record.state.terminal:
                return
            record.state = state
            record.output = None if output is None else output.model_copy(deep=True)
            record.error = None if error is None else error.model_copy(deep=True)
            record.completed_at = utc_now()
            if correlation is not None:
                record.correlation = correlation.model_copy(deep=True)
            if all(child.state.terminal for child in batch.children.values()):
                batch.settled_at = record.completed_at
            self._condition.notify_all()

    def _batch(self, batch_id: DelegationBatchId) -> _BatchRecord:
        try:
            return self._batches[batch_id]
        except KeyError as exc:
            raise KeyError(f"delegation batch not found: {batch_id}") from exc

    def _child(
        self,
        batch_id: DelegationBatchId,
        child_task_id: DelegationChildTaskId,
    ) -> _ChildRecord:
        batch = self._batch(batch_id)
        try:
            return batch.children[child_task_id]
        except KeyError as exc:
            raise KeyError(
                f"delegation child not found: {batch_id}/{child_task_id}"
            ) from exc

    @staticmethod
    def _snapshot(record: _BatchRecord) -> DelegationBatchSnapshot:
        state = (
            DelegationBatchState.SETTLED
            if record.settled_at is not None
            else DelegationBatchState.RUNNING
        )
        snapshot = DelegationBatchSnapshot(
            batch_id=record.request.batch_id,
            parent_run_id=record.request.parent_run_id,
            state=state,
            wait_policy=record.request.wait_policy,
            max_parallel=record.request.max_parallel,
            submitted_at=record.submitted_at,
            settled_at=record.settled_at,
            children=[
                DelegationChildSnapshot(
                    child_task_id=child.request.child_task_id,
                    state=child.state,
                    correlation=child.correlation,
                    metadata=child.request.metadata,
                    cancellation_requested=(
                        child.cancellation_requested_at is not None
                    ),
                    output=child.output,
                    error=child.error,
                    submitted_at=child.submitted_at,
                    started_at=child.started_at,
                    cancellation_requested_at=child.cancellation_requested_at,
                    completed_at=child.completed_at,
                )
                for child in record.children.values()
            ],
        )
        # Pydantic's frozen models still permit mutation through nested dict/list
        # values. Detach every returned snapshot from the repository's records so
        # callers cannot mutate stored metadata, outputs, or error details.
        return snapshot.model_copy(deep=True)
