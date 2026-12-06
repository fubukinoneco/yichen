"""Agent ownership metadata and bounded, authorized relationship views."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import asdict, dataclass, replace
from enum import StrEnum
import hashlib
import json
import os
from pathlib import Path
from threading import RLock
from typing import TypeVar
from uuid import uuid4

from ..identity_contracts import AgentNameSnapshot
from ..name_catalog import NameCatalog, NameCatalogError, NamePool, available_name_snapshots
from ..prompting import AgentRole
from ..store.store import _atomic_write_bytes, _read_pinned_regular_file
from .history import HistoryError, _load_json, _own_writer, _regular, require_id


class AgentConflict(RuntimeError):
    pass


class AgentDenied(RuntimeError):
    pass


class AgentState(StrEnum):
    IDLE = "idle"
    QUEUED = "queued"
    RUNNING = "running"
    WAITING = "waiting"
    CANCELLING = "cancelling"
    COMPLETED = "completed"
    FAILED = "failed"
    INTERRUPTED = "interrupted"


ACTIVE = frozenset({AgentState.QUEUED, AgentState.RUNNING, AgentState.WAITING, AgentState.CANCELLING})
_TERMINAL = frozenset({AgentState.COMPLETED, AgentState.FAILED, AgentState.INTERRUPTED})
_ADVANCE = {
    AgentState.QUEUED: _TERMINAL | {AgentState.RUNNING, AgentState.WAITING, AgentState.CANCELLING},
    AgentState.RUNNING: _TERMINAL | {AgentState.WAITING, AgentState.CANCELLING},
    AgentState.WAITING: _TERMINAL | {AgentState.RUNNING, AgentState.CANCELLING},
    AgentState.CANCELLING: _TERMINAL,
}
_ROLE_VALUES = frozenset(role.value for role in AgentRole)
_MAX_CURSORS = 256


def _epoch_valid(value: object) -> bool:
    return type(value) is int and value >= 0


def _subject_valid(value: object) -> bool:
    return type(value) is str and 1 <= len(value) <= 256 and bool(value.strip()) and "\x00" not in value


def _role_valid(value: object) -> bool:
    return type(value) is str and value in _ROLE_VALUES


@dataclass(frozen=True, slots=True)
class AgentActor:
    """Host-injected subject and live execution binding, never model arguments.

    These fields are not credentials. The adapter authenticates the subject and
    keeps this binding outside renderer/model input; AccessCheck verifies its
    live workspace, delegated ceiling, and applicable permission revisions.
    """

    subject_id: str
    runtime_epoch: str
    agent_uid: str | None = None
    owner_epoch: int | None = None
    turn_id: str | None = None

    def __post_init__(self) -> None:
        require_id(self.runtime_epoch)
        if not _subject_valid(self.subject_id):
            raise AgentDenied("agent.invalid_actor")
        if self.agent_uid is None:
            if self.owner_epoch is not None or self.turn_id is not None:
                raise AgentDenied("agent.invalid_actor")
        else:
            require_id(self.agent_uid)
            if not _epoch_valid(self.owner_epoch):
                raise AgentDenied("agent.invalid_actor")
            if self.turn_id is not None:
                require_id(self.turn_id)


@dataclass(frozen=True, slots=True)
class TransferAcceptance:
    """A host-confirmed receiving actor's acceptance of this exact transfer."""

    receiver: AgentActor
    target_uid: str
    expected_epoch: int


@dataclass(frozen=True, slots=True)
class AgentRecord:
    uid: str
    project_id: str
    subject_id: str  # persistent owner, not the authenticated acting subject
    creator_uid: str | None
    manager_uid: str | None
    owner_epoch: int = 0
    state: AgentState = AgentState.IDLE
    turn_id: str | None = None
    last_turn_id: str | None = None
    role: str = "general"
    name: AgentNameSnapshot | None = None

    @property
    def display_name(self) -> str:
        if self.name is not None:
            return self.name.zh_cn
        prefix = "Agent" if self.creator_uid is None else "Child agent"
        return f"{prefix} {self.uid}"


