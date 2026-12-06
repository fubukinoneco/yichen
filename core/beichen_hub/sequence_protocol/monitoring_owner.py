'''Bounded, asynchronous, trusted-host ownership of Sequence monitoring.

Admissions must arrive in authoritative FIFO order, at original durable admission.
The passive store owns retention; this owner preserves creation ordinals and
pending identities independently. No provider usage or business facts are inferred.
'''
from __future__ import annotations

import os
import json
import sqlite3
import stat
from collections.abc import Callable
from contextlib import closing, contextmanager
from enum import Enum, auto
from hashlib import sha256
from pathlib import Path
from queue import Full, Queue
from threading import Event, Lock, Thread
from typing import NamedTuple

from pydantic import TypeAdapter

from ..contracts import AbilityProtocol
from ..contracts.common import InvocationId
from ..errors import HubRuntimeError
from ..xingshi_graph.sqlite_database import sqlite_file_uri
from . import monitoring as m
from .protocol_pin import ProtocolVersionPin

_APPLICATION_ID = 0x4251504D
_LEGACY_SCHEMA_VERSION = 1
_SCHEMA_VERSION = 2
_QUEUE_CAPACITY, _ACTIVE_CAPACITY, _LEGACY_DIGEST_CAPACITY = 256, 2048, 512
_DIGEST_CAPACITY = 4096
_LOCK_TIMEOUT = 0.05
_MAX_ORDINAL = (1 << 63) - 1
_SCOPE = 'registered_graphs_and_owned_sequence_resource_observations'
_FINAL = frozenset({'succeeded', 'failed', 'cancelled', 'denied', 'unknown'})
_LIVE = frozenset({'running', 'awaiting_child'})
_STATUS_OUTCOME: dict[str, m.Outcome] = {
    'completed': 'succeeded', 'failed': 'failed',
    'cancelled_partial': 'cancelled', 'blocked': 'unknown',
    'uncertain': 'unknown', 'recovery_blocked': 'unknown',
}
_PROTOCOL_ID = TypeAdapter(AbilityProtocol.model_fields['protocol_id'].rebuild_annotation())
_ID, _TOKEN, _DIGEST = TypeAdapter(InvocationId), TypeAdapter(m.Token), TypeAdapter(m.Digest)
_ATTEMPTS = TypeAdapter(tuple[m.AttemptFact, ...])
_ATTRIBUTION, _REQUEST_COVERAGE = TypeAdapter(m.Attribution | None), TypeAdapter(m.RequestCoverage | None)
_LINK = TypeAdapter(m.MonitoringLink | None)
_ARTIFACTS = TypeAdapter(tuple[m.Token, ...])
_UNKNOWN_DIGEST = ''
_HARNESS, _ORIGIN = TypeAdapter(m.Harness), TypeAdapter(m.Harness | None)
_R = 'sequence_protocol_monitor_resources'
_V = 'sequence_protocol_monitor_versions'
_A = 'sequence_protocol_monitor_active'
_SETTINGS = 'sequence_monitoring_rules'
_V1_SCHEMA = {
    'sequence_monitoring_state': m.SEQUENCE_MONITORING_SCHEMA_SQL,
    _R: f'''CREATE TABLE {_R} (
        resource_id TEXT NOT NULL PRIMARY KEY CHECK(length(resource_id) BETWEEN 1 AND 128),
        invocation_seq INTEGER NOT NULL CHECK(
            typeof(invocation_seq) = 'integer' AND invocation_seq BETWEEN 0 AND {_MAX_ORDINAL}),
        version_seq INTEGER NOT NULL CHECK(
            typeof(version_seq) = 'integer' AND version_seq BETWEEN 0 AND {_LEGACY_DIGEST_CAPACITY})
    )''',
    _V: f'''CREATE TABLE {_V} (
        resource_id TEXT NOT NULL,
        digest TEXT NOT NULL CHECK(length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*'),
        ordinal INTEGER NOT NULL CHECK(
            typeof(ordinal) = 'integer' AND ordinal BETWEEN 1 AND {_LEGACY_DIGEST_CAPACITY}),
        PRIMARY KEY(resource_id, digest),
        UNIQUE(resource_id, ordinal),
        FOREIGN KEY(resource_id) REFERENCES {_R}(resource_id)
    )''',
    _A: f'''CREATE TABLE {_A} (
        invocation_id TEXT NOT NULL PRIMARY KEY CHECK(length(invocation_id) BETWEEN 1 AND 128),
        resource_id TEXT NOT NULL,
        digest TEXT NOT NULL,
        invocation_ordinal INTEGER NOT NULL CHECK(
            typeof(invocation_ordinal) = 'integer'
            AND invocation_ordinal BETWEEN 1 AND {_MAX_ORDINAL}),
        version_ordinal INTEGER NOT NULL CHECK(
            typeof(version_ordinal) = 'integer'
            AND version_ordinal BETWEEN 1 AND {_LEGACY_DIGEST_CAPACITY}),
        execution_harness TEXT NOT NULL CHECK(execution_harness IN ('beichen', 'workbench')),
        origin_harness TEXT CHECK(origin_harness IS NULL OR origin_harness IN ('beichen', 'workbench')),
        UNIQUE(resource_id, invocation_ordinal),
        FOREIGN KEY(resource_id, digest) REFERENCES {_V}(resource_id, digest)
    )''',
}
_SCHEMA = {
    'sequence_monitoring_state': m.SEQUENCE_MONITORING_SCHEMA_SQL,
    _R: f'''CREATE TABLE {_R} (
        resource_id TEXT NOT NULL PRIMARY KEY CHECK(length(resource_id) BETWEEN 1 AND 128),
        invocation_seq INTEGER NOT NULL CHECK(
            typeof(invocation_seq) = 'integer' AND invocation_seq BETWEEN 0 AND {_MAX_ORDINAL}),
        version_seq INTEGER NOT NULL CHECK(
            typeof(version_seq) = 'integer' AND version_seq BETWEEN 0 AND {_MAX_ORDINAL}),
        version_scheme TEXT NOT NULL CHECK(version_scheme IN ('first_seen','installed'))
    )''',
    _V: f'''CREATE TABLE {_V} (
        resource_id TEXT NOT NULL,
        digest TEXT NOT NULL CHECK(digest = '' OR (length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*')),
        ordinal INTEGER NOT NULL CHECK(
            typeof(ordinal) = 'integer' AND ordinal BETWEEN 0 AND {_MAX_ORDINAL}
            AND ((ordinal = 0 AND digest = '') OR (ordinal > 0 AND digest <> ''))),
        PRIMARY KEY(resource_id, digest),
        UNIQUE(resource_id, ordinal),
        FOREIGN KEY(resource_id) REFERENCES {_R}(resource_id)
    )''',
    _A: f'''CREATE TABLE {_A} (
        invocation_id TEXT NOT NULL PRIMARY KEY CHECK(length(invocation_id) BETWEEN 1 AND 128),
        resource_id TEXT NOT NULL,
        digest TEXT NOT NULL,
        invocation_ordinal INTEGER NOT NULL CHECK(
            typeof(invocation_ordinal) = 'integer' AND invocation_ordinal BETWEEN 1 AND {_MAX_ORDINAL}),
        version_ordinal INTEGER NOT NULL CHECK(
            typeof(version_ordinal) = 'integer' AND version_ordinal BETWEEN 0 AND {_MAX_ORDINAL}),
        execution_harness TEXT NOT NULL CHECK(execution_harness IN ('beichen', 'workbench')),
        origin_harness TEXT CHECK(origin_harness IS NULL OR origin_harness IN ('beichen', 'workbench')),
        UNIQUE(resource_id, invocation_ordinal),
        FOREIGN KEY(resource_id, digest) REFERENCES {_V}(resource_id, digest)
    )''',
    _SETTINGS: f'''CREATE TABLE {_SETTINGS} (
        singleton INTEGER NOT NULL PRIMARY KEY CHECK(singleton = 1),
        payload_json TEXT NOT NULL,
        payload_hash TEXT NOT NULL CHECK(length(payload_hash) = 64)
    )''',
}


