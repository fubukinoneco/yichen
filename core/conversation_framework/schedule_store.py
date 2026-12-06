"""Durable schedule metadata storage, without authorization or dispatch policy."""

from __future__ import annotations

from collections.abc import Iterable
from pathlib import Path
from threading import RLock

from core.yichen_llm_workbench.v2.conversations.history import _load_json, _own_writer, _regular
from core.yichen_llm_workbench.v2.store.store import (
    _atomic_write_bytes, _read_pinned_regular_file,
)

from .contracts import FrameworkError
from .schedule_archive import ScheduleArchive
from .schedule_contracts import OccurrenceRecord, OwnerKey, ScheduleState
from .storage import STORAGE_FAILURES, canonical

MAX_STATE_BYTES = 64 * 1024 * 1024


class ScheduleStateStore:
    """The host must supply an absolute, existing, host-owned directory."""

    def __init__(self, root: Path) -> None:
        self._lock = RLock()
        self._closed = False
        self._unknown = False
        if not isinstance(root, Path) or not root.is_absolute():
            raise FrameworkError("storage_unavailable")
        self._file = root / "schedules.json"
        self._archive = ScheduleArchive(root)
        try:
            _regular(root, directory=True)
            self._writer = _own_writer(root / ".schedules.lock")
        except STORAGE_FAILURES as error:
            raise FrameworkError("storage_unavailable") from error
        try:
            self._writer.verify_live_epoch_hold()
            try:
                # Classify existing oversized files before the bounded read.
                if _regular(self._file).st_size > MAX_STATE_BYTES:
                    raise FrameworkError("schedule_state_invalid")
                content = _read_pinned_regular_file(
                    self._file, max_bytes=MAX_STATE_BYTES
                )
            except FileNotFoundError:
                self._state = ScheduleState(
                    version=1, generation=0, schedules={}, operations={}, occurrences={}
                )
            else:
                try:
                    if len(content) > MAX_STATE_BYTES:
                        raise ValueError("state exceeds byte limit")
                    self._state = ScheduleState.model_validate(_load_json(content))
                except (TypeError, ValueError, RecursionError) as error:
                    raise FrameworkError("schedule_state_invalid") from error
            self._writer.verify_live_epoch_hold()
        except BaseException as error:
            self.close()
            if isinstance(error, STORAGE_FAILURES):
                raise FrameworkError("storage_unavailable") from error
            raise

    def ensure_open(self) -> None:
        with self._lock:
            if self._closed:
                raise FrameworkError("storage_unavailable")
            if self._unknown:
                raise FrameworkError("storage_result_unknown")
            try:
                self._writer.verify_live_epoch_hold()
            except STORAGE_FAILURES as error:
                raise FrameworkError("storage_unavailable") from error

    def snapshot(self) -> ScheduleState:
        with self._lock:
            self.ensure_open()
            return ScheduleState.model_validate(self._state.model_dump(mode="python"))

    def archived(self, owner: OwnerKey, occurrence_id: str) -> OccurrenceRecord | None:
        with self._lock:
            self.ensure_open()
            item = self._archive.get(owner, occurrence_id)
            self.ensure_open()
            return item

    def archived_page(self, owner: OwnerKey, *, after: str | None, limit: int) -> list[OccurrenceRecord]:
        with self._lock:
            self.ensure_open()
            items = self._archive.page(owner, after=after, limit=limit)
            self.ensure_open()
            return items

    def retain_settled(self, expected_generation: int, items: Iterable[OccurrenceRecord]) -> None:
        with self._lock:
            self.ensure_open()
            if self._state.generation != expected_generation:
                raise FrameworkError("schedule_generation_conflict")
            for item in items:
                if self._state.occurrences.get(item.occurrence_id) != item:
                    raise FrameworkError("schedule_archive_conflict")
                self._archive.retain(item)
            self.ensure_open()

    def commit(self, expected_generation: int, candidate: ScheduleState) -> ScheduleState:
        with self._lock:
            self.ensure_open()
            if type(expected_generation) is not int or expected_generation < 0:
                raise FrameworkError("schedule_state_invalid")
            try:
                if not isinstance(candidate, ScheduleState):
                    raise ValueError("candidate must be a ScheduleState")
                checked = ScheduleState.model_validate(candidate)
                payload = checked.model_dump(mode="python")
            except (TypeError, ValueError, RecursionError) as error:
                raise FrameworkError("schedule_state_invalid") from error
            if (
                checked.generation != expected_generation
                or expected_generation != self._state.generation
            ):
                raise FrameworkError("schedule_generation_conflict")
            if payload == self._state.model_dump(mode="python"):
                return ScheduleState.model_validate(payload)
            payload["generation"] = self._state.generation + 1
            try:
                next_state = ScheduleState.model_validate(payload)
                encoded = canonical(next_state.model_dump(mode="json"))
            except (TypeError, ValueError, RecursionError) as error:
                raise FrameworkError("schedule_state_invalid") from error
            if len(encoded) > MAX_STATE_BYTES:
                raise FrameworkError("schedule_capacity")
            try:
                try:
                    _regular(self._file)
                except FileNotFoundError:
                    pass
                _atomic_write_bytes(
                    self._file, encoded, stage="conversation.framework.schedules"
                )
                self._writer.verify_live_epoch_hold()
            except STORAGE_FAILURES as error:
                self._unknown = True
                raise FrameworkError("storage_result_unknown") from error
            self._state = next_state
            return ScheduleState.model_validate(next_state.model_dump(mode="python"))

    def close(self) -> None:
        with self._lock:
            if self._closed:
                return
            self._closed = True
            try:
                self._writer.close()
            except STORAGE_FAILURES as error:
                raise FrameworkError("storage_unavailable") from error
