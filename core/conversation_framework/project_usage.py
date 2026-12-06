"""Project-level token projections and counts-only retirement of owned sources."""

from __future__ import annotations

from collections import OrderedDict
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from pathlib import Path
import re
from threading import RLock

from core.yichen_llm_workbench.v2.agent_runtime.contracts import valid_object_id
from core.yichen_llm_workbench.v2.conversations.history import ConversationHistory, HistoryError, _load_json, _regular, _signature
from core.yichen_llm_workbench.v2.store.store import (
    _PinnedDirectoryAuthority, _atomic_write_bytes, _fsync_directory, _read_pinned_regular_file,
)

from .storage import STORAGE_FAILURES, canonical, digest


TOKEN_FIELDS = ("input_tokens", "output_tokens", "total_tokens", "cached_input_tokens", "reasoning_output_tokens")
_KINDS = ("model", "compaction", "approval_review")
_STATES = ("reported", "unreported", "unknown")
_REQUEST_FIELDS = ("total", *_STATES, *_KINDS)
_ARCHIVE_VERSION = 1
_MAX_SAFE = 2**53 - 1
_MAX_ARCHIVE_BYTES = 16 * 1024
_CACHE_SOURCES = 128
_CACHE_FACTS = 32_768
_READ_EVENT_BUDGET = 8192
_SHA = re.compile(r"[a-f0-9]{64}\Z")
_FILE = re.compile(r"([a-f0-9]{32})\.(stage|usage)\.json\Z")
# _atomic_write_bytes can leave this exact sibling after a process stops before replace.
_ORPHAN = re.compile(r"\.[a-f0-9]{32}\.(?:stage|usage)\.json\.[0-9]+\.[0-9]+\.[a-f0-9]{32}\.tmp\Z")


class ProjectUsageError(RuntimeError):
    pass


def _count(value: object) -> bool:
    return type(value) is int and 0 <= value <= _MAX_SAFE


def _id(value: str) -> str:
    if not valid_object_id(value):
        raise ProjectUsageError("project_usage.invalid_source")
    return value


def owner_scope(workspace_id: str, project_id: str, conversation_id: str, owner_id: str) -> str:
    return digest(["workbench.project-usage.owner.v1", workspace_id, _id(project_id), _id(conversation_id), owner_id])


@dataclass(frozen=True, slots=True)
class UsageSource:
    project_id: str
    conversation_id: str | None
    history_id: str
    owner_scope_sha256: str | None
    missing_ok: bool = False

    def __post_init__(self):
        _id(self.project_id)
        _id(self.history_id)
        if ((self.conversation_id is None) != (self.owner_scope_sha256 is None)
                or (self.conversation_id is not None and not valid_object_id(self.conversation_id))
                or (self.owner_scope_sha256 is not None and (type(self.owner_scope_sha256) is not str
                                                            or not _SHA.fullmatch(self.owner_scope_sha256)))
                or type(self.missing_ok) is not bool):
            raise ProjectUsageError("project_usage.invalid_source")


@dataclass(frozen=True, slots=True)
class _Fact:
    kind: str
    state: str
    values: tuple[int | None, ...]


def _fact(event: dict) -> tuple[str, _Fact] | None:
    payload = event["payload"]
    step, kind = payload.get("step_id"), payload.get("kind")
    if not valid_object_id(step) or kind not in _KINDS:
        return None
    if event["kind"] != "model.usage":
        return None
    values = tuple(payload.get(field) for field in TOKEN_FIELDS)
    state = payload.get("status")
    if (state not in _STATES or any(value is not None and not _count(value) for value in values)
            or (state == "reported") != any(value is not None for value in values)):
        return None
    return step, _Fact(kind, state, values)


class _Counts:
    def __init__(self):
        self.totals = dict.fromkeys(TOKEN_FIELDS, 0)
        self.coverage = dict.fromkeys(TOKEN_FIELDS, 0)
        self.requests = dict.fromkeys(_REQUEST_FIELDS, 0)

    def note(self, fact: _Fact, sign: int) -> None:
        for key in ("total", fact.state, fact.kind):
            self.requests[key] += sign
        for key, value in zip(TOKEN_FIELDS, fact.values, strict=True):
            if value is not None:
                self.coverage[key] += sign
                self.totals[key] += sign * value

    def absorb(self, value: dict) -> None:
        for key in TOKEN_FIELDS:
            self.coverage[key] += value["coverage"][key]
            if value["totals"][key] is not None:
                self.totals[key] += value["totals"][key]
        for key in _REQUEST_FIELDS:
            self.requests[key] += value["requests"][key]

    def values(self, *, wire: bool = False) -> dict:
        # Python and the disk format retain exact totals even beyond the JS
        # integer range. The renderer receives unknown, never rounded values.
        def exposed(value):
            return value if not wire or _count(value) else None

        return {"totals": {key: exposed(value) if self.coverage[key] else None for key, value in self.totals.items()},
                "coverage": dict(self.coverage), "requests": dict(self.requests)}