def protocol_monitoring_resource(protocol_id: str) -> m.Resource:
    protocol_id = _PROTOCOL_ID.validate_python(protocol_id, strict=True)
    identifier = 'protocol:' + protocol_id
    if len(identifier) > 128:
        identifier = 'protocol_sha256:' + sha256(protocol_id.encode('utf-8')).hexdigest()
    return m.Resource(kind='skill', id=identifier)


_RESOURCE_PREFIXES = {'tool_group': 'tool_group', 'mcp': 'mcp', 'managed_skill': 'skill'}


def owned_monitoring_resource(kind: str, resource_id: str) -> m.Resource:
    resource_id = _TOKEN.validate_python(resource_id, strict=True)
    prefix = 'managed_skill' if kind == 'skill' else kind
    _require(prefix in _RESOURCE_PREFIXES)
    identifier = prefix + ':' + resource_id
    if len(identifier) > 128:
        identifier = prefix + '_sha256:' + sha256(resource_id.encode('utf-8')).hexdigest()
    return m.Resource(kind=kind, id=identifier)


def _resource_from_id(identifier: str) -> m.Resource:
    if identifier.startswith('protocol:'):
        resource = protocol_monitoring_resource(identifier[9:])
        _require(resource.id == identifier)
        return resource
    if identifier.startswith('protocol_sha256:'):
        _digest(identifier[16:])
        return m.Resource(kind='skill', id=identifier)
    prefix, _, value = identifier.partition(':')
    if prefix.endswith('_sha256'):
        kind = _RESOURCE_PREFIXES[prefix[:-7]]
        _digest(value)
        return m.Resource(kind=kind, id=identifier)
    resource = owned_monitoring_resource(_RESOURCE_PREFIXES[prefix], value)
    _require(resource.id == identifier)
    return resource


def _invocation_identity(resource: m.Resource, value: str) -> str:
    if resource.id.startswith(('protocol:', 'protocol_sha256:')):
        return _ID.validate_python(value, strict=True)
    return _TOKEN.validate_python(value, strict=True)


def _invalid() -> HubRuntimeError:
    return HubRuntimeError(m.INVALID, 'Sequence protocol monitoring is unavailable.')


def _require(condition: bool) -> None:
    if not condition:
        raise _invalid()


def _room(size: int, maximum: int) -> None:
    if size >= maximum:
        raise HubRuntimeError(m.CAPACITY, 'Sequence protocol monitoring capacity exhausted.')


def _digest(value: str) -> str:
    _require(type(value) is str and len(value) == 64)
    return _DIGEST.validate_python(value, strict=True)


