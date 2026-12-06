"""Versioned, immutable chunks under the schedule owner's existing writer fence."""

from __future__ import annotations

from heapq import nsmallest
import os
from pathlib import Path
import re
import stat
from uuid import uuid4

from core.yichen_llm_workbench.v2.conversations.history import _load_json, _regular
from core.yichen_llm_workbench.v2.store.store import (
    _PinnedDirectoryAuthority, _fsync_directory, _read_pinned_regular_file, _write_pinned_regular_file,
)

from .contracts import FrameworkError
from .schedule_contracts import OccurrenceRecord, OwnerKey, UNRESOLVED_OUTCOMES
from .storage import STORAGE_FAILURES, canonical, digest

_ARCHIVE_VERSION = 1
# A valid legacy hot state may contain a 256-codepoint model ref and a
# 24KiB prompt requiring six-byte JSON escapes for individual ASCII controls.
_MAX_CHUNK_BYTES = 256 * 1024
_ID = re.compile(r"[a-f0-9]{32}\Z")
_STAGING = re.compile(r"\.[a-f0-9]{32}\.json\.[a-f0-9]{32}\.tmp\Z")


def _chunk(item: OccurrenceRecord) -> bytes:
    body = {"version": _ARCHIVE_VERSION, "occurrence": item.model_dump(mode="json")}
    return canonical({**body, "sha256": digest(body)})


class ScheduleArchive:
    """Only ScheduleStateStore may call this, with its writer held."""

    def __init__(self, root: Path) -> None:
        self._root = root / "schedule_occurrences" / "v1"

    def _directory(self, owner: OwnerKey) -> Path:
        return self._root / digest(owner.model_dump(mode="json"))

    def _leaf(self, owner: OwnerKey, occurrence_id: str) -> Path:
        return self._directory(owner) / occurrence_id[:2] / (occurrence_id + ".json")

    @staticmethod
    def _read(path: Path, owner: OwnerKey, occurrence_id: str) -> OccurrenceRecord | None:
        try:
            path.parent.lstat()
            with _PinnedDirectoryAuthority((path.parent,), create=False):
                _regular(path)
                data = _read_pinned_regular_file(path, max_bytes=_MAX_CHUNK_BYTES)
        except FileNotFoundError:
            return None
        except STORAGE_FAILURES:
            raise FrameworkError("schedule_archive_unavailable") from None
        try:
            stored = _load_json(data)
            if (type(stored) is not dict or stored.keys() != {"version", "occurrence", "sha256"}
                    or type(stored["version"]) is not int or stored["version"] != _ARCHIVE_VERSION):
                raise ValueError
            item = OccurrenceRecord.model_validate(stored["occurrence"])
            if (item.outcome in UNRESOLVED_OUTCOMES or item.schedule.owner != owner
                    or item.occurrence_id != occurrence_id or _chunk(item) != data):
                raise ValueError
        except (TypeError, ValueError, RecursionError):
            raise FrameworkError("schedule_archive_invalid") from None
        return item

    def get(self, owner: OwnerKey, occurrence_id: str) -> OccurrenceRecord | None:
        return self._read(self._leaf(owner, occurrence_id), owner, occurrence_id)

    def retain(self, item: OccurrenceRecord) -> None:
        owner, occurrence_id = item.schedule.owner, item.occurrence_id
        if item.outcome in UNRESOLVED_OUTCOMES:
            raise FrameworkError("schedule_archive_invalid")
        path = self._leaf(owner, occurrence_id)
        encoded = _chunk(item)
        if len(encoded) > _MAX_CHUNK_BYTES:
            raise FrameworkError("schedule_archive_capacity")
        try:
            with _PinnedDirectoryAuthority((path.parent,), create=True) as parent:
                if os.name != "nt":
                    self._recover_posix_link(path, encoded)
                existing = self._read(path, owner, occurrence_id)
                if existing is None:
                    staging = path.with_name(f".{path.name}.{uuid4().hex}.tmp")
                    try:
                        _write_pinned_regular_file(staging, encoded, create_only=True)
                        parent.verify_live_epoch_hold()
                        try:
                            # Publish with no replacement; a racing existing
                            # name is read below, never opened for overwrite.
                            if os.name == "nt":
                                os.rename(staging, path)
                            else:
                                os.link(staging, path, follow_symlinks=False)
                        except FileExistsError:
                            pass
                    finally:
                        staging.unlink(missing_ok=True)
                    existing = self._read(path, owner, occurrence_id)
                if existing is None or _chunk(existing) != encoded:
                    raise FrameworkError("schedule_archive_conflict")
                _fsync_directory(path.parent)
                _fsync_directory(path.parent.parent)
                _fsync_directory(self._root)
                _fsync_directory(self._root.parent)
                _fsync_directory(self._root.parent.parent)
                parent.verify_live_epoch_hold()
        except STORAGE_FAILURES:
            raise FrameworkError("schedule_archive_unavailable") from None

    @staticmethod
    def _recover_posix_link(path: Path, encoded: bytes) -> None:
        # A stop after link publication but before stage unlink leaves both
        # names on the same inode. Only drop the exact verified staging alias.
        try:
            leaf = path.lstat()
        except FileNotFoundError:
            return
        if not stat.S_ISREG(leaf.st_mode) or leaf.st_nlink != 2:
            return
        with os.scandir(path.parent) as entries:
            for entry in entries:
                if (not entry.name.startswith(f".{path.name}.") or not _STAGING.fullmatch(entry.name)
                        or not os.path.samestat(leaf, entry.stat(follow_symlinks=False))):
                    continue
                if _read_pinned_regular_file(path, max_bytes=_MAX_CHUNK_BYTES) != encoded:
                    raise FrameworkError("schedule_archive_conflict")
                Path(entry.path).unlink()
                return

    def page(self, owner: OwnerKey, *, after: str | None, limit: int) -> list[OccurrenceRecord]:
        owner_dir = self._directory(owner)
        first_bucket = int(after[:2], 16) if after is not None else 0
        items = []
        for index in range(first_bucket, 256):
            bucket = f"{index:02x}"
            directory = owner_dir / bucket
            try:
                directory.lstat()
                with _PinnedDirectoryAuthority((directory,), create=False):
                    with os.scandir(directory) as entries:
                        def candidates():
                            for entry in entries:
                                if not entry.name.endswith(".json"):
                                    continue  # Ignore unpublished crash staging files.
                                item_id = entry.name[:-5]
                                if not _ID.fullmatch(item_id) or not item_id.startswith(bucket):
                                    raise FrameworkError("schedule_archive_invalid")
                                if after is None or item_id > after:
                                    yield item_id
                        ids = nsmallest(limit - len(items), candidates())
                    for item_id in ids:
                        item = self._read(directory / (item_id + ".json"), owner, item_id)
                        if item is None:
                            raise FrameworkError("schedule_archive_unavailable")
                        items.append(item)
            except FileNotFoundError:
                continue
            except STORAGE_FAILURES:
                raise FrameworkError("schedule_archive_unavailable") from None
            if len(items) == limit:
                break
        return items
