from __future__ import annotations

import threading
from collections import defaultdict
from typing import Protocol

from ..contracts import InvocationId, PromptSnapshot, RunId, SnapshotId


class PromptSnapshotRepository(Protocol):
    def save(self, snapshot: PromptSnapshot) -> None:
        ...

    def get(self, snapshot_id: SnapshotId) -> PromptSnapshot:
        ...

    def latest(self) -> PromptSnapshot | None:
        ...

    def latest_for_run(self, run_id: RunId) -> PromptSnapshot | None:
        ...

    def get_for_invocation(
        self,
        invocation_id: InvocationId,
    ) -> PromptSnapshot | None:
        ...


class InMemoryPromptSnapshotRepository:
    def __init__(self) -> None:
        self._lock = threading.RLock()
        self._snapshots: dict[SnapshotId, PromptSnapshot] = {}
        self._order: list[SnapshotId] = []
        self._by_run: dict[RunId, list[SnapshotId]] = defaultdict(list)
        self._by_invocation: dict[InvocationId, SnapshotId] = {}

    def save(self, snapshot: PromptSnapshot) -> None:
        with self._lock:
            if snapshot.snapshot_id in self._snapshots:
                raise ValueError("prompt snapshot ID already exists")
            if snapshot.invocation_id in self._by_invocation:
                raise ValueError(
                    "prompt snapshot invocation ID already exists"
                )
            self._snapshots[snapshot.snapshot_id] = snapshot
            self._order.append(snapshot.snapshot_id)
            self._by_run[snapshot.run_id].append(snapshot.snapshot_id)
            self._by_invocation[snapshot.invocation_id] = (
                snapshot.snapshot_id
            )

    def get(self, snapshot_id: SnapshotId) -> PromptSnapshot:
        with self._lock:
            try:
                return self._snapshots[snapshot_id]
            except KeyError as exc:
                raise KeyError(f"prompt snapshot not found: {snapshot_id}") from exc

    def latest(self) -> PromptSnapshot | None:
        with self._lock:
            if not self._order:
                return None
            return self._snapshots[self._order[-1]]

    def latest_for_run(self, run_id: RunId) -> PromptSnapshot | None:
        with self._lock:
            ids = self._by_run.get(run_id)
            if not ids:
                return None
            return self._snapshots[ids[-1]]

    def get_for_invocation(
        self,
        invocation_id: InvocationId,
    ) -> PromptSnapshot | None:
        with self._lock:
            snapshot_id = self._by_invocation.get(invocation_id)
            return (
                self._snapshots[snapshot_id]
                if snapshot_id is not None
                else None
            )