@dataclass(frozen=True, slots=True)
class RelationshipPage:
    self_agent: AgentRecord
    manager_uid: str | None
    children: tuple[AgentRecord, ...]
    peers: tuple[AgentRecord, ...]
    remaining: int
    next_cursor: str | None

    @property
    def records(self) -> tuple[AgentRecord, ...]:
        return (self.self_agent, *self.children, *self.peers)

    def model_data(self, *, state_for: Callable[[AgentRecord], str] | None = None) -> dict:
        def item(record: AgentRecord, *, managed: bool) -> dict:
            value = {"agent_uid": record.uid, "display_name": record.display_name,
                     "role": record.role, "state": record.state.value if state_for is None else state_for(record),
                     "turn_id": record.turn_id}
            if managed:
                value["owner_epoch"] = record.owner_epoch
            return value

        return {
            "self": item(self.self_agent, managed=True),
            "manager_uid": self.manager_uid,
            "children": [item(record, managed=True) for record in self.children],
            "active_peers": [item(record, managed=False) for record in self.peers],
            "remaining": self.remaining,
            "next_cursor": self.next_cursor,
        }


AccessCheck = Callable[[AgentActor, AgentRecord, str], bool]
_T = TypeVar("_T")


@dataclass(frozen=True, slots=True)
class _Cursor:
    actor: AgentActor
    digest: bytes
    offset: int


def _load_record(value: object, project_id: str) -> AgentRecord:
    fields = AgentRecord.__dataclass_fields__.keys()
    if type(value) is not dict or not fields - {"name"} <= value.keys() <= fields:
        raise AgentConflict("agent.metadata_invalid")
    name = value.get("name")
    record = AgentRecord(**{**value, "state": AgentState(value["state"]),
                            "name": None if name is None else AgentNameSnapshot.model_validate_json(json.dumps(name))})
    require_id(record.uid)
    for ref in (record.creator_uid, record.manager_uid, record.turn_id, record.last_turn_id):
        if ref is not None:
            require_id(ref)
    if (record.project_id != project_id or not _subject_valid(record.subject_id)
            or not _role_valid(record.role) or not _epoch_valid(record.owner_epoch)
            or (record.manager_uid is None) != (record.creator_uid is None)
            or (record.state in ACTIVE) != (record.turn_id is not None)
            or (record.turn_id is not None and record.turn_id != record.last_turn_id)):
        raise AgentConflict("agent.metadata_invalid")
    if record.state in ACTIVE:
        return replace(record, state=AgentState.INTERRUPTED, turn_id=None)
    return record


