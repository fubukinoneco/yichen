"""Business history, never an executable task store.

The current owner supplies event times, parent/attempt identities and already-safe
transport payloads. In particular, model_request.payload is the adapted wire body,
not a frozen prompt. Headers and credential objects are not part of this API. This
module does not recursively redact business bodies or claim they contain no secrets.

One coordinator owns a journal directory. It must hold its admission/responsibility
lock while constructing RetentionProtection and throughout cleanup(). History does
not decide whether a task is active, whether a result was consumed, or whether an
external obligation has settled. There is deliberately no reopen-for-append API.
"""

from __future__ import annotations

from contextlib import nullcontext
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from functools import partial
import hashlib
from io import BufferedReader
import json
import os
from pathlib import Path
import re
import stat
import threading
from typing import BinaryIO, Mapping

from core.shared.provider_observation import TOOL_IMAGE_MEDIA_TYPES

from .store.store import _PinnedDirectoryAuthority, _open_windows_regular_file


EVENT_KINDS = frozenset({
    "task_admitted", "model_request", "model_response", "tool_request",
    "tool_result", "task_terminal", "task_cancelled", "consultation",
    "usage", "external_outcome_unknown", "external_outcome_resolved",
    "terminal_report_ack",
})
ATTEMPT_KINDS = frozenset({
    "model_request", "model_response", "tool_request", "tool_result",
    "external_outcome_unknown", "external_outcome_resolved",
})
BUSINESS_EVENT_SCHEMA = 1
TOOL_IMAGE_RECEIPT_SCHEMA = 2
_TOOL_IMAGE_RECEIPT_KIND = "tool_image_delivered"
_TOOL_IMAGE_RECEIPT_SUFFIX = ".tool-images.v2.jsonl"
_TOOL_IMAGE_RECEIPT_FIELDS = frozenset({
    "attachment_ref", "sha256", "media_type", "tool_attempt_ref", "execution_id",
    "provider_attempt_ref", "transport_call_id",
})
RETENTION = timedelta(days=7)
_MAX_EVENT_BYTES = 32 * 1024 * 1024
_INDEX_TAIL_BYTES = 4096
_READ_BUFFER_BYTES = 64 * 1024


class JournalError(RuntimeError):
    pass


class DuplicateJournalEvent(JournalError):
    """An event ID is single-use, even when a caller supplies the same payload."""


class JournalWriteUncertain(JournalError):
    """The file may contain a partial or complete event; never redispatch work."""


@dataclass(frozen=True, slots=True)
class JournalLocation:
    root_execution_id: str
    execution_id: str
    parent_execution_id: str | None
    attempt_id: str | None
    event_id: str
    kind: str
    timestamp: str
    sequence: int
    offset: int
    length: int
    schema: int = BUSINESS_EVENT_SCHEMA


@dataclass(frozen=True, slots=True)
class JournalEvent:
    location: JournalLocation
    payload: dict[str, object]


@dataclass(frozen=True, slots=True)
class JournalDiagnostic:
    code: str
    offset: int


@dataclass(frozen=True, slots=True)
class JournalReadPage:
    events: tuple[JournalEvent, ...]
    diagnostics: tuple[JournalDiagnostic, ...]
    next_offset: int | None


@dataclass(frozen=True, slots=True)
class RetentionProtection:
    """Complete root sets supplied under the coordinator lock, not inferred here.

    Include roots of protected children. Unknown responsibilities from a previous
    process remain protected without recreating executable tasks. Keep the lock
    held until cleanup returns, including while this snapshot is constructed.
    """

    active_root_ids: frozenset[str]
    unresolved_root_ids: frozenset[str]
    unacknowledged_root_ids: frozenset[str]

    def __post_init__(self) -> None:
        for name in ("active_root_ids", "unresolved_root_ids", "unacknowledged_root_ids"):
            roots = getattr(self, name)
            if isinstance(roots, str):
                raise ValueError("retention protection requires root identity sets")
            object.__setattr__(self, name, frozenset(_identity(root, name) for root in roots))

    def contains(self, root: str) -> bool:
        return (root in self.active_root_ids or root in self.unresolved_root_ids
                or root in self.unacknowledged_root_ids)


@dataclass(frozen=True, slots=True)
class JournalCleanupResult:
    deleted_root_ids: tuple[str, ...]
    retained_files: tuple[str, ...]
    deleted_file_names: tuple[str, ...] = ()


