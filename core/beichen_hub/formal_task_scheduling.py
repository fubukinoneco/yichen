from __future__ import annotations

import threading
from dataclasses import dataclass
from typing import Protocol

from .contracts import RunId


@dataclass(frozen=True, slots=True)
class FormalTaskReference:
    formal_run_id: str
    job_id: str

    def __post_init__(self) -> None:
        for value in (self.formal_run_id, self.job_id):
            if (
                not isinstance(value, str)
                or not value
                or len(value) > 256
                or any(character.isspace() for character in value)
            ):
                raise ValueError("formal scheduling reference is invalid")


@dataclass(frozen=True, slots=True)
class FormalTaskSchedulingState:
    requested_tasks: frozenset[FormalTaskReference] = frozenset()
    admitted_task: FormalTaskReference | None = None


class FormalTaskSchedulingRepository(Protocol):
    """Runtime-only scheduling evidence; these bindings grant no authority."""

    def record_request(
        self, parent_run_id: RunId, task: FormalTaskReference
    ) -> None: ...

    def record_admission(self, run_id: RunId, task: FormalTaskReference) -> None: ...

    def load(self, run_id: RunId) -> FormalTaskSchedulingState: ...


class InMemoryFormalTaskSchedulingRepository:
    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._requests: dict[RunId, set[FormalTaskReference]] = {}
        self._admissions: dict[RunId, FormalTaskReference] = {}

    def record_request(self, parent_run_id: RunId, task: FormalTaskReference) -> None:
        with self._lock:
            self._requests.setdefault(parent_run_id, set()).add(task)

    def record_admission(self, run_id: RunId, task: FormalTaskReference) -> None:
        with self._lock:
            prior = self._admissions.get(run_id)
            if prior is not None and prior != task:
                raise ValueError("formal scheduling admission conflicts with its run")
            self._admissions[run_id] = task

    def load(self, run_id: RunId) -> FormalTaskSchedulingState:
        with self._lock:
            return FormalTaskSchedulingState(
                requested_tasks=frozenset(self._requests.get(run_id, ())),
                admitted_task=self._admissions.get(run_id),
            )