@dataclass(slots=True)
class _Live:
    facts: dict[str, _Fact]
    counts: _Counts
    sequence: int = 0
    identity: tuple[int, int] | None = None
    invalid: bool = False
    incomplete: bool = False
    paused: bool = False
    read_generation: int = 0

    def accept(self, event: dict) -> None:
        decoded = _fact(event)
        if decoded is None:
            self.invalid = True
            return
        step, next_fact = decoded
        previous = self.facts.get(step)
        if previous is not None:
            if previous.kind != next_fact.kind:
                self.invalid = True
                return
            if previous == next_fact:
                return
            self.counts.note(previous, -1)
        self.facts[step] = next_fact
        self.counts.note(next_fact, 1)


def _valid_archived_counts(value) -> bool:
    if type(value) is not dict or value.keys() != {"totals", "coverage", "requests"}:
        return False
    totals, coverage, requests = value["totals"], value["coverage"], value["requests"]
    if (type(totals) is not dict or totals.keys() != set(TOKEN_FIELDS)
            or type(coverage) is not dict or coverage.keys() != set(TOKEN_FIELDS)
            or type(requests) is not dict or requests.keys() != set(_REQUEST_FIELDS)
            or any(not _count(amount) for amount in requests.values())
            or sum(requests[key] for key in _STATES) != requests["total"]
            or sum(requests[key] for key in _KINDS) != requests["total"]):
        return False
    return all(_count(coverage[key]) and coverage[key] <= requests["reported"]
               and ((totals[key] is None and coverage[key] == 0)
                    or (type(totals[key]) is int and coverage[key] > 0
                        and 0 <= totals[key] <= coverage[key] * _MAX_SAFE)) for key in TOKEN_FIELDS)