class AgentDirectory:
    """One local metadata owner. No messages, credentials, or execution replay.

    AccessCheck gets the authenticated actor and actual target, including its
    project on create. It must be a bounded local policy read, not a callback
    that mutates the graph. The separate history owner is not an ACL bypass.
    """

    def __init__(self, root: Path, *, access: AccessCheck, name_catalog: NameCatalog | None = None):
        self._root = Path(os.path.abspath(root))
        self._access = access
        self._lock = RLock()
        self._file_lock = _own_writer(self._root / ".agents.lock")
        self._closed = False
        self._runtime_epoch = uuid4().hex
        self._records: dict[str, AgentRecord] = {}
        self._projects: dict[str, set[str]] = {}
        self._children: dict[str, set[str]] = {}
        self._active_children: dict[str, set[str]] = {}
        self._active_roots: dict[str, set[str]] = {}
        self._retired: dict[str, str] = {}
        self._retired_projects: dict[str, dict[str, bool]] = {}
        self._unavailable_projects: set[str] = set()
        self._unresolved_uids: set[str] = set()
        self._cursors: dict[str, _Cursor] = {}
        if name_catalog is None:
            try:
                name_catalog = NameCatalog.load_managed()
            except NameCatalogError:
                # Missing optional display data must not make conversations unusable.
                pass
        self._names = {} if name_catalog is None else {
            pool: name_catalog.snapshots_for_allocator(pool=pool) for pool in NamePool
        }
        try:
            self._load()
        except BaseException:
            self._file_lock.close()
            raise

    @property
    def runtime_epoch(self) -> str:
        return self._runtime_epoch

    def _load(self) -> None:
        try:
            for path in self._root.glob("agents-*.json"):
                _regular(path)
                project_id = require_id(path.stem.removeprefix("agents-"))
                raw = _load_json(_read_pinned_regular_file(path))
                if (type(raw) is not dict or raw.keys() != {"version", "agents", "retired"}
                        or type(raw["version"]) is not int or raw["version"] != 1
                        or type(raw["agents"]) is not list or type(raw["retired"]) is not dict):
                    raise AgentConflict("agent.metadata_invalid")
                for item in raw["agents"]:
                    record = _load_record(item, project_id)
                    if self._known(record.uid):
                        raise AgentConflict("agent.metadata_invalid")
                    self._put(record)
                for uid, pending in raw["retired"].items():
                    require_id(uid)
                    if self._known(uid) or type(pending) is not bool:
                        raise AgentConflict("agent.metadata_invalid")
                    self._retired[uid] = project_id
                    self._retired_projects.setdefault(project_id, {})[uid] = pending
            self._validate_graph()
        except (HistoryError, ValueError, TypeError, RecursionError) as error:
            raise AgentConflict("agent.metadata_invalid") from error

    def close(self) -> None:
        with self._lock:
            if not self._closed:
                self._closed = True
                self._cursors.clear()
                self._file_lock.close()

    def _validate_graph(self) -> None:
        checked = set()
        standalone = {
            item.project_id for item in self._records.values()
            if item.manager_uid is None and item.project_id == item.uid
        }
        for record in self._records.values():
            if (record.manager_uid is None and record.project_id in standalone
                    and record.uid != record.project_id):
                raise AgentConflict("agent.metadata_invalid")
            seen = set()
            cursor = record
            while cursor.uid not in checked and cursor.manager_uid is not None:
                seen.add(cursor.uid)
                parent = self._records.get(cursor.manager_uid)
                if (parent is None or parent.uid in seen or parent.project_id != record.project_id
                        or parent.subject_id != record.subject_id):
                    raise AgentConflict("agent.metadata_invalid")
                cursor = parent
            checked.update(seen)
            checked.add(cursor.uid)

    @staticmethod
    def _discard(groups: dict[str, set[str]], key: str, uid: str) -> None:
        group = groups.get(key)
        if group is not None:
            group.discard(uid)
            if not group:
                groups.pop(key)

    def _drop(self, uid: str) -> None:
        old = self._records.pop(uid, None)
        if old is None:
            return
        self._discard(self._projects, old.project_id, uid)
        if old.manager_uid is not None:
            self._discard(self._children, old.manager_uid, uid)
            self._discard(self._active_children, old.manager_uid, uid)
        else:
            self._discard(self._active_roots, old.project_id, uid)

    def _put(self, record: AgentRecord) -> None:
        uid = record.uid
        self._drop(uid)
        self._records[uid] = record
        self._projects.setdefault(record.project_id, set()).add(uid)
        if record.manager_uid is not None:
            self._children.setdefault(record.manager_uid, set()).add(uid)
            if record.state in ACTIVE:
                self._active_children.setdefault(record.manager_uid, set()).add(uid)
        elif record.state in ACTIVE:
            self._active_roots.setdefault(record.project_id, set()).add(uid)

    def _known(self, uid: str) -> bool:
        return uid in self._records or uid in self._retired or uid in self._unresolved_uids

    def _require_open(self, project_id: str | None = None) -> None:
        if self._closed:
            raise AgentConflict("agent.directory_closed")
        if project_id in self._unavailable_projects:
            raise AgentConflict("agent.persistence_unknown")

    def _save(self, project_id: str, *, updates: tuple[AgentRecord, ...] = (),
              retired_updates: dict[str, bool] | None = None) -> None:
        self._require_open(project_id)
        self._file_lock.verify_live_epoch_hold()
        retired_updates = retired_updates or {}
        records = {uid: self._records[uid] for uid in self._projects.get(project_id, ())}
        for uid in retired_updates:
            records.pop(uid, None)
        records.update((item.uid, item) for item in updates)
        retired = {**self._retired_projects.get(project_id, {}), **retired_updates}
        path = self._root / ("agents-" + project_id + ".json")
        try:
            _regular(path)
        except FileNotFoundError:
            pass
        rows = []
        for uid in sorted(records):
            record = records[uid]
            row = asdict(record)
            row["name"] = record.name.model_dump(mode="json") if record.name is not None else None
            rows.append(row)
        data = json.dumps(
            {"version": 1, "agents": rows, "retired": retired},
            separators=(",", ":"), ensure_ascii=False, allow_nan=False,
        ).encode("utf-8")
        try:
            _atomic_write_bytes(path, data, stage="conversation.agents")
        except OSError as error:
            # The replacement may already be durable. Never overwrite it from
            # the old in-memory projection; reopen the owner to reconcile.
            self._unavailable_projects.add(project_id)
            self._unresolved_uids.update(item.uid for item in updates)
            raise AgentConflict("agent.persistence_unknown") from error
        for uid in retired_updates:
            self._drop(uid)
            self._retired[uid] = project_id
        if retired:
            self._retired_projects[project_id] = retired
        for item in updates:
            self._put(item)

    def _get(self, uid: str) -> AgentRecord:
        self._require_open()
        result = self._records.get(require_id(uid))
        if result is None:
            raise AgentDenied("agent.unavailable")
        self._require_open(result.project_id)
        return result

    def _check_epoch(self, actor: AgentActor) -> None:
        self._require_open()
        if type(actor) is not AgentActor or actor.runtime_epoch != self._runtime_epoch:
            raise AgentDenied("agent.actor_epoch_changed")

    def _caller(self, actor: AgentActor) -> AgentRecord:
        self._check_epoch(actor)
        if actor.agent_uid is None:
            raise AgentDenied("agent.invalid_actor")
        record = self._get(actor.agent_uid)
        if record.owner_epoch != actor.owner_epoch or record.turn_id != actor.turn_id:
            raise AgentDenied("agent.actor_epoch_changed")
        return record

    def _check(self, actor: AgentActor, target: AgentRecord, operation: str) -> None:
        if self._access(actor, target, operation) is not True:
            raise AgentDenied("agent.unavailable")

    def _name(self, uid: str, pool: NamePool) -> AgentNameSnapshot | None:
        available = available_name_snapshots(self._names.get(pool, ()),
            (record.name for record in self._records.values() if record.name is not None))
        return available[int(uid, 16) % len(available)] if available else None

    def register_root(self, *, actor: AgentActor, uid: str, project_id: str | None,
                      role: str = "general") -> AgentRecord:
        with self._lock:
            self._check_epoch(actor)
            if actor.agent_uid is not None:
                raise AgentDenied("agent.invalid_actor")
            require_id(uid)
            scope = uid if project_id is None else require_id(project_id)
            if self._known(uid):
                raise AgentConflict("agent.identity_conflict")
            existing = self._records.get(scope)
            if ((project_id is None and (scope in self._projects or scope in self._retired_projects))
                    or (project_id is not None and (scope == uid or
                        (existing is not None and existing.manager_uid is None and existing.project_id == scope)))):
                raise AgentConflict("agent.project_scope_conflict")
            if not _role_valid(role):
                raise AgentConflict("agent.role_invalid")
            record = AgentRecord(uid, scope, actor.subject_id, None, None, role=role,
                                 name=self._name(uid, NamePool.MAIN))
            self._check(actor, record, "create")
            self._save(scope, updates=(record,))
            return record

    def spawn(self, *, actor: AgentActor, uid: str, role: str = "general") -> AgentRecord:
        with self._lock:
            parent = self._caller(actor)
            if parent.state is AgentState.CANCELLING:
                raise AgentConflict("agent.turn_changed")
            require_id(uid)
            if self._known(uid):
                raise AgentConflict("agent.identity_conflict")
            if not _role_valid(role):
                raise AgentConflict("agent.role_invalid")
            child = AgentRecord(uid, parent.project_id, parent.subject_id, parent.uid, parent.uid, role=role,
                                name=self._name(uid, NamePool.CHILD))
            self._check(actor, child, "spawn")
            self._save(parent.project_id, updates=(child,))
            return child

    def authorize_read(self, *, actor: AgentActor, target_uid: str) -> AgentRecord:
        with self._lock:
            self._caller(actor)
            target = self._get(target_uid)
            self._check(actor, target, "read")
            return target

    def enqueue_message(self, *, actor: AgentActor, target_uid: str, expected_turn_id: str,
                        enqueue: Callable[[AgentRecord], _T]) -> _T:
        """Check and admit ordinary mail under one relation/turn boundary.

        enqueue is the bounded, local mailbox commit supplied by the owner. It
        cannot call providers, execute tools, or re-enter graph control.
        """
        require_id(expected_turn_id)
        with self._lock:
            caller, target = self._caller(actor), self._get(target_uid)
            self._check(actor, target, "message")
            related = (caller.manager_uid == target.uid or target.manager_uid == caller.uid
                       or caller.manager_uid == target.manager_uid)
            if caller.uid == target.uid or caller.project_id != target.project_id or not related:
                raise AgentDenied("agent.cross_branch_read_only")
            if (caller.state not in ACTIVE or target.state not in ACTIVE
                    or target.turn_id != expected_turn_id
                    or AgentState.CANCELLING in (caller.state, target.state)):
                raise AgentConflict("agent.turn_changed")
            return enqueue(target)

    def _managed(self, actor: AgentActor, target_uid: str, epoch: int) -> AgentRecord:
        caller, target = self._caller(actor), self._get(target_uid)
        self._check(actor, target, "manage")
        if not _epoch_valid(epoch) or target.manager_uid != caller.uid or target.owner_epoch != epoch:
            raise AgentDenied("agent.management_changed")
        return target

    def transfer(self, *, actor: AgentActor, target_uid: str, expected_epoch: int,
                 acceptance: TransferAcceptance) -> AgentRecord:
        with self._lock:
            target = self._managed(actor, target_uid, expected_epoch)
            if (type(acceptance) is not TransferAcceptance or acceptance.target_uid != target.uid
                    or not _epoch_valid(acceptance.expected_epoch)
                    or acceptance.expected_epoch != expected_epoch):
                raise AgentDenied("agent.transfer_acceptance_required")
            new_parent = self._caller(acceptance.receiver)
            if new_parent.uid == target.manager_uid:
                raise AgentConflict("agent.management_unchanged")
            if new_parent.project_id != target.project_id:
                raise AgentDenied("agent.cross_project_transfer")
            # No grant rebinding exists here. Never inherit an old principal's
            # authority when changing to a different owning subject.
            if new_parent.subject_id != target.subject_id:
                raise AgentDenied("agent.cross_subject_transfer_unavailable")
            subtree = self._subtree(target.uid)
            if new_parent.uid in subtree:
                raise AgentConflict("agent.management_cycle")
            updates = []
            for uid in subtree:
                item = self._get(uid)
                if item.state in ACTIVE:
                    raise AgentConflict("agent.safe_boundary_required")
                self._check(acceptance.receiver, item, "accept_transfer")
                updates.append(replace(
                    item, owner_epoch=item.owner_epoch + 1,
                    manager_uid=new_parent.uid if uid == target.uid else item.manager_uid,
                ))
            self._save(target.project_id, updates=tuple(updates))
            return self._records[target.uid]

    def _subtree(self, uid: str) -> set[str]:
        result = {uid}
        pending = [uid]
        while pending:
            for child in self._children.get(pending.pop(), ()):
                if child not in result:
                    result.add(child)
                    pending.append(child)
        return result

    def close_child(self, *, actor: AgentActor, target_uid: str,
                    expected_epoch: int) -> tuple[str, ...]:
        with self._lock:
            target = self._managed(actor, target_uid, expected_epoch)
            ids = self._subtree(target.uid)
            if any(self._get(uid).state in ACTIVE for uid in ids):
                raise AgentConflict("agent.safe_boundary_required")
            self._save(target.project_id, retired_updates=dict.fromkeys(ids, True))
            return tuple(sorted(ids))

    def plan_child_retirement(self, *, actor: AgentActor, target_uid: str,
                              expected_epoch: int) -> tuple[str, ...]:
        """Let the framework check owned records before an inactive subtree changes hands."""
        with self._lock:
            target = self._managed(actor, target_uid, expected_epoch)
            ids = self._subtree(target.uid)
            if any(self._get(uid).state in ACTIVE for uid in ids):
                raise AgentConflict("agent.safe_boundary_required")
            return tuple(sorted(ids))

    def owner_record(self, uid: str) -> AgentRecord | None:
        """Internal lookup for the authorized directory owner, never a public read."""
        require_id(uid)
        with self._lock:
            self._require_open()
            result = self._records.get(uid)
            if result is not None:
                self._require_open(result.project_id)
            return result

    def owner_root(self, uid: str) -> AgentRecord:
        with self._lock:
            root = self._get(uid)
            while root.manager_uid is not None:
                root = self._get(root.manager_uid)
            return root

    def owner_project_records(self, project_id: str) -> tuple[AgentRecord, ...]:
        """Internal project index; the framework applies each record's read ACL."""
        require_id(project_id)
        with self._lock:
            self._require_open(project_id)
            return tuple(self._records[uid] for uid in sorted(self._projects.get(project_id, ())))

    def plan_root_retirement(self, *, actor: AgentActor, uid: str, expected_epoch: int) -> tuple[str, ...]:
        with self._lock:
            self._check_epoch(actor)
            root = self._get(uid)
            self._check(actor, root, "manage")
            if (actor.agent_uid is not None or root.manager_uid is not None
                    or not _epoch_valid(expected_epoch) or root.owner_epoch != expected_epoch):
                raise AgentDenied("agent.management_changed")
            ids = self._subtree(uid)
            if any(self._get(member).state in ACTIVE for member in ids):
                raise AgentConflict("agent.safe_boundary_required")
            return tuple(sorted(ids))

    def retire_committed_root(self, *, project_id: str, uid: str, expected_epoch: int,
                              members: tuple[str, ...]) -> None:
        """Complete a root retirement already durably authorized by the framework."""
        require_id(project_id)
        require_id(uid)
        for member in members:
            require_id(member)
        with self._lock:
            self._require_open(project_id)
            if self._retired.get(uid) == project_id:
                if not members or uid not in members or any(self._retired.get(member) != project_id for member in members):
                    raise AgentConflict("agent.retirement_changed")
                return
            root = self._get(uid)
            if (root.project_id != project_id or root.manager_uid is not None
                    or not _epoch_valid(expected_epoch) or root.owner_epoch != expected_epoch
                    or tuple(sorted(self._subtree(uid))) != members):
                raise AgentConflict("agent.retirement_changed")
            if any(self._get(member).state in ACTIVE for member in members):
                raise AgentConflict("agent.safe_boundary_required")
            self._save(project_id, retired_updates=dict.fromkeys(members, True))

    def pending_cleanup(self, *, project_id: str, limit: int = 64) -> tuple[str, ...]:
        """Framework-only recovery: resume deletion, not any execution."""
        require_id(project_id)
        if type(limit) is not int or not 1 <= limit <= 100:
            raise AgentConflict("agent.page_limit_invalid")
        with self._lock:
            self._require_open(project_id)
            pending = self._retired_projects.get(project_id, {})
            return tuple(sorted(uid for uid, unresolved in pending.items() if unresolved)[:limit])

    def confirm_cleanup(self, *, project_id: str, uid: str) -> None:
        """Called by the owner only after idempotent owned-record cleanup."""
        require_id(project_id)
        require_id(uid)
        with self._lock:
            self._require_open(project_id)
            pending = self._retired_projects.get(project_id, {})
            if uid not in pending:
                raise AgentDenied("agent.unavailable")
            if pending[uid]:
                self._save(project_id, retired_updates={uid: False})

    def begin_turn(self, *, actor: AgentActor, target_uid: str, turn_id: str,
                   expected_epoch: int, expected_last_turn_id: str | None) -> AgentRecord:
        require_id(turn_id)
        with self._lock:
            caller, target = self._caller(actor), self._get(target_uid)
            self._check(actor, target, "begin_turn")
            controller = target.manager_uid or target.uid
            if caller.uid != controller:
                raise AgentDenied("agent.management_changed")
            if not _epoch_valid(expected_epoch) or target.owner_epoch != expected_epoch:
                raise AgentDenied("agent.management_changed")
            if (caller.state is AgentState.CANCELLING or target.state in ACTIVE or target.last_turn_id == turn_id
                    or target.last_turn_id != expected_last_turn_id):
                raise AgentConflict("agent.turn_changed")
            changed = replace(target, state=AgentState.QUEUED, turn_id=turn_id, last_turn_id=turn_id)
            self._save(target.project_id, updates=(changed,))
            return changed

    def advance_turn(self, *, uid: str, turn_id: str, state: AgentState,
                     runtime_epoch: str, expected_epoch: int) -> AgentRecord:
        """Framework-only lifecycle callback for an actually admitted turn."""
        require_id(turn_id)
        with self._lock:
            target = self._get(uid)
            if (runtime_epoch != self._runtime_epoch or not _epoch_valid(expected_epoch)
                    or target.owner_epoch != expected_epoch or target.turn_id != turn_id):
                raise AgentConflict("agent.turn_changed")
            if type(state) is not AgentState or target.state not in ACTIVE:
                raise AgentConflict("agent.state_invalid")
            if target.state is state:
                return target
            if state not in _ADVANCE[target.state]:
                raise AgentConflict("agent.state_invalid")
            changed = replace(target, state=state, turn_id=turn_id if state in ACTIVE else None)
            if state in ACTIVE:
                # The durable admission already establishes interrupted-on-reopen.
                self._put(changed)
            else:
                self._save(target.project_id, updates=(changed,))
            return changed

    def view(self, *, actor: AgentActor, limit: int = 24,
             cursor: str | None = None, issue_cursor: bool = True) -> RelationshipPage:
        if type(limit) is not int or not 1 <= limit <= 100:
            raise AgentConflict("agent.page_limit_invalid")
        if type(issue_cursor) is not bool:
            raise AgentConflict("agent.page_limit_invalid")
        if cursor is not None:
            require_id(cursor)
        with self._lock:
            caller = self._caller(actor)
            self._check(actor, caller, "read")
            children = sorted(
                (self._records[uid] for uid in self._children.get(caller.uid, ())
                 if self._access(actor, self._records[uid], "read") is True),
                key=lambda item: (item.state not in ACTIVE, item.uid),
            )
            active = (self._active_children.get(caller.manager_uid, ()) if caller.manager_uid is not None
                      else self._active_roots.get(caller.project_id, ()))
            peers = sorted(
                (self._records[uid] for uid in active
                 if uid != caller.uid and self._access(actor, self._records[uid], "read") is True),
                key=lambda item: item.uid,
            )
            ordered = children + peers
            digest = b""
            if cursor is not None or (issue_cursor and len(ordered) > limit):
                identity = hashlib.sha256()
                identity.update((caller.manager_uid or "").encode("ascii"))
                for item in ordered:
                    identity.update(json.dumps(
                        (item.uid, item.owner_epoch, item.turn_id, item.state, item.role),
                        separators=(",", ":"),
                    ).encode("ascii"))
                digest = identity.digest()
            offset = 0
            if cursor is not None:
                saved = self._cursors.get(cursor)
                if saved is None or saved.actor != actor or saved.digest != digest:
                    raise AgentConflict("agent.cursor_expired")
                offset = saved.offset
            page = ordered[offset:offset + limit]
            remaining = max(0, len(ordered) - offset - len(page))
            next_cursor = None
            if remaining and issue_cursor:
                if len(self._cursors) >= _MAX_CURSORS:
                    self._cursors.pop(next(iter(self._cursors)))
                next_cursor = uuid4().hex
                self._cursors[next_cursor] = _Cursor(actor, digest, offset + len(page))
            return RelationshipPage(
                caller, caller.manager_uid,
                tuple(item for item in page if item.manager_uid == caller.uid),
                tuple(item for item in page if item.manager_uid != caller.uid),
                remaining, next_cursor,
            )
