from __future__ import annotations

import queue
from collections.abc import Callable
from typing import Any

from pydantic import ValidationError

from .contracts import LLMRequest, TaskRecord


class MessageProcessorError(RuntimeError):
    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code


class LLMMessageProcessor:
    def __init__(
        self,
        input_queue: queue.Queue[TaskRecord],
        generation_getter: Callable[[], int],
        running_getter: Callable[[], bool],
        capacity_acquire: Callable[[], bool],
        capacity_release: Callable[[], None],
    ) -> None:
        self.input_queue = input_queue
        self.generation_getter = generation_getter
        self.running_getter = running_getter
        self.capacity_acquire = capacity_acquire
        self.capacity_release = capacity_release

    def submit(self, value: LLMRequest | dict[str, Any]) -> str:
        record = self.prepare(value)
        self.enqueue(record)
        return record.task_id

    def prepare(self, value: LLMRequest | dict[str, Any]) -> TaskRecord:
        if not self.running_getter():
            raise MessageProcessorError("HEALTH-001", "LLM core is not running")
        try:
            request = value if isinstance(value, LLMRequest) else LLMRequest.model_validate(value)
        except ValidationError as exc:
            raise MessageProcessorError(
                "MSG-001",
                f"invalid LLM request: {exc}",
            ) from exc
        return TaskRecord(request=request, generation=self.generation_getter())

    def enqueue(self, record: TaskRecord) -> None:
        if not self.capacity_acquire():
            raise MessageProcessorError(
                "QUEUE-001",
                "LLM core task capacity is full",
            )
        try:
            self.input_queue.put_nowait(record)
        except queue.Full as exc:
            self.capacity_release()
            raise MessageProcessorError(
                "QUEUE-001",
                "LLM core input queue is full",
            ) from exc