class _Admission(NamedTuple):
    resource: m.Resource
    digest: str | None
    invocation_id: str
    execution_harness: m.Harness
    origin_harness: m.Harness | None
    version_revision: int | None = None


class _Terminal(NamedTuple):
    invocation_id: str
    outcome: m.Outcome
    attempts: tuple[m.AttemptFact, ...] = ()
    attribution: m.Attribution | None = None
    request_coverage: m.RequestCoverage | None = None
    link: m.MonitoringLink | None = None
    artifact_refs: tuple[str, ...] = ()


class _Wake(Enum):
    DRAIN = auto()
    RECONCILE = auto()


_Event = _Admission | _Terminal | _Wake


class _DatabaseView:
    '''The enclosing transaction alone owns BEGIN, commit and rollback.'''

    def __init__(self, connection: sqlite3.Connection) -> None:
        self.connection = connection

    @contextmanager
    def transaction(self):
        yield self.connection

    def read_one(self, sql: str):
        return self.connection.execute(sql).fetchone()


@contextmanager
def _transaction(connection: sqlite3.Connection, *, write: bool = True):
    connection.execute('BEGIN IMMEDIATE' if write else 'BEGIN')
    try:
        yield connection
        connection.commit()
    except Exception:
        connection.rollback()
        raise


def _snapshot(row, *, revision: int = 0, outcome: m.Outcome = 'unknown',
              attempts: tuple[m.AttemptFact, ...] = (), attribution: m.Attribution | None = None,
              request_coverage: m.RequestCoverage | None = None, link: m.MonitoringLink | None = None,
              artifact_refs: tuple[str, ...] = ()) -> m.InvocationSnapshot:
    resource = _resource_from_id(row['resource_id'])
    return m.InvocationSnapshot(
        resource=resource,
        version=row['digest'] or None, version_first_seen=row['version_ordinal'] or None,
        invocation_id=_invocation_identity(resource, row['invocation_id']),
        invocation_first_seen=row['invocation_ordinal'], artifact_refs=artifact_refs,
        revision=revision, outcome=outcome, attempts=attempts, attribution=attribution, request_coverage=request_coverage, link=link,
        execution_harness=row['execution_harness'], origin_harness=row['origin_harness'],
    )


def _matches(event: _Admission, snapshot: m.InvocationSnapshot) -> bool:
    return (tuple(event[:5]) == (snapshot.resource, snapshot.version, snapshot.invocation_id,
             snapshot.execution_harness, snapshot.origin_harness)
            and (event.version_revision is None or event.version_revision == snapshot.version_first_seen))


def _passive(connection: sqlite3.Connection) -> dict[str, m.InvocationSnapshot]:
    # Bound the SQL value before fetching it; reuse the existing canonical state
    # validator for identity reads, not a second implementation of retention.
    sizes = connection.execute(
        'SELECT length(CAST(payload_json AS BLOB)) FROM sequence_monitoring_state LIMIT 2',
    ).fetchall()
    _require(len(sizes) <= 1 and all(
        type(row[0]) is int and 0 <= row[0] <= m.MAX_STATE_BYTES for row in sizes
    ))
    state = m._load(connection.execute(m._SELECT).fetchone())
    return {receipt.snapshot.invocation_id: receipt.snapshot for receipt in state.records}


def _rows(connection: sqlite3.Connection, table: str, maximum: int):
    rows = connection.execute(f'SELECT * FROM {table} LIMIT ?', (maximum + 1,)).fetchall()
    _require(len(rows) <= maximum)
    return rows