@dataclass(frozen=True, slots=True)
class JournalCatalogEntry:
    root_execution_id: str
    first_event: JournalEvent
    modified_at: datetime


@dataclass(frozen=True, slots=True)
class JournalCatalogPage:
    entries: tuple[JournalCatalogEntry, ...]
    next_name: str | None
    source_incomplete: bool = False


def _write_record(stream: BinaryIO, encoded: bytes) -> None:
    view = memoryview(encoded)
    while view:
        written = os.write(stream.fileno(), view)
        if written <= 0:
            raise OSError("journal write made no progress")
        view = view[written:]
    os.fsync(stream.fileno())


def _identity(value: str, name: str) -> str:
    if not isinstance(value, str) or not value or len(value) > 512:
        raise ValueError(f"{name} must be a nonempty identity of at most 512 characters")
    return value


def _timestamp(value: datetime) -> str:
    if not isinstance(value, datetime) or value.tzinfo is None or value.utcoffset() is None:
        raise ValueError("event and cleanup times must be timezone-aware")
    return value.astimezone(timezone.utc).isoformat()


def _filename(root: str, *, schema: int = BUSINESS_EVENT_SCHEMA) -> str:
    digest = hashlib.sha256(_identity(root, "root_execution_id").encode("utf-8")).hexdigest()
    if schema == BUSINESS_EVENT_SCHEMA:
        return digest + ".jsonl"
    if schema == TOOL_IMAGE_RECEIPT_SCHEMA:
        return digest + _TOOL_IMAGE_RECEIPT_SUFFIX
    raise ValueError("invalid journal stream schema")


def _validate_tool_image_receipt(payload: Mapping[str, object], execution_id: str, attempt_id: str | None) -> None:
    if (payload.keys() != _TOOL_IMAGE_RECEIPT_FIELDS
            or payload["execution_id"] != execution_id
            or payload["provider_attempt_ref"] != attempt_id
            or payload["tool_attempt_ref"] == attempt_id):
        raise ValueError("image delivery receipt is not bound to its original attempts")
    for key in _TOOL_IMAGE_RECEIPT_FIELDS:
        _identity(payload[key], key)
    if (payload["media_type"] not in TOOL_IMAGE_MEDIA_TYPES
            or re.fullmatch(r"[a-f0-9]{64}", payload["sha256"]) is None
            or re.fullmatch(r"model-wire:[a-f0-9]{32}", payload["transport_call_id"]) is None):
        raise ValueError("invalid image delivery receipt")