class ProjectUsageStore:
    """The conversation owner serializes lifecycle decisions around this store.

    Live history is authoritative. A closed source keeps only an immutable
    aggregate and scope digest. A stage file is never visible in a rollup.
    """

    def __init__(self, root: Path):
        self._root = root.absolute()
        self._lock = RLock()
        self._live: OrderedDict[tuple[str, str], _Live] = OrderedDict()
        self._read_generation = 0

    def _cache(self, key, value: _Live) -> None:
        self._live.pop(key, None)
        if len(value.facts) <= _CACHE_FACTS:
            self._live[key] = value
        while (len(self._live) > _CACHE_SOURCES
               or sum(len(item.facts) for item in self._live.values()) > _CACHE_FACTS):
            self._live.popitem(last=False)

    def _scan(self, source: UsageSource, history: ConversationHistory, *, budget: list[int] | None = None) -> _Live:
        key = source.project_id, source.history_id
        live = self._live.get(key) or _Live({}, _Counts())
        try:
            try:
                page = history.usage_events(source.history_id, after_sequence=live.sequence)
            except HistoryError as error:
                if not live.sequence or str(error) != "conversation.cursor_ahead":
                    raise
                live = _Live({}, _Counts())
                page = history.usage_events(source.history_id)
            if live.identity is not None and live.identity != page.history_identity:
                live = _Live({}, _Counts())
                page = history.usage_events(source.history_id)
            live.identity = page.history_identity
            while True:
                if page.history_identity != live.identity:
                    raise ProjectUsageError("project_usage.source_changed")
                for event in page.events:
                    live.accept(event)
                if budget is not None:
                    budget[0] -= max(1, len(page.events))
                live.sequence = page.next_sequence
                live.paused = page.has_more and budget is not None and budget[0] <= 0
                live.incomplete = live.invalid or page.tail_incomplete or page.legacy_coverage or live.paused
                if not page.has_more or live.paused:
                    break
                page = history.usage_events(source.history_id, after_sequence=live.sequence,
                                            through_sequence=page.through_sequence)
        except FileNotFoundError:
            self._live.pop(key, None)
            if live.sequence or not source.missing_ok:
                raise
            return _Live({}, _Counts())
        except Exception:
            self._live.pop(key, None)
            raise
        self._cache(key, live)
        return live

    def _directory(self, project_id: str) -> Path:
        return self._root / _id(project_id)

    def _path(self, source: UsageSource, *, stage: bool = False) -> Path:
        return self._directory(source.project_id) / (_id(source.history_id) + (".stage.json" if stage else ".usage.json"))

    @staticmethod
    def _archive(source: UsageSource, live: _Live, *, incomplete: bool = False) -> dict:
        body = {"version": _ARCHIVE_VERSION, "project_id": source.project_id, "conversation_id": source.conversation_id,
                "history_id": source.history_id, "owner_scope_sha256": source.owner_scope_sha256,
                "sequence": live.sequence, "incomplete": incomplete or live.incomplete,
                "counts": live.counts.values()}
        return {**body, "snapshot_sha256": digest(body)}

    @staticmethod
    def _read_archive(path: Path, project_id: str, history_id: str) -> dict:
        _regular(path)
        value = _load_json(_read_pinned_regular_file(path, max_bytes=_MAX_ARCHIVE_BYTES))
        if (type(value) is not dict or value.keys() != {"version", "project_id", "conversation_id", "history_id",
                "owner_scope_sha256", "sequence", "incomplete", "counts", "snapshot_sha256"}
                or type(value["version"]) is not int or value["version"] != _ARCHIVE_VERSION
                or value["project_id"] != project_id or value["history_id"] != history_id
                or not _count(value["sequence"]) or type(value["incomplete"]) is not bool
                or not _valid_archived_counts(value["counts"])
                or digest({key: item for key, item in value.items() if key != "snapshot_sha256"}) != value["snapshot_sha256"]):
            raise ProjectUsageError("project_usage.archive_invalid")
        UsageSource(project_id, value["conversation_id"], history_id, value["owner_scope_sha256"])
        return value

    @staticmethod
    def _write_archive(path: Path, record: dict) -> None:
        encoded = canonical(record)
        if len(encoded) > _MAX_ARCHIVE_BYTES:
            raise ProjectUsageError("project_usage.archive_invalid")
        with _PinnedDirectoryAuthority((path.parent,), create=True) as owner:
            try:
                _regular(path)
            except FileNotFoundError:
                pass
            _atomic_write_bytes(path, encoded, stage="conversation.project_usage")
            owner.verify_live_epoch_hold()
            if _read_pinned_regular_file(path, max_bytes=_MAX_ARCHIVE_BYTES) != encoded:
                raise ProjectUsageError("project_usage.archive_unknown")

    @staticmethod
    def _remove_owned(path: Path) -> None:
        try:
            _regular(path.parent, directory=True)
            with _PinnedDirectoryAuthority((path.parent,), create=False) as owner:
                _regular(path)
                owner.verify_live_epoch_hold()
                path.unlink()
                _fsync_directory(path.parent)
        except FileNotFoundError:
            pass

    def stage(self, source: UsageSource, history: ConversationHistory) -> None:
        """Bind a child to its real session before its directory tombstone."""
        if source.conversation_id is None or source.conversation_id == source.history_id:
            raise ProjectUsageError("project_usage.invalid_source")
        with self._lock:
            self._write_archive(self._path(source, stage=True), self._archive(source, self._scan(source, history)))

    def _existing(self, source: UsageSource) -> dict | None:
        try:
            return self._read_archive(self._path(source), source.project_id, source.history_id)
        except FileNotFoundError:
            return None

    def retain(self, source: UsageSource, history: ConversationHistory) -> None:
        """Make the source durable before unlink; safe to call again after unlink."""
        with self._lock:
            stored = self._existing(source)
            if stored is not None:
                if (stored["conversation_id"] != source.conversation_id
                        or stored["owner_scope_sha256"] != source.owner_scope_sha256):
                    raise ProjectUsageError("project_usage.source_conflict")
                self._remove_owned(self._path(source, stage=True))
                return
            try:
                live = self._scan(source, history)
                incomplete = source.conversation_id is None
            except FileNotFoundError:
                # Legacy cleanup may have unlinked before this feature existed.
                # Preserve the known coverage gap rather than inventing zero.
                live, incomplete = _Live({}, _Counts()), True
            self._write_archive(self._path(source), self._archive(source, live, incomplete=incomplete))
            self._live.pop((source.project_id, source.history_id), None)
            self._remove_owned(self._path(source, stage=True))

    def retain_child(self, project_id: str, history_id: str, history: ConversationHistory) -> None:
        with self._lock:
            unknown = UsageSource(project_id, None, history_id, None)
            if self._existing(unknown) is not None:
                self._remove_owned(self._path(unknown, stage=True))
                return
            try:
                stored = self._read_archive(self._path(unknown, stage=True), project_id, history_id)
            except FileNotFoundError:
                self.retain(unknown, history)
                return
            self._write_archive(self._path(unknown), stored)
            self._live.pop((project_id, history_id), None)
            self._remove_owned(self._path(unknown, stage=True))

    def _archives(self, project_id: str) -> Iterable[tuple[str | None, Path]]:
        directory = self._directory(project_id)
        try:
            _regular(directory, directory=True)
        except FileNotFoundError:
            return
        with _PinnedDirectoryAuthority((directory,), create=False) as owner:
            for path in directory.iterdir():
                match = _FILE.fullmatch(path.name)
                if match is None:
                    if _ORPHAN.fullmatch(path.name):
                        try:
                            _regular(path)
                        except STORAGE_FAILURES:
                            pass  # A redirected or linked entry is not an owned orphan.
                        else:
                            continue
                    yield None, path
                elif match[2] == "usage":
                    yield match[1], path
            owner.verify_live_epoch_hold()

    def read(self, project_id: str, sources: Iterable[UsageSource], history: ConversationHistory, *,
             allow_retired: Callable[[str | None, str | None, str | None], bool], incomplete_sources: int = 0) -> dict:
        with self._lock:
            known = {}
            for source in sources:
                if source.project_id != project_id or source.history_id in known:
                    raise ProjectUsageError("project_usage.source_conflict")
                known[source.history_id] = source
            aggregate = _Counts()
            source_counts = {"live": len(known), "retired": 0, "incomplete": incomplete_sources}
            self._read_generation += 1
            budget = [_READ_EVENT_BUDGET]

            def freshness(source):
                cached = self._live.get((source.project_id, source.history_id))
                return 0 if cached is None else cached.read_generation

            for source in sorted(known.values(), key=freshness):
                try:
                    if budget[0] <= 0:
                        live = self._live.get((source.project_id, source.history_id))
                        if live is not None:
                            aggregate.absorb(live.counts.values())
                        source_counts["incomplete"] += 1
                        continue
                    live = self._scan(source, history, budget=budget)
                    live.read_generation = self._read_generation
                except (*STORAGE_FAILURES, ProjectUsageError):
                    source_counts["incomplete"] += 1
                    budget[0] -= 1
                    continue
                aggregate.absorb(live.counts.values())
                source_counts["incomplete"] += int(live.incomplete)
            for history_id, path in self._archives(project_id):
                if history_id is None:
                    if allow_retired(None, None, None):
                        source_counts["incomplete"] += 1
                    continue
                if history_id in known:
                    continue  # Never count a source from both authorities.
                try:
                    value = self._read_archive(path, project_id, history_id)
                except (*STORAGE_FAILURES, ProjectUsageError, TypeError, ValueError, RecursionError):
                    if allow_retired(history_id, None, None):
                        source_counts["incomplete"] += 1
                    continue  # Corrupt scope evidence cannot authorize any non-core reader.
                if not allow_retired(history_id, value["conversation_id"], value["owner_scope_sha256"]):
                    continue
                aggregate.absorb(value["counts"])
                source_counts["retired"] += 1
                source_counts["incomplete"] += int(value["incomplete"])
            totals = aggregate.values(wire=True)
            partial = (source_counts["incomplete"] > 0
                or any(totals["coverage"][key] != totals["requests"]["total"] for key in TOKEN_FIELDS[:3])
                or any(totals["coverage"][key] and totals["totals"][key] is None for key in TOKEN_FIELDS))
            return {"project_id": project_id, **totals, "sources": source_counts, "partial": partial}

    def delete(self, project_id: str) -> None:
        with self._lock:
            directory = self._directory(project_id)
            try:
                _regular(directory, directory=True)
            except FileNotFoundError:
                pass
            else:
                with _PinnedDirectoryAuthority((directory,), create=False) as owner:
                    paths = tuple(directory.iterdir())
                    if any(not (_FILE.fullmatch(path.name) or _ORPHAN.fullmatch(path.name)) for path in paths):
                        raise ProjectUsageError("project_usage.unrecognized_file")
                    identities = tuple((path, _signature(_regular(path))) for path in paths)
                    owner.verify_live_epoch_hold()
                    for path, identity in identities:
                        if _signature(_regular(path)) != identity:
                            raise ProjectUsageError("project_usage.archive_unknown")
                        path.unlink()
                directory.rmdir()
                _fsync_directory(directory.parent)
            for key in tuple(self._live):
                if key[0] == project_id:
                    self._live.pop(key)