def _audit(connection: sqlite3.Connection, *, legacy: bool = False) -> None:
    resources = {}
    for row in _rows(connection, _R, m.MAX_RESOURCES):
        identifier = row['resource_id']
        resource = _resource_from_id(identifier)
        _require(not legacy or resource.id.startswith(('protocol:', 'protocol_sha256:')))
        _require(type(row['invocation_seq']) is int and 1 <= row['invocation_seq'] <= _MAX_ORDINAL)
        _require(type(row['version_seq']) is int and 0 <= row['version_seq'] <= _MAX_ORDINAL)
        if legacy:
            _require(1 <= row['version_seq'] <= _LEGACY_DIGEST_CAPACITY)
        resources[identifier] = row
    versions, orders = {}, {identifier: set() for identifier in resources}
    for row in _rows(connection, _V, m.MAX_RESOURCES * (_DIGEST_CAPACITY + 1) + _ACTIVE_CAPACITY):
        identifier, digest, ordinal = row['resource_id'], row['digest'], row['ordinal']
        _require(identifier in resources and type(ordinal) is int)
        if digest == _UNKNOWN_DIGEST:
            _require(not legacy and ordinal == 0)
        else:
            _digest(digest)
            _require(1 <= ordinal <= resources[identifier]['version_seq'])
        key = identifier, digest
        _require(key not in versions and ordinal not in orders[identifier])
        versions[key] = ordinal
        orders[identifier].add(ordinal)
    for identifier, row in resources.items():
        scheme = 'first_seen' if legacy else row['version_scheme']
        if scheme == 'first_seen':
            cap = _LEGACY_DIGEST_CAPACITY if legacy else _DIGEST_CAPACITY
            _require(row['version_seq'] <= cap and orders[identifier] - {0} == set(range(1, row['version_seq'] + 1)))
        else:
            _require(scheme == 'installed' and bool(orders[identifier]))

    active = {}
    for row in _rows(connection, _A, _ACTIVE_CAPACITY):
        snapshot = _snapshot(row)
        _require(snapshot.invocation_id not in active)
        active[snapshot.invocation_id] = snapshot
    passive = _passive(connection)
    _require(set(resources) == {s.resource.id for s in passive.values()})
    invocation_orders = {}

    def check(snapshot: m.InvocationSnapshot) -> None:
        identifier = snapshot.resource.id
        _require(snapshot.resource == _resource_from_id(identifier) and identifier in resources)
        _require((not legacy or snapshot.version is not None) and
                 versions.get((identifier, snapshot.version or _UNKNOWN_DIGEST)) == (snapshot.version_first_seen or 0))
        _require(snapshot.invocation_first_seen <= resources[identifier]['invocation_seq'])
        _require(not legacy or (not snapshot.attempts and snapshot.attribution is None
                  and snapshot.request_coverage is None and snapshot.link is None and not snapshot.artifact_refs))
        key = identifier, snapshot.invocation_first_seen
        previous = invocation_orders.setdefault(key, snapshot.invocation_id)
        _require(previous == snapshot.invocation_id)

    for snapshot in active.values():
        check(snapshot)
    for snapshot in passive.values():
        check(snapshot)
        if snapshot.revision == 0:
            _require(not snapshot.attempts and snapshot.outcome == 'unknown' and active.get(snapshot.invocation_id) == snapshot)
        else:
            _require(snapshot.revision == 1 and snapshot.outcome in _FINAL
                     and snapshot.invocation_id not in active)
    if not legacy:
        pending = {(s.resource.id, s.version or _UNKNOWN_DIGEST) for s in active.values()}
        latest = {identifier: set(sorted(orders[identifier] - {0}, reverse=True)[:m.VERSIONS_PER_RESOURCE])
                  for identifier, row in resources.items() if row['version_scheme'] == 'installed'}
        _require(all(identifier not in latest or ordinal == 0 or ordinal in latest[identifier] or (identifier, digest) in pending
                     for (identifier, digest), ordinal in versions.items()))


def _record(connection: sqlite3.Connection, snapshot: m.InvocationSnapshot) -> None:
    try:
        m.SequenceMonitoringStore(_DatabaseView(connection)).record(snapshot)
    except HubRuntimeError as exc:
        if exc.code != m.RETIRED:
            raise