class BusinessJournal:
    """Pinned directory and bounded read side; detailed diagnostics are off.

    Read diagnostics are returned to the caller, never written as business events.
    Directory ancestors are validated/pinned once per lifetime. Actual file opens
    retain no-follow/regular-file checks; appends use the held file descriptor.
    """

    debug_enabled = False

    def __init__(self, directory: Path, *, max_event_bytes: int = _MAX_EVENT_BYTES):
        if max_event_bytes < 1024:
            raise ValueError("max_event_bytes must be at least 1024")
        self.directory = Path(directory).expanduser().absolute()
        self.max_event_bytes = max_event_bytes
        self._lock = threading.RLock()
        self._writers: dict[str, RootJournalWriter] = {}
        self._closed = False
        self._authority = _PinnedDirectoryAuthority(
            (self.directory,), create=True, borrow_live_epoch=False,
        )
        self._authority.__enter__()
        self._directory_fd: int | None = None
        if os.name != "nt":
            # POSIX relative I/O stays bound to this inode even if its path moves.
            self._directory_fd = next(
                int(handle) for path, handle, _identity_value, _final_path
                in self._authority._handles if path == self.directory
            )

    def __enter__(self) -> BusinessJournal:
        return self

    def __exit__(self, *_exc: object) -> None:
        self.close()

    def _ensure_open(self) -> None:
        if self._closed:
            raise JournalError("journal is closed")

    def _open(self, name: str, *, create: bool = False) -> BinaryIO:
        self._ensure_open()
        if Path(name).name != name or not name.endswith(".jsonl"):
            raise JournalError("invalid journal filename")
        if os.name == "nt":
            stream, _ = _open_windows_regular_file(
                self.directory / name,
                desired_access=0x80000000 | (0x40000000 if create else 0),
                share_mode=0x00000001 | (0 if create else 0x00000002),
                creation_disposition=1 if create else 3,
                flags_and_attributes=0x00000080 | 0x00200000,
                descriptor_flags=(os.O_RDWR if create else os.O_RDONLY) | os.O_BINARY,
                mode="r+b" if create else "rb",
            )
        else:
            flags = (os.O_RDWR | os.O_CREAT | os.O_EXCL) if create else os.O_RDONLY
            descriptor = os.open(name, flags | os.O_NOFOLLOW | getattr(os, "O_NONBLOCK", 0),
                                 0o600, dir_fd=self._directory_fd)
            stream = os.fdopen(descriptor, "r+b" if create else "rb", buffering=0)
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            stream.close()
            raise JournalError("journal must be a regular file with one link")
        if create:
            return stream
        try:
            # Read-ahead owns this already-validated handle, never a reopened path.
            if not stream.readable() or stream.writable() or not stream.seekable():
                raise JournalError("passive journal handle must be read-only and seekable")
            return BufferedReader(stream, buffer_size=_READ_BUFFER_BYTES)
        except BaseException:
            stream.close()
            raise

    def _create_writer(self, root_execution_id: str, *, schema: int) -> RootJournalWriter:
        stream = self._open(_filename(root_execution_id, schema=schema), create=True)
        try:
            if self._directory_fd is not None:
                os.fsync(self._directory_fd)
        except BaseException:
            stream.close()
            raise
        return RootJournalWriter(self, root_execution_id, stream, schema=schema)

    def create_root(self, root_execution_id: str) -> RootJournalWriter:
        """Create a new root only; an existing file is not an execution recovery."""
        with self._lock:
            writer = self._create_writer(root_execution_id, schema=BUSINESS_EVENT_SCHEMA)
            self._writers[root_execution_id] = writer
            return writer

    def _decode(self, line: bytes, offset: int, root: str | None, *, schema: int = BUSINESS_EVENT_SCHEMA) -> JournalEvent:
        value = json.loads(line)
        if not isinstance(value, dict) or set(value) != {
            "schema", "root_execution_id", "execution_id", "parent_execution_id",
            "attempt_id", "event_id", "kind", "timestamp", "sequence", "payload",
        } or type(value["schema"]) is not int or value["schema"] != schema:
            raise ValueError("invalid journal schema")
        for key in ("root_execution_id", "execution_id", "event_id"):
            _identity(value[key], key)
        for key in ("parent_execution_id", "attempt_id"):
            if value[key] is not None:
                _identity(value[key], key)
        if root is not None and value["root_execution_id"] != root:
            raise ValueError("root mismatch")
        kind, payload = value["kind"], value["payload"]
        if not isinstance(payload, dict):
            raise ValueError("invalid business event")
        if schema == TOOL_IMAGE_RECEIPT_SCHEMA:
            if kind != _TOOL_IMAGE_RECEIPT_KIND:
                raise ValueError("invalid tool image receipt event kind")
            _validate_tool_image_receipt(payload, value["execution_id"], value["attempt_id"])
        elif kind not in EVENT_KINDS and kind != _TOOL_IMAGE_RECEIPT_KIND:
            raise ValueError("invalid business event kind")
        # Inline v1 delivery events are read-only development history.
        if (kind in ATTEMPT_KINDS or kind == _TOOL_IMAGE_RECEIPT_KIND) and value["attempt_id"] is None:
            raise ValueError("missing attempt identity")
        if value["execution_id"] != value["root_execution_id"] and value["parent_execution_id"] is None:
            raise ValueError("missing child parent identity")
        if type(value["sequence"]) is not int or value["sequence"] < 1:
            raise ValueError("invalid sequence")
        if _timestamp(datetime.fromisoformat(value["timestamp"])) != value["timestamp"]:
            raise ValueError("noncanonical timestamp")
        return JournalEvent(JournalLocation(
            **{key: value[key] for key in JournalLocation.__dataclass_fields__
               if key not in {"offset", "length"}}, offset=offset, length=len(line),
        ), payload)

    @staticmethod
    def _index(value: object, root: str | None = None) -> tuple[str, datetime, int]:
        if not isinstance(value, dict) or set(value) != {
            "journal_index", "root_execution_id", "latest_timestamp", "event_count",
        } or type(value["journal_index"]) is not int or value["journal_index"] != 1:
            raise ValueError("invalid journal index")
        found_root = _identity(value["root_execution_id"], "root_execution_id")
        if root is not None and root != found_root:
            raise ValueError("journal index root mismatch")
        latest = datetime.fromisoformat(value["latest_timestamp"])
        if _timestamp(latest) != value["latest_timestamp"]:
            raise ValueError("invalid index timestamp")
        count = value["event_count"]
        if type(count) is not int or count < 1:
            raise ValueError("invalid index count")
        return found_root, latest, count

    def read(self, root_execution_id: str, *, execution_id: str | None = None,
             attempt_id: str | None = None, offset: int = 0, limit: int = 100,
             scan_limit: int = 1000, scan_byte_limit: int = 4 * 1024 * 1024,
             schema: int = BUSINESS_EVENT_SCHEMA,
             ) -> JournalReadPage:
        """Bounded history page, including pages with no matching events.

        Continue while next_offset is not None, even if events is empty. Each page
        scans at most scan_limit records and scan_byte_limit bytes plus one record
        (bounded separately by max_event_bytes). No directory lock spans the scan.
        A tail diagnostic never repairs history or resumes execution.

        The private image-delivery stream has its own offsets and sequence. Missing
        receipt data does not prove non-execution or native acknowledgement.
        """
        if (type(limit) is not int or not 1 <= limit <= 1000
                or type(offset) is not int or offset < 0
                or type(scan_limit) is not int or not 1 <= scan_limit <= 1000
                or type(scan_byte_limit) is not int or not 1 <= scan_byte_limit <= 32 * 1024 * 1024):
            raise ValueError("invalid journal page bound")
        with self._lock:
            try:
                stream = self._open(_filename(root_execution_id, schema=schema))
            except FileNotFoundError:
                if schema == TOOL_IMAGE_RECEIPT_SCHEMA:
                    return JournalReadPage((), (), None)
                raise
            writer = self._writers.get(root_execution_id)
        decode = self._decode if schema == BUSINESS_EVENT_SCHEMA else partial(self._decode, schema=schema)
        with stream, (writer._lock if writer is not None else nullcontext()):
            if offset:
                stream.seek(offset - 1)
                if stream.read(1) != b"\n":
                    raise ValueError("offset must follow a complete record")
            stream.seek(offset)
            events: list[JournalEvent] = []
            previous_sequence: int | None = None
            scanned = 0
            while True:
                start = stream.tell()
                line = stream.readline(self.max_event_bytes + 1)
                if not line:
                    return JournalReadPage(tuple(events), (), None)
                if len(line) > self.max_event_bytes or not line.endswith(b"\n"):
                    code = "oversized_record" if len(line) > self.max_event_bytes else "partial_tail"
                    return JournalReadPage(tuple(events), (JournalDiagnostic(code, start),), None)
                try:
                    # The close-time index is metadata, not a business event.
                    if line.startswith(b'{"journal_index":'):
                        _, _, count = self._index(json.loads(line), root_execution_id)
                        if previous_sequence is not None and count != previous_sequence:
                            raise ValueError("index sequence mismatch")
                        if stream.read(1):
                            raise ValueError("index is not the final record")
                        return JournalReadPage(tuple(events), (), None)
                    event = decode(line, start, root_execution_id)
                    if ((previous_sequence is None and offset == 0 and event.location.sequence != 1)
                            or (previous_sequence is not None
                                and event.location.sequence != previous_sequence + 1)):
                        raise ValueError("sequence gap")
                    previous_sequence = event.location.sequence
                except (ValueError, TypeError, KeyError, OverflowError, RecursionError):
                    return JournalReadPage(tuple(events), (JournalDiagnostic("invalid_record", start),), None)
                scanned += 1
                if ((execution_id is None or event.location.execution_id == execution_id)
                        and (attempt_id is None or event.location.attempt_id == attempt_id)):
                    events.append(event)
                    if len(events) == limit:
                        return JournalReadPage(tuple(events), (), stream.tell())
                if scanned >= scan_limit or stream.tell() - offset >= scan_byte_limit:
                    return JournalReadPage(tuple(events), (), stream.tell())

    def read_at(self, location: JournalLocation) -> JournalEvent:
        """Read exactly one indexed record, without reading the preceding history."""
        if location.offset < 0 or not 1 <= location.length <= self.max_event_bytes:
            raise ValueError("invalid journal location")
        with self._lock:
            stream = self._open(_filename(location.root_execution_id, schema=location.schema))
        decode = self._decode if location.schema == BUSINESS_EVENT_SCHEMA else partial(self._decode, schema=location.schema)
        with stream:
            stream.seek(location.offset)
            line = stream.read(location.length)
            if len(line) != location.length or not line.endswith(b"\n"):
                raise JournalError("indexed record is incomplete")
            event = decode(line, location.offset, location.root_execution_id)
            if event.location != location:
                raise JournalError("indexed record identity changed")
            return event

    def catalog(self, *, after_name: str | None = None, limit: int = 100) -> JournalCatalogPage:
        """Bounded first-record discovery; entries never authorize execution."""
        if type(limit) is not int or not 1 <= limit <= 1000:
            raise ValueError("invalid journal catalog bound")
        with self._lock:
            self._ensure_open()
            names = sorted(name for name in os.listdir(self.directory if os.name == "nt" else self._directory_fd)
                           if len(name) == 70 and name.endswith(".jsonl")
                           and (after_name is None or name > after_name))
        entries = []
        source_incomplete = False
        for name in names[:limit]:
            try:
                with self._lock, self._open(name) as stream:
                    info = os.fstat(stream.fileno())
                    line = stream.readline(self.max_event_bytes + 1)
                    if len(line) > self.max_event_bytes or not line.endswith(b"\n"):
                        source_incomplete = True
                        continue
                    first = self._decode(line, 0, None)
                    if first.location.sequence != 1 or _filename(first.location.root_execution_id) != name:
                        source_incomplete = True
                        continue
                    entries.append(JournalCatalogEntry(first.location.root_execution_id, first,
                        datetime.fromtimestamp(info.st_mtime, timezone.utc)))
            except (OSError, JournalError, ValueError, TypeError, KeyError):
                source_incomplete = True
                continue
        return JournalCatalogPage(tuple(entries), names[limit - 1] if len(names) > limit else None,
            source_incomplete=source_incomplete)

    def retained_execution_ids(self, *, now: datetime) -> frozenset[str]:
        """Low-frequency retention scan, not an execution-state reconstruction.

        Any recent activity in a root keeps every child artifact scope, including
        a child that finished more than seven days before its parent's last use.
        """
        cutoff = datetime.fromisoformat(_timestamp(now)) - RETENTION
        executions = set()
        after = None
        while True:
            catalog = self.catalog(after_name=after)
            for entry in catalog.entries:
                if entry.modified_at < cutoff:
                    continue
                offset = 0
                while True:
                    page = self.read(entry.root_execution_id, offset=offset, limit=1000)
                    executions.update(event.location.execution_id for event in page.events)
                    if page.next_offset is None:
                        break
                    offset = page.next_offset
            if catalog.next_name is None:
                return frozenset(executions)
            after = catalog.next_name

    def _unlink_unchanged(self, name: str, identity: os.stat_result) -> None:
        # Refuse a replaced/redirected leaf before the unlink boundary.
        if os.name == "nt":
            target = self.directory / name
            current = target.lstat()
        else:
            current = os.stat(name, dir_fd=self._directory_fd, follow_symlinks=False)
        if (not stat.S_ISREG(current.st_mode) or current.st_nlink != 1
                or (current.st_dev, current.st_ino) != (identity.st_dev, identity.st_ino)):
            raise JournalError("history changed before cleanup")
        if os.name == "nt":
            target.unlink()
        else:
            os.unlink(name, dir_fd=self._directory_fd)

    def cleanup(self, *, now: datetime, protection: RetentionProtection) -> JournalCleanupResult:
        """Delete expired histories under the caller's owner lock.

        The caller supplies the clock and complete protection sets. Each file's
        small tail-index/read/unlink boundary holds the directory lock, but no
        whole-body scan does. Crash-partial files use their last modification
        time and protected hashed filenames; no missing task identity is invented.
        This is retention housekeeping, not a full historical integrity audit.
        """
        cutoff = datetime.fromisoformat(_timestamp(now)) - RETENTION
        deleted: list[str] = []
        deleted_names: list[str] = []
        retained: list[str] = []
        expired_roots: set[str] = set()
        protected_names = {_filename(root) for root in protection.active_root_ids | protection.unresolved_root_ids | protection.unacknowledged_root_ids}
        with self._lock:
            self._ensure_open()
            names = os.listdir(self.directory if os.name == "nt" else self._directory_fd)
        for name in names:
            if (len(name) != 70 or not name.endswith(".jsonl")
                    or any(character not in "0123456789abcdef" for character in name[:-6])):
                continue
            with self._lock:
                try:
                    with self._open(name) as stream:
                        identity = os.fstat(stream.fileno())
                        stream.seek(max(0, identity.st_size - _INDEX_TAIL_BYTES))
                        tail = stream.read(_INDEX_TAIL_BYTES)
                        try:
                            if not tail.endswith(b"\n"):
                                raise ValueError("partial tail")
                            root, latest, _ = self._index(json.loads(tail.split(b"\n")[-2]))
                        except (ValueError, TypeError, KeyError, IndexError):
                            # A crashed process cannot finalize its footer. Its
                            # first event supplies identity, never live authority;
                            # the last file modification bounds retention age.
                            stream.seek(0)
                            first_line = stream.readline(self.max_event_bytes + 1)
                            try:
                                if len(first_line) > self.max_event_bytes or not first_line.endswith(b"\n"):
                                    raise ValueError("partial first event")
                                first = self._decode(first_line, 0, None)
                                root = first.location.root_execution_id
                            except (ValueError, TypeError, KeyError):
                                root = None
                            latest = datetime.fromtimestamp(identity.st_mtime, timezone.utc)
                        if root is not None and _filename(root) != name:
                            raise JournalError("invalid history identity")
                    if (latest >= cutoff
                            or name in protected_names
                            or name in {_filename(item) for item in self._writers}):
                        retained.append(name)
                        continue
                    self._unlink_unchanged(name, identity)
                    if root is not None:
                        deleted.append(root)
                        expired_roots.add(name)
                    deleted_names.append(name)
                except (OSError, JournalError, ValueError, TypeError, KeyError, OverflowError, RecursionError):
                    retained.append(name)
        # Retire receipts only alongside a root whose expiry this owner just
        # established. A previously absent root is not deletion evidence.
        for name in names:
            if not name.endswith(_TOOL_IMAGE_RECEIPT_SUFFIX):
                continue
            if name.removesuffix(_TOOL_IMAGE_RECEIPT_SUFFIX) + ".jsonl" not in expired_roots:
                retained.append(name)
                continue
            with self._lock:
                try:
                    with self._open(name) as stream:
                        identity = os.fstat(stream.fileno())
                    self._unlink_unchanged(name, identity)
                    deleted_names.append(name)
                except (OSError, JournalError):
                    retained.append(name)
        return JournalCleanupResult(tuple(deleted), tuple(retained), tuple(deleted_names))

    def close(self) -> None:
        with self._lock:
            if self._closed:
                return
            errors: list[BaseException] = []
            try:
                for writer in tuple(self._writers.values()):
                    try:
                        writer.close()
                    except BaseException as exc:
                        errors.append(exc)
            finally:
                self._closed = True
                try:
                    self._authority.__exit__(None, None, None)
                except BaseException as exc:
                    errors.append(exc)
            if errors:
                for error in errors[1:]:
                    errors[0].add_note(f"additional journal close failure: {error}")
                raise errors[0]


class RootJournalWriter:
    """Single root append stream; its index stores locations, never payloads."""

    def __init__(self, journal: BusinessJournal, root: str, stream: BinaryIO, *, schema: int = BUSINESS_EVENT_SCHEMA):
        self._journal = journal
        self.root_execution_id = root
        self._stream = stream
        self._schema = schema
        self._tool_images: RootJournalWriter | None = None
        self._index: dict[str, JournalLocation] = {}
        self._receipted_tool_attempts: set[tuple[str, str]] = set()
        self._offset = 0
        self._sequence = 0
        self._closed = False
        self._poisoned = False
        self._lock = threading.RLock()
        self._latest_timestamp: str | None = None

    @property
    def can_append(self) -> bool:
        with self._lock:
            return not self._closed and not self._poisoned

    def append(self, *, kind: str, execution_id: str, event_id: str,
               timestamp: datetime, payload: Mapping[str, object],
               parent_execution_id: str | None = None,
               attempt_id: str | None = None) -> JournalLocation:
        with self._lock:
            if self._closed or self._poisoned:
                raise JournalError("writer is closed or has an uncertain write")
            _identity(execution_id, "execution_id")
            _identity(event_id, "event_id")
            if self.locate(event_id) is not None:
                raise DuplicateJournalEvent(event_id)
            if kind != _TOOL_IMAGE_RECEIPT_KIND and (self._schema != BUSINESS_EVENT_SCHEMA or kind not in EVENT_KINDS):
                raise ValueError("not an actual business event kind")
            for name, value in (("parent_execution_id", parent_execution_id), ("attempt_id", attempt_id)):
                if value is not None:
                    _identity(value, name)
            if execution_id != self.root_execution_id and parent_execution_id is None:
                raise ValueError("child business events require their parent identity")
            if (kind in ATTEMPT_KINDS or kind == _TOOL_IMAGE_RECEIPT_KIND) and attempt_id is None:
                raise ValueError("external calls and outcomes require an attempt identity")
            if not isinstance(payload, Mapping):
                raise ValueError("payload must be an already-safe business mapping")
            timestamp_text = _timestamp(timestamp)
            receipt_key = None
            if kind == _TOOL_IMAGE_RECEIPT_KIND:
                _validate_tool_image_receipt(payload, execution_id, attempt_id)
                if self._schema == BUSINESS_EVENT_SCHEMA:
                    # Keep image evidence on its own stream; older readers can
                    # still reach the original terminal report and acknowledgement.
                    if self._tool_images is None:
                        self._tool_images = self._journal._create_writer(self.root_execution_id,
                            schema=TOOL_IMAGE_RECEIPT_SCHEMA)
                    return self._tool_images.append(kind=kind, execution_id=execution_id, event_id=event_id,
                        timestamp=timestamp, payload=payload, parent_execution_id=parent_execution_id, attempt_id=attempt_id)
                receipt_key = (execution_id, payload["tool_attempt_ref"])
                if receipt_key in self._receipted_tool_attempts:
                    raise DuplicateJournalEvent("tool image attempt already has a delivery receipt")
            value = dict(schema=self._schema, root_execution_id=self.root_execution_id,
                         execution_id=execution_id, parent_execution_id=parent_execution_id,
                         attempt_id=attempt_id, event_id=event_id, kind=kind,
                         timestamp=timestamp_text, sequence=self._sequence + 1,
                         payload=dict(payload))
            encoded = (json.dumps(value, ensure_ascii=False, allow_nan=False,
                                  separators=(",", ":")) + "\n").encode("utf-8")
            if len(encoded) > self._journal.max_event_bytes:
                raise ValueError("business event exceeds configured byte bound")
            location = JournalLocation(self.root_execution_id, execution_id,
                                       parent_execution_id, attempt_id, event_id, kind,
                                       timestamp_text, self._sequence + 1,
                                       self._offset, len(encoded), self._schema)
            try:
                _write_record(self._stream, encoded)
            except BaseException as exc:
                self._poisoned = True
                raise JournalWriteUncertain("business write outcome uncertain; writer disabled") from exc
            self._index[event_id] = location
            if receipt_key is not None:
                self._receipted_tool_attempts.add(receipt_key)
            self._offset += len(encoded)
            self._sequence += 1
            if self._latest_timestamp is None or timestamp_text > self._latest_timestamp:
                self._latest_timestamp = timestamp_text
            return location

    def locate(self, event_id: str) -> JournalLocation | None:
        with self._lock:
            return self._index.get(event_id) or (None if self._tool_images is None else self._tool_images.locate(event_id))

    def close(self) -> None:
        try:
            self._close_stream()
        finally:
            with self._journal._lock:
                if self._journal._writers.get(self.root_execution_id) is self:
                    self._journal._writers.pop(self.root_execution_id, None)

    def _close_stream(self) -> None:
        with self._lock:
            if self._closed:
                return
            self._closed = True
            try:
                if not self._poisoned and self._latest_timestamp is not None:
                    encoded = (json.dumps({
                        "journal_index": 1,
                        "root_execution_id": self.root_execution_id,
                        "latest_timestamp": self._latest_timestamp,
                        "event_count": self._sequence,
                    }, ensure_ascii=False, allow_nan=False, separators=(",", ":")) + "\n").encode("utf-8")
                    try:
                        _write_record(self._stream, encoded)
                    except BaseException as exc:
                        self._poisoned = True
                        raise JournalWriteUncertain("journal index write uncertain") from exc
            finally:
                try:
                    self._stream.close()
                finally:
                    self._index.clear()
                    self._receipted_tool_attempts.clear()
                    if self._tool_images is not None:
                        self._tool_images._close_stream()