def _ordinary_file(info: os.stat_result) -> bool:
    return (stat.S_ISREG(info.st_mode) and info.st_nlink == 1
            and not getattr(info, 'st_file_attributes', 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)


def _fingerprint(path: Path) -> tuple[int, int]:
    info = path.lstat()
    _require(_ordinary_file(info))
    return info.st_dev, info.st_ino


def _sidecars(path: Path, *, new: bool) -> None:
    for suffix in ('-journal', '-wal', '-shm'):
        try:
            info = Path(str(path) + suffix).lstat()
        except FileNotFoundError:
            continue
        # This owner uses SQLite's default rollback journal, never WAL. Reject
        # preexisting companions at first installation and all companion aliases.
        _require(not new and suffix == '-journal' and _ordinary_file(info))


def _normalized(sql: str) -> str:
    return ' '.join(sql.replace('IF NOT EXISTS ', '').strip().rstrip(';').split())


def _check_schema(connection: sqlite3.Connection, *, legacy: bool = False) -> None:
    schema = _V1_SCHEMA if legacy else _SCHEMA
    version = _LEGACY_SCHEMA_VERSION if legacy else _SCHEMA_VERSION
    _require(connection.execute('PRAGMA application_id').fetchone()[0] == _APPLICATION_ID)
    _require(connection.execute('PRAGMA user_version').fetchone()[0] == version)
    rows = connection.execute(
        'SELECT name, type, sql FROM sqlite_master WHERE sql IS NOT NULL LIMIT ?',
        (len(schema) + 1,),
    ).fetchall()
    _require(len(rows) == len(schema))
    for row in rows:
        _require(row['type'] == 'table' and row['name'] in schema)
        _require(_normalized(row['sql']) == _normalized(schema[row['name']]))
    _require(connection.execute('PRAGMA quick_check(1)').fetchone()[0] == 'ok')
    _require(connection.execute('PRAGMA foreign_key_check').fetchone() is None)


def _migrate_v1(connection: sqlite3.Connection) -> None:
    _check_schema(connection, legacy=True)
    _audit(connection, legacy=True)
    resources = _rows(connection, _R, m.MAX_RESOURCES)
    versions = _rows(connection, _V, m.MAX_RESOURCES * _LEGACY_DIGEST_CAPACITY)
    pending = _rows(connection, _A, _ACTIVE_CAPACITY)
    # Only this owner's indexes change. Keep the canonical snapshots, revisions
    # and ordinals verbatim. One original SQLite rollback transaction owns both.
    for table in (_A, _V, _R):
        connection.execute(f'DROP TABLE {table}')
    for table in (_R, _V, _A):
        connection.execute(_SCHEMA[table])
    connection.executemany(f'INSERT INTO {_R} VALUES (?, ?, ?, ?)', [(*row, 'first_seen') for row in resources])
    connection.executemany(f'INSERT INTO {_V} VALUES (?, ?, ?)', versions)
    connection.executemany(f'INSERT INTO {_A} VALUES (?, ?, ?, ?, ?, ?, ?)', pending)
    connection.execute(_SCHEMA[_SETTINGS])
    connection.execute(f'PRAGMA user_version={_SCHEMA_VERSION}')


class SequenceProtocolMonitor:
    '''Private host diagnostic owner; never a model-selected API.

    start/stop and observations never wait for storage or the status reader.
    stop drains asynchronously; restart while that writer remains alive is a
    no-op. Collection gaps are sticky for this instance, including stop/start.
    '''

    def __init__(self, path: str | Path) -> None:
        self._path = Path(path)
        self._lock = Lock()
        self._thread: Thread | None = None
        self._queue: Queue[_Event] | None = None
        self._stop_event: Event | None = None
        self._accepting = False
        self._status = 'stopped'
        self._gap = False
        self._identity: tuple[int, int] | None = None
        self._recovery_status: dict[str, Callable[[str], m.Outcome | str | None]] = {}

    def _mark_gap(self) -> None:
        with self._lock:
            self._gap = True

    def start(self, *, read_status: Callable[[str], str | None] | None = None) -> None:
        if read_status is not None and not callable(read_status):
            self._mark_gap()
            read_status = None
        with self._lock:
            if self._thread is not None and self._thread.is_alive():
                if self._status == 'stopping':
                    self._gap = True
                return
            queue: Queue[_Event] = Queue(maxsize=_QUEUE_CAPACITY)
            stopping = Event()
            self._queue, self._stop_event = queue, stopping
            self._accepting, self._status = True, 'starting'
            try:
                self._thread = Thread(
                    target=self._run, args=(queue, stopping, read_status),
                    name='sequence-protocol-monitor', daemon=True,
                )
                self._thread.start()
            except Exception:
                self._thread = self._queue = self._stop_event = None
                self._accepting, self._status, self._gap = False, 'stopped', True

    def stop(self) -> None:
        with self._lock:
            self._accepting = False
            if self._queue is None or self._thread is None or not self._thread.is_alive():
                self._status = 'stopped'
                return
            if self._stop_event is not None:
                self._stop_event.set()
            self._status = 'stopping'
            try:
                self._queue.put_nowait(_Wake.DRAIN)
            except Full:
                pass  # A full queue already wakes the writer.

    def _enqueue(self, event: _Admission | _Terminal) -> None:
        with self._lock:
            if not self._accepting or self._queue is None:
                self._gap = True
                return
            try:
                self._queue.put_nowait(event)
            except Full:
                self._gap = True

    def reconcile_original(self) -> None:
        """Recheck retained original pending facts after owner recovery."""
        with self._lock:
            if self._accepting and self._queue is not None:
                try:
                    self._queue.put_nowait(_Wake.RECONCILE)
                except Full:
                    self._gap = True

    def observe_admission(
        self, *, pin: ProtocolVersionPin, invocation_id: str,
        execution_harness: m.Harness, origin_harness: m.Harness | None,
    ) -> None:
        try:
            pin = ProtocolVersionPin.model_validate(pin.model_dump(mode='python'), strict=True)
            self.observe_resource_admission(resource=protocol_monitoring_resource(pin.ref_id),
                version_sha256=pin.definition_hash, invocation_id=invocation_id,
                execution_harness=execution_harness, origin_harness=origin_harness)
        except Exception:
            self._mark_gap()

    def observe_terminal(self, invocation_id: str, *, outcome: m.Outcome,
                         attempts: tuple[m.AttemptFact, ...] = (), link: m.MonitoringLink | None = None) -> None:
        try:
            self.observe_resource_terminal(_ID.validate_python(invocation_id, strict=True), outcome=outcome,
                                           attempts=attempts, link=link)
        except Exception:
            self._mark_gap()

    def observe_resource_admission(self, *, resource: m.Resource, version_sha256: str | None, invocation_id: str,
                                   execution_harness: m.Harness, origin_harness: m.Harness | None,
                                   version_revision: int | None = None) -> None:
        try:
            _require(type(resource) is m.Resource and resource == _resource_from_id(resource.id))
            if version_revision is not None:
                _require(version_sha256 is not None and type(version_revision) is int and 1 <= version_revision <= _MAX_ORDINAL)
            self._enqueue(_Admission(resource, None if version_sha256 is None else _digest(version_sha256),
                _invocation_identity(resource, invocation_id), _HARNESS.validate_python(execution_harness, strict=True),
                _ORIGIN.validate_python(origin_harness, strict=True), version_revision))
        except Exception:
            self._mark_gap()

    def observe_resource_terminal(self, invocation_id: str, *, outcome: m.Outcome,
                                  attempts: tuple[m.AttemptFact, ...] = (), attribution: m.Attribution | None = None,
                                  request_coverage: m.RequestCoverage | None = None, link: m.MonitoringLink | None = None,
                                  artifact_refs: tuple[str, ...] = ()) -> None:
        try:
            _require(outcome in _FINAL and type(attempts) is tuple and len(attempts) <= 8)
            _require(type(artifact_refs) is tuple and len(artifact_refs) <= 16)
            self._enqueue(_Terminal(_TOKEN.validate_python(invocation_id, strict=True), outcome,
                                    _ATTEMPTS.validate_python(attempts, strict=True),
                                    _ATTRIBUTION.validate_python(attribution, strict=True),
                                    _REQUEST_COVERAGE.validate_python(request_coverage, strict=True),
                                    _LINK.validate_python(link, strict=True),
                                    _ARTIFACTS.validate_python(artifact_refs, strict=True)))
        except Exception:
            self._mark_gap()

    def wire_original_recovery(self, resource_kind: str, reader: Callable[[str], m.Outcome | str | None]) -> None:
        with self._lock:
            if self._accepting or resource_kind not in _RESOURCE_PREFIXES.values() or not callable(reader):
                raise ValueError('Sequence monitoring recovery must be composed by the original owner before start.')
            if resource_kind in self._recovery_status:
                raise ValueError('Duplicate Sequence monitoring recovery owner.')
            self._recovery_status[resource_kind] = reader

    def health(self) -> dict:
        with self._lock:
            status = self._status
            if status == 'stopped' and self._thread is not None and self._thread.is_alive():
                status = 'stopping'
            return {
                'status': status, 'coverage_gap': self._gap,
                'scope': _SCOPE, 'usage': 'per_invocation_coverage',
            }

    def query(
        self, resource: m.Resource, *, execution_harness: m.Harness | None = None,
    ) -> m.MonitoringView:
        try:
            with closing(self._open(create=False, write=False)) as connection:
                return m.SequenceMonitoringStore(_DatabaseView(connection)).query(
                    resource, execution_harness=execution_harness,
                )
        except Exception:
            # A failed diagnostic read does not create a writer coverage gap.
            raise _invalid() from None

    @staticmethod
    def _load_rules(connection):
        from .monitoring_control import MonitoringSettingsRecord

        row = connection.execute(f'SELECT payload_json, payload_hash FROM {_SETTINGS} WHERE singleton=1').fetchone()
        if row is None:
            return MonitoringSettingsRecord()
        raw = row['payload_json']
        if type(raw) is not str or len(raw) > 8192 or sha256(raw.encode()).hexdigest() != row['payload_hash']:
            raise _invalid()
        record = MonitoringSettingsRecord.model_validate_json(raw, strict=True)
        if (json.dumps(record.model_dump(mode='json'), sort_keys=True, separators=(',', ':')) != raw
                or (record.last_operation is None) != (record.last_sha256 is None)
                or (record.revision == 0) != (record.last_operation is None)):
            raise _invalid()
        return record

    def rules(self):
        try:
            with closing(self._open(create=False, write=False)) as connection, _transaction(connection, write=False):
                if connection.execute('PRAGMA user_version').fetchone()[0] == _LEGACY_SCHEMA_VERSION:
                    from .monitoring_control import MonitoringSettingsRecord

                    return MonitoringSettingsRecord()
                return self._load_rules(connection)
        except (OSError, ValueError, sqlite3.Error):
            raise _invalid() from None

    def change_rules(self, change, *, authorize):
        from .monitoring_control import MonitoringRuleChange, _next_rules

        if type(change) is not MonitoringRuleChange or not callable(authorize):
            raise _invalid()
        with closing(self._open(create=False, write=True)) as connection, _transaction(connection):
            if authorize() is not True:
                raise _invalid()
            before = self._load_rules(connection)
            result = _next_rules(before, change)
            if result != before:
                raw = json.dumps(result.model_dump(mode='json'), sort_keys=True, separators=(',', ':'))
                connection.execute(f'INSERT INTO {_SETTINGS} VALUES (1, ?, ?) '
                    'ON CONFLICT(singleton) DO UPDATE SET payload_json=excluded.payload_json,payload_hash=excluded.payload_hash',
                    (raw, sha256(raw.encode()).hexdigest()))
            return result

    def query_resources(self, resources: tuple[m.Resource, ...], *, execution_harness: m.Harness):
        return self.read_projection(resources, execution_harness=execution_harness)[1]

    def read_projection(self, resources: tuple[m.Resource, ...], *, execution_harness: m.Harness):
        if type(resources) is not tuple or len(resources) > 128 or len(set(resources)) != len(resources):
            raise _invalid()
        with closing(self._open(create=False, write=False)) as connection, _transaction(connection, write=False):
            state = m._load(connection.execute(m._SELECT).fetchone())
            if connection.execute('PRAGMA user_version').fetchone()[0] == _LEGACY_SCHEMA_VERSION:
                from .monitoring_control import MonitoringSettingsRecord

                settings = MonitoringSettingsRecord()
            else:
                settings = self._load_rules(connection)
            return settings, {resource: m._describe_view(state, m._Filter(
                resource=resource, execution_harness=execution_harness)) for resource in resources}

    def _prepare(self, *, create: bool) -> tuple[Path, bool, tuple[int, int], int]:
        path = self._path.absolute()
        for parent in reversed(path.parents):
            try:
                info = parent.lstat()
            except FileNotFoundError:
                _require(create)
            else:
                _require(stat.S_ISDIR(info.st_mode)
                         and not getattr(info, 'st_file_attributes', 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT)
        if create:
            path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        created, reserved = False, None
        try:
            path.lstat()
        except FileNotFoundError:
            _require(create)
            _sidecars(path, new=True)
            try:
                descriptor = os.open(
                    path, os.O_CREAT | os.O_EXCL | os.O_RDWR | getattr(os, 'O_NOFOLLOW', 0), 0o600,
                )
            except FileExistsError:
                pass
            else:
                try:
                    info = os.fstat(descriptor)
                    reserved = info.st_dev, info.st_ino
                    created = True
                finally:
                    os.close(descriptor)
        identity = _fingerprint(path)
        _require(reserved is None or reserved == identity)
        descriptor = os.open(path, os.O_RDONLY | getattr(os, 'O_NOFOLLOW', 0))
        try:
            info = os.fstat(descriptor)
            _require(identity == (info.st_dev, info.st_ino) and _ordinary_file(info))
            header = os.read(descriptor, 100)
        finally:
            os.close(descriptor)
        if created:
            _require(header == b'')
            version = _SCHEMA_VERSION
        else:
            # Reject foreign/newer files without opening them through SQLite or
            # changing any pragma. This owner never creates WAL-format storage.
            _require(len(header) == 100 and header[:16] == b'SQLite format 3' + bytes([0]))
            _require(header[18:20] == bytes([1, 1]))
            _require(int.from_bytes(header[68:72], 'big') == _APPLICATION_ID)
            version = int.from_bytes(header[60:64], 'big')
            _require(version in {_LEGACY_SCHEMA_VERSION, _SCHEMA_VERSION})
        _sidecars(path, new=created)
        return path, created, identity, version

    def _open(self, *, create: bool, write: bool) -> sqlite3.Connection:
        path, created, identity, version = self._prepare(create=create)
        mode = 'rw' if write else 'ro'
        connection = sqlite3.connect(
            f'{sqlite_file_uri(path)}?mode={mode}', uri=True,
            timeout=_LOCK_TIMEOUT, isolation_level=None,
        )
        successful = False
        try:
            connection.row_factory = sqlite3.Row
            _require(_fingerprint(path) == identity)
            with self._lock:
                _require(self._identity is None or self._identity == identity)
                self._identity = identity
            if write:
                connection.execute('PRAGMA foreign_keys=ON')
            with _transaction(connection, write=write):
                if created:
                    _require(write)
                    m.install_sequence_monitoring_schema(_DatabaseView(connection))
                    for name, sql in _SCHEMA.items():
                        if name != 'sequence_monitoring_state':
                            connection.execute(sql)
                    connection.execute(f'PRAGMA application_id={_APPLICATION_ID}')
                    connection.execute(f'PRAGMA user_version={_SCHEMA_VERSION}')
                elif version == _LEGACY_SCHEMA_VERSION and write:
                    _migrate_v1(connection)
                    version = _SCHEMA_VERSION
                _check_schema(connection, legacy=version == _LEGACY_SCHEMA_VERSION)
                _audit(connection, legacy=version == _LEGACY_SCHEMA_VERSION)
            successful = True
            return connection
        finally:
            if not successful:
                connection.close()

    def _apply(self, connection: sqlite3.Connection, event: _Admission | _Terminal) -> None:
        # Cross-table integrity is audited at open. Point writes plus the
        # passive store's own checks maintain it inside this transaction.
        with _transaction(connection):
            active = connection.execute(
                f'SELECT * FROM {_A} WHERE invocation_id=?', (event.invocation_id,),
            ).fetchone()
            if isinstance(event, _Admission):
                self._admit(connection, event, active)
            else:
                self._finish(connection, event, active)

    def _admit(self, connection, event: _Admission, active) -> None:
        if active is not None:
            _require(_matches(event, _snapshot(active)))
            return
        retained = _passive(connection).get(event.invocation_id)
        if retained is not None:
            _require(_matches(event, retained) and retained.revision == 1)
            return
        _room(connection.execute(f'SELECT count(*) FROM {_A}').fetchone()[0], _ACTIVE_CAPACITY)
        identifier = event.resource.id
        resource = connection.execute(
            f'SELECT * FROM {_R} WHERE resource_id=?', (identifier,),
        ).fetchone()
        if resource is None:
            _room(connection.execute(f'SELECT count(*) FROM {_R}').fetchone()[0], m.MAX_RESOURCES)
            scheme = 'installed' if event.version_revision is not None else 'first_seen'
            connection.execute(f'INSERT INTO {_R} VALUES (?, 0, 0, ?)', (identifier, scheme))
            invocation_seq = version_seq = 0
        else:
            invocation_seq, version_seq = resource['invocation_seq'], resource['version_seq']
            scheme = resource['version_scheme']
        if event.digest is not None and (scheme == 'installed') != (event.version_revision is not None):
            # Missing/unknown evidence does not permanently choose a version scheme.
            _require(version_seq == 0)
            scheme = 'installed' if event.version_revision is not None else 'first_seen'
        _room(invocation_seq, _MAX_ORDINAL)
        digest = event.digest or _UNKNOWN_DIGEST
        version = connection.execute(
            f'SELECT ordinal FROM {_V} WHERE resource_id=? AND digest=?',
            (identifier, digest),
        ).fetchone()
        if version is None:
            if digest == _UNKNOWN_DIGEST:
                version_ordinal = 0
            elif scheme == 'installed':
                version_ordinal = event.version_revision
                if version_ordinal <= version_seq:
                    # Older revisions are never resurrected by a late read or
                    # by replay. Installed rollback must mint its own revision.
                    return
                version_seq = version_ordinal
            else:
                _room(version_seq, _DIGEST_CAPACITY)
                version_seq += 1
                version_ordinal = version_seq
            connection.execute(
                f'INSERT INTO {_V} VALUES (?, ?, ?)', (identifier, digest, version_ordinal),
            )
        else:
            version_ordinal = version['ordinal']
            _require(event.version_revision is None or version_ordinal == event.version_revision)
        invocation_seq += 1
        connection.execute(
            f'UPDATE {_R} SET invocation_seq=?, version_seq=?, version_scheme=? WHERE resource_id=?',
            (invocation_seq, version_seq, scheme, identifier),
        )
        connection.execute(
            f'INSERT INTO {_A} VALUES (?, ?, ?, ?, ?, ?, ?)',
            (event.invocation_id, identifier, digest, invocation_seq, version_ordinal,
             event.execution_harness, event.origin_harness),
        )
        active = connection.execute(
            f'SELECT * FROM {_A} WHERE invocation_id=?', (event.invocation_id,),
        ).fetchone()
        # RETIRED still commits the stable mapping/counter and pending identity.
        _record(connection, _snapshot(active))
        if scheme == 'installed':
            self._prune_installed_versions(connection, identifier)

    def _finish(self, connection, event: _Terminal, active) -> None:
        if active is None:
            retained = _passive(connection).get(event.invocation_id)
            # No unbounded finished-ID index: an unidentifiable finish records a
            # collection gap, not a fabricated call or an asserted replay.
            _require(retained is not None and retained.revision == 1
                     and retained.outcome == event.outcome and retained.attempts == event.attempts
                     and retained.attribution == event.attribution and retained.request_coverage == event.request_coverage
                     and retained.link == event.link and retained.artifact_refs == event.artifact_refs)
            return
        _record(connection, _snapshot(active, revision=1, outcome=event.outcome, attempts=event.attempts,
                                     attribution=event.attribution, request_coverage=event.request_coverage, link=event.link,
                                     artifact_refs=event.artifact_refs))
        connection.execute(f'DELETE FROM {_A} WHERE invocation_id=?', (event.invocation_id,))
        identifier = active['resource_id']
        resource = connection.execute(f'SELECT version_scheme FROM {_R} WHERE resource_id=?', (identifier,)).fetchone()
        if resource['version_scheme'] == 'installed':
            self._prune_installed_versions(connection, identifier)

    @staticmethod
    def _prune_installed_versions(connection, identifier):
        # Keep only the latest configured versions and a pin for any original
        # responsibility still awaiting a terminal result.
        connection.execute(f'''DELETE FROM {_V} WHERE resource_id=? AND ordinal>0
            AND ordinal NOT IN (SELECT ordinal FROM {_V} WHERE resource_id=? ORDER BY ordinal DESC LIMIT ?)
            AND NOT EXISTS(SELECT 1 FROM {_A} WHERE resource_id=? AND {_A}.digest={_V}.digest)''',
            (identifier, identifier, m.VERSIONS_PER_RESOURCE, identifier))

    def _reconcile(self, connection, read_status, stopping: Event, *, cognition_only: bool = False) -> None:
        slots = connection.execute(
            f'SELECT * FROM {_A} ORDER BY resource_id, invocation_ordinal LIMIT ?',
            (_ACTIVE_CAPACITY + 1,),
        ).fetchall()
        _require(len(slots) <= _ACTIVE_CAPACITY)
        for slot in slots:
            if stopping.is_set():
                # Leave unprocessed entries durable; the next start can retry.
                break
            try:
                # No SQLite transaction or lifecycle lock spans this callback.
                resource = _resource_from_id(slot['resource_id'])
                identifier = slot['invocation_id']
                if cognition_only and (slot['execution_harness'] != 'beichen' or
                        not resource.id.startswith(('tool_group:', 'tool_group_sha256:', 'managed_skill:', 'managed_skill_sha256:'))):
                    continue
                if resource.id.startswith(('protocol:', 'protocol_sha256:')):
                    _require(read_status is not None)
                    status = read_status(identifier)
                    if status in _LIVE:
                        continue
                    _require(status in _STATUS_OUTCOME)
                    outcome = _STATUS_OUTCOME[status]
                else:
                    reader = self._recovery_status.get(resource.kind)
                    _require(reader is not None)
                    outcome = reader(identifier)
                    if outcome in _LIVE:
                        continue
                    _require(outcome in _FINAL)
                self._apply(connection, _Terminal(identifier, outcome))
            except Exception:
                self._mark_gap()

    def _run(self, queue, stopping: Event, read_status) -> None:
        connection = None
        try:
            try:
                connection = self._open(create=True, write=True)
                self._reconcile(connection, read_status, stopping)
            except Exception:
                self._mark_gap()
            with self._lock:
                if not stopping.is_set():
                    self._status = 'running' if connection is not None else 'unavailable'
                if connection is None:
                    self._accepting = False
            if connection is None:
                stopping.wait()
                return
            while not (stopping.is_set() and queue.empty()):
                event = queue.get()
                try:
                    if event is _Wake.RECONCILE:
                        self._reconcile(connection, read_status, stopping, cognition_only=True)
                    elif event is not _Wake.DRAIN:
                        self._apply(connection, event)
                except Exception:
                    self._mark_gap()
                    if connection.in_transaction:
                        connection.close()
                        connection = None
                        with self._lock:
                            self._accepting = False
                            if not stopping.is_set():
                                self._status = 'unavailable'
                        stopping.wait()
                        return
                finally:
                    queue.task_done()
        except Exception:
            self._mark_gap()
        finally:
            if connection is not None:
                try:
                    connection.close()
                except Exception:
                    self._mark_gap()
            with self._lock:
                self._accepting = False
                self._queue = self._stop_event = None
                self._status = 'stopped'
