from contextlib import closing
import hashlib
import os
import sqlite3
import subprocess
import sys
from threading import Event
import time

import pytest

from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.sequence_protocol import monitoring as m
from core.beichen_hub.sequence_protocol import monitoring_owner as o
from core.beichen_hub.sequence_protocol.protocol_pin import ProtocolVersionPin


PROTOCOL_ID = 'monitor.test'
RESOURCE = o.protocol_monitoring_resource(PROTOCOL_ID)
PIN = ProtocolVersionPin(ref_id=PROTOCOL_ID, version='9.0.0', definition_hash='f' * 64)


def eventually(predicate):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        try:
            if predicate():
                return
        except (HubRuntimeError, sqlite3.Error):
            pass
        time.sleep(0.005)
    pytest.fail('bounded monitoring wait expired')


def start(monitor, **kwargs):
    monitor.start(**kwargs)
    eventually(lambda: monitor.health()['status'] in {'running', 'unavailable'})
    assert monitor.health()['status'] == 'running'


def stop(monitor):
    monitor.stop()
    eventually(lambda: monitor.health()['status'] == 'stopped')


@pytest.fixture
def factory():
    monitors = []

    def make(path):
        monitor = o.SequenceProtocolMonitor(path)
        monitors.append(monitor)
        return monitor

    yield make
    for monitor in monitors:
        monitor.stop()
    for monitor in monitors:
        eventually(lambda: monitor.health()['status'] == 'stopped')


def admit(monitor, invocation_id, pin=PIN, harness='beichen', origin='workbench'):
    monitor.observe_admission(
        pin=pin, invocation_id=_id(invocation_id),
        execution_harness=harness, origin_harness=origin,
    )


def _id(label):
    return 'inv_' + hashlib.sha256(label.encode()).hexdigest()[:32]


def terminal(monitor, label, *, outcome):
    monitor.observe_terminal(_id(label), outcome=outcome)


def rows(path, sql):
    with closing(sqlite3.connect(f'{path.as_uri()}?mode=ro', uri=True, timeout=0.1)) as connection:
        connection.row_factory = sqlite3.Row
        return connection.execute(sql).fetchall()


def test_constructor_namespace_and_read_only_query(tmp_path, factory):
    path = tmp_path / 'missing' / 'monitor.sqlite'
    monitor = factory(path)
    assert not path.parent.exists()
    assert monitor.health() == {
        'status': 'stopped', 'coverage_gap': False,
        'scope': 'registered_graphs_and_owned_sequence_resource_observations', 'usage': 'per_invocation_coverage',
    }
    with pytest.raises(HubRuntimeError):
        monitor.query(RESOURCE)
    assert not path.parent.exists()
    assert not monitor.health()['coverage_gap']
    short = 'a.' + 'b' * 117
    long = 'a.' + 'b' * 118
    assert o.protocol_monitoring_resource(short).id == 'protocol:' + short
    assert o.protocol_monitoring_resource(long).id == (
        'protocol_sha256:' + hashlib.sha256(long.encode('utf-8')).hexdigest()
    )
    for invalid in ('a', 'A.b', 'a..b', 'a.b ', 'a.b' + chr(10)):
        with pytest.raises(ValueError):
            o.protocol_monitoring_resource(invalid)
    installed = factory(path)
    start(installed)
    stop(installed)
    assert installed.query(RESOURCE).invocation_count == 0
    assert rows(path, 'PRAGMA application_id')[0][0] == o._APPLICATION_ID
    assert rows(path, 'PRAGMA user_version')[0][0] == o._SCHEMA_VERSION


@pytest.mark.skipif(os.name != 'nt', reason='Native Windows drive namespace')
def test_windows_verbatim_monitoring_database_survives_cold_reopen(tmp_path, factory):
    plain = tmp_path / 'ordinary path # % \u6d4b\u8bd5' / 'monitor.sqlite3'
    verbatim = type(plain)('\\\\?\\' + str(plain))
    monitor = factory(verbatim)
    start(monitor)
    admit(monitor, 'native-verbatim')
    terminal(monitor, 'native-verbatim', outcome='succeeded')
    stop(monitor)

    assert plain.stat().st_size > 100
    before = (plain.stat().st_mtime_ns, plain.read_bytes())
    reopened = factory(verbatim)
    summary = reopened.query(RESOURCE)
    assert summary.invocation_count == 1
    assert summary.snapshots[0].invocation_id == _id('native-verbatim')
    assert summary.snapshots[0].outcome == 'succeeded'
    assert (plain.stat().st_mtime_ns, plain.read_bytes()) == before
    start(reopened)
    stop(reopened)
    assert reopened.query(RESOURCE) == summary


def test_fifo_retention_reverse_completion_reopen_and_historical_pin(tmp_path, factory):
    path = tmp_path / 'monitor.sqlite'
    monitor = factory(path)
    start(monitor)
    pins = [
        ProtocolVersionPin(ref_id=PROTOCOL_ID, version=version, definition_hash=digest * 64)
        for version, digest in [('9.0', 'f'), ('1.0', '1'), ('20.0', 'e'), ('1.0', '2')]
    ]
    admissions = []
    for bucket, pin in enumerate(pins):
        for n in range(31):
            identifier = f'v{bucket}-call-{n}'
            harness = 'beichen' if n % 2 == 0 else 'workbench'
            admit(monitor, identifier, pin, harness)
            admissions.append((identifier, pin, harness))
    for identifier, _, _ in reversed(admissions):
        terminal(monitor, identifier, outcome='succeeded')
    stop(monitor)  # Accepted events, including terminals, must drain.
    view = monitor.query(RESOURCE)
    assert view.invocation_count == 90
    assert {s.version for s in view.snapshots} == {p.definition_hash for p in pins[1:]}
    for bucket in range(1, 4):
        snapshots = [s for s in view.snapshots if s.version == pins[bucket].definition_hash]
        assert len(snapshots) == 30
        assert {s.version_first_seen for s in snapshots} == {bucket + 1}
        assert {s.invocation_first_seen for s in snapshots} == set(
            range(bucket * 31 + 2, (bucket + 1) * 31 + 1)
        )
    assert all(s.revision == 1 and s.outcome == 'succeeded' for s in view.snapshots)
    assert all(not s.attempts and not s.artifact_refs for s in view.snapshots)
    assert view.usage.request_count == 0
    assert view.usage.invocations_without_requests == 90
    assert view.usage.actual_total_tokens.known_sum is None
    for harness in ('beichen', 'workbench'):
        assert monitor.query(RESOURCE, execution_harness=harness).invocation_count == 45
    assert not monitor.health()['coverage_gap']

    reopened = factory(path)
    start(reopened)
    identifier, pin, harness = admissions[-1]
    admit(reopened, identifier, pin, harness)  # Retained exact admission replay.
    terminal(reopened, identifier, outcome='succeeded')
    admit(reopened, 'historical', pins[0])
    terminal(reopened, 'historical', outcome='succeeded')
    newest = ProtocolVersionPin(ref_id=PROTOCOL_ID, version='0.0', definition_hash='c' * 64)
    admit(reopened, 'newest', newest)
    terminal(reopened, 'newest', outcome='unknown')
    stop(reopened)
    view = reopened.query(RESOURCE)
    assert view.invocation_count == 61
    assert {s.version for s in view.snapshots} == {
        pins[2].definition_hash, pins[3].definition_hash, newest.definition_hash,
    }
    assert all(s.invocation_id != _id('historical') for s in view.snapshots)
    newest_snapshot = next(s for s in view.snapshots if s.invocation_id == _id('newest'))
    assert (newest_snapshot.invocation_first_seen, newest_snapshot.version_first_seen) == (126, 5)
    metadata = rows(path, f'SELECT * FROM {o._V} ORDER BY ordinal')
    assert [(r['digest'], r['ordinal']) for r in metadata] == [
        (p.definition_hash, n) for n, p in enumerate(pins + [newest], 1)
    ]
    assert rows(path, f'SELECT invocation_seq FROM {o._R}')[0][0] == 126
    assert rows(path, f'SELECT count(*) FROM {o._A}')[0][0] == 0
    assert not reopened.health()['coverage_gap']


def _downgrade_monitor_indexes_to_exact_v1(path):
    with closing(sqlite3.connect(path, isolation_level=None)) as connection, o._transaction(connection):
        for table, columns in ((o._A, '*'), (o._V, '*'), (o._R, 'resource_id,invocation_seq,version_seq')):
            connection.execute(f'CREATE TEMP TABLE keep AS SELECT {columns} FROM {table}')
            connection.execute(f'DROP TABLE {table}')
            connection.execute(o._V1_SCHEMA[table])
            connection.execute(f'INSERT INTO {table} SELECT * FROM keep')
            connection.execute('DROP TABLE keep')
        connection.execute('PRAGMA user_version=1')
        connection.execute(f'DROP TABLE {o._SETTINGS}')


def test_v1_nonempty_monitor_migrates_transactionally_without_changing_graph_payload(tmp_path, factory, monkeypatch):
    path = tmp_path / 'existing-monitor.sqlite'
    original = factory(path)
    start(original)
    admit(original, 'confirmed')
    terminal(original, 'confirmed', outcome='succeeded')
    admit(original, 'pending')
    stop(original)
    before = original.query(RESOURCE)
    _downgrade_monitor_indexes_to_exact_v1(path)
    initial_bytes = path.read_bytes()
    assert factory(path).query(RESOURCE) == before
    assert path.read_bytes() == initial_bytes  # A passive diagnostic doesn't migrate.

    migrate = o._migrate_v1

    def fail_after_copy(connection):
        migrate(connection)
        raise RuntimeError('simulated post-copy failure')

    with monkeypatch.context() as patch:
        patch.setattr(o, '_migrate_v1', fail_after_copy)
        failed = factory(path)
        failed.start()
        eventually(lambda: failed.health()['status'] == 'unavailable')
        stop(failed)
    assert path.read_bytes() == initial_bytes

    updated = factory(path)
    start(updated, read_status=lambda uid: 'awaiting_child' if uid == _id('pending') else None)
    stop(updated)
    assert rows(path, 'PRAGMA user_version')[0][0] == 2
    assert updated.query(RESOURCE) == before


def test_installed_versions_keep_only_latest_and_unsettled_without_old_512_ceiling(tmp_path, factory):
    path = tmp_path / 'installed-monitor.sqlite'
    monitor = factory(path)
    resource = o.owned_monitoring_resource('mcp', 'user.tools.test')
    start(monitor)

    def submit(number, *, terminal_outcome='succeeded', version=None, revision=None):
        if version is None and revision is not None:
            version = hashlib.sha256(str(revision).encode()).hexdigest()
        identity = f'mcpop_{number:032x}'
        monitor.observe_resource_admission(resource=resource, version_sha256=version, version_revision=revision,
            invocation_id=identity, execution_harness='beichen', origin_harness='workbench')
        if terminal_outcome is not None:
            monitor.observe_resource_terminal(identity, outcome=terminal_outcome,
                attempts=(m.AttemptFact(attempt_id=identity, outcome=terminal_outcome),))

    submit(0, revision=1, terminal_outcome=None)
    for offset in range(2, 528, 48):
        for revision in range(offset, min(offset + 48, 528)):
            submit(revision, revision=revision)
        monitor._queue.join()  # bounded producer batches, no dropped queue events.
    submit(529)  # Unknown version occupies a separate bucket.
    monitor._queue.join()
    snapshot = monitor.query(resource)
    assert snapshot.invocation_count == 4
    assert {item.version_first_seen for item in snapshot.snapshots} == {525, 526, 527, None}
    assert snapshot.attempt_count == 4 and snapshot.usage.actual_total_tokens.known_sum is None
    assert rows(path, f'SELECT count(*) FROM {o._V}')[0][0] == 5  # the old pending pin also survives
    monitor.observe_resource_terminal('mcpop_' + '0' * 32, outcome='unknown')
    submit(532, revision=1, terminal_outcome=None)  # retired revision cannot become new
    stop(monitor)
    assert rows(path, f'SELECT count(*) FROM {o._V}')[0][0] == 4
    assert rows(path, f'SELECT count(*) FROM {o._A}')[0][0] == 0
    assert monitor.query(resource) == snapshot and not monitor.health()['coverage_gap']


def test_pruned_active_survives_restart_and_authoritative_continuation(tmp_path, factory):
    path = tmp_path / 'monitor.sqlite'
    seed = factory(path)
    start(seed)
    admit(seed, 'pruned')
    for n in range(31):
        admit(seed, f'done-{n}', harness='workbench')
        terminal(seed, f'done-{n}', outcome='succeeded')
    admit(seed, 'continuing', origin=None)
    stop(seed)
    assert all(s.invocation_id != _id('pruned') for s in seed.query(RESOURCE).snapshots)
    assert rows(path, f'SELECT count(*) FROM {o._A}')[0][0] == 2
    seen = []

    def read_status(identifier):
        seen.append(identifier)
        # This succeeds only if reconciliation holds no monitoring write lock.
        with closing(sqlite3.connect(path, isolation_level=None, timeout=0.1)) as connection:
            connection.execute('BEGIN IMMEDIATE')
            connection.rollback()
        return 'awaiting_child' if identifier == _id('pruned') else 'running'

    recovered = factory(path)
    start(recovered, read_status=read_status)
    assert set(seen) == {_id('pruned'), _id('continuing')}
    assert rows(path, f'SELECT invocation_seq FROM {o._R}')[0][0] == 33
    terminal(recovered, 'pruned', outcome='succeeded')
    terminal(recovered, 'continuing', outcome='failed')
    stop(recovered)
    view = recovered.query(RESOURCE)
    assert view.invocation_count == 30
    assert all(s.invocation_id != _id('pruned') for s in view.snapshots)
    continuing = next(s for s in view.snapshots if s.invocation_id == _id('continuing'))
    assert (continuing.invocation_first_seen, continuing.revision, continuing.outcome) == (33, 1, 'failed')
    assert rows(path, f'SELECT invocation_seq FROM {o._R}')[0][0] == 33
    assert rows(path, f'SELECT count(*) FROM {o._A}')[0][0] == 0
    assert not recovered.health()['coverage_gap']


@pytest.mark.parametrize('status,outcome,revision,gap', [
    ('completed', 'succeeded', 1, False), ('failed', 'failed', 1, False),
    ('cancelled_partial', 'cancelled', 1, False), ('blocked', 'unknown', 1, False),
    ('uncertain', 'unknown', 1, False), ('recovery_blocked', 'unknown', 1, False),
    ('running', 'unknown', 0, False), ('awaiting_child', 'unknown', 0, False),
    (None, 'unknown', 0, True), ('invalid', 'unknown', 0, True),
    ('raises', 'unknown', 0, True),
])
def test_reconciliation_uses_only_prior_active(tmp_path, factory, status, outcome, revision, gap):
    path = tmp_path / 'monitor.sqlite'
    seed = factory(path)
    start(seed)
    admit(seed, 'recover')
    stop(seed)

    def read_status(identifier):
        assert identifier == _id('recover')
        if status == 'raises':
            raise RuntimeError('simulated unavailable reader')
        return status

    recovered = factory(path)
    start(recovered, read_status=read_status)
    snapshot, = recovered.query(RESOURCE).snapshots
    assert (snapshot.outcome, snapshot.revision, snapshot.invocation_first_seen) == (outcome, revision, 1)
    assert recovered.health()['coverage_gap'] is gap
    assert rows(path, f'SELECT invocation_seq FROM {o._R}')[0][0] == 1
    assert rows(path, f'SELECT count(*) FROM {o._A}')[0][0] == (1 if revision == 0 else 0)


def test_atomic_rollback_replays_conflicts_and_missing_finish(tmp_path, factory, monkeypatch):
    path = tmp_path / 'monitor.sqlite'
    original = m.SequenceMonitoringStore.record
    failures = {(_id('rollback'), 0), (_id('pending'), 1)}

    def fail_after_passive_write(store, snapshot):
        result = original(store, snapshot)
        key = snapshot.invocation_id, snapshot.revision
        if key in failures:
            failures.remove(key)
            raise RuntimeError('simulated post-write failure')
        return result

    monkeypatch.setattr(m.SequenceMonitoringStore, 'record', fail_after_passive_write)
    monitor = factory(path)
    start(monitor)
    admit(monitor, 'rollback')
    admit(monitor, 'pending')
    eventually(lambda: monitor.query(RESOURCE).invocation_count == 1)
    snapshot, = monitor.query(RESOURCE).snapshots
    assert (snapshot.invocation_id, snapshot.invocation_first_seen) == (_id('pending'), 1)
    admit(monitor, 'pending')  # Exact active replay allocates nothing.
    terminal(monitor, 'pending', outcome='succeeded')
    admit(monitor, 'barrier')
    eventually(lambda: monitor.query(RESOURCE).invocation_count == 2)
    pending = next(s for s in monitor.query(RESOURCE).snapshots if s.invocation_id == _id('pending'))
    assert (pending.revision, pending.outcome) == (0, 'unknown')
    assert rows(path, f'SELECT count(*) FROM {o._A}')[0][0] == 2
    terminal(monitor, 'pending', outcome='succeeded')
    terminal(monitor, 'barrier', outcome='succeeded')
    admit(monitor, 'pending')
    terminal(monitor, 'pending', outcome='succeeded')
    conflicting = ProtocolVersionPin(ref_id=PROTOCOL_ID, version='1.0', definition_hash='a' * 64)
    admit(monitor, 'pending', conflicting)
    terminal(monitor, 'pending', outcome='failed')
    terminal(monitor, 'not-observed', outcome='unknown')
    terminal(monitor, 'pending', outcome='started')
    stop(monitor)
    assert all(s.revision == 1 and s.outcome == 'succeeded' for s in monitor.query(RESOURCE).snapshots)
    counter, = rows(path, f'SELECT invocation_seq, version_seq FROM {o._R}')
    assert tuple(counter) == (2, 1)
    assert rows(path, f'SELECT count(*) FROM {o._A}')[0][0] == 0
    assert monitor.health()['coverage_gap']


def test_busy_write_isolated_and_later_events_progress(tmp_path, factory):
    path = tmp_path / 'monitor.sqlite'
    monitor = factory(path)
    start(monitor)
    with closing(sqlite3.connect(path, isolation_level=None)) as connection:
        connection.execute('BEGIN IMMEDIATE')
        admit(monitor, 'lost-to-busy')
        eventually(lambda: monitor.health()['coverage_gap'])
        connection.rollback()
    admit(monitor, 'kept')
    terminal(monitor, 'kept', outcome='succeeded')
    stop(monitor)
    snapshot, = monitor.query(RESOURCE).snapshots
    assert (snapshot.invocation_id, snapshot.invocation_first_seen) == (_id('kept'), 1)
    start(monitor)
    stop(monitor)
    assert monitor.health()['coverage_gap']


def test_start_stop_overflow_do_not_wait_for_reader_or_overlap_writer(tmp_path, factory, monkeypatch):
    path = tmp_path / 'monitor.sqlite'
    seed = factory(path)
    start(seed)
    admit(seed, 'prior')
    stop(seed)
    monkeypatch.setattr(o, '_QUEUE_CAPACITY', 4)
    entered, release, exited = Event(), Event(), Event()

    def read_status(identifier):
        entered.set()
        try:
            if not release.wait(3):
                raise RuntimeError('barrier timed out')
            return 'running'
        finally:
            exited.set()

    monitor = factory(path)
    try:
        monitor.start(read_status=read_status)
        assert entered.wait(1) and not exited.is_set()
        writer = monitor._thread
        for n in range(4):
            admit(monitor, f'queued-{n}')
        admit(monitor, 'overflow')
        assert monitor._queue.qsize() == 4
        assert monitor.health()['coverage_gap']
        monitor.stop()
        monitor.start()
        assert monitor._thread is writer and not exited.is_set()
        assert monitor.health()['status'] == 'stopping'
        assert monitor.query(RESOURCE).invocation_count == 1
    finally:
        release.set()
    eventually(lambda: monitor.health()['status'] == 'stopped')
    assert rows(path, f'SELECT invocation_seq FROM {o._R}')[0][0] == 5
    assert monitor.query(RESOURCE).invocation_count == 5
    assert all(s.invocation_id != _id('overflow') for s in monitor.query(RESOURCE).snapshots)
    start(monitor, read_status=lambda identifier: 'completed')
    stop(monitor)
    assert all(s.revision == 1 for s in monitor.query(RESOURCE).snapshots)
    assert rows(path, f'SELECT invocation_seq FROM {o._R}')[0][0] == 5


def test_thread_start_failure_is_bounded_and_restartable(tmp_path, factory, monkeypatch):
    path = tmp_path / 'monitor.sqlite'
    monitor = factory(path)

    def fail_start(thread):
        raise RuntimeError('simulated thread startup failure')

    with monkeypatch.context() as patcher:
        patcher.setattr(o.Thread, 'start', fail_start)
        monitor.start()
    assert monitor.health()['status'] == 'stopped'
    assert monitor.health()['coverage_gap']
    assert monitor._queue is None and not path.exists()
    start(monitor)
    admit(monitor, 'after-start-failure')
    terminal(monitor, 'after-start-failure', outcome='denied')
    stop(monitor)
    assert monitor.query(RESOURCE).snapshots[0].outcome == 'denied'
    assert monitor.health()['coverage_gap']


@pytest.mark.parametrize('kind', ['foreign', 'corrupt', 'empty', 'newer', 'metadata'])
def test_unusable_storage_is_not_rewritten(tmp_path, factory, kind):
    path = tmp_path / 'monitor.sqlite'
    if kind in {'newer', 'metadata'}:
        seed = factory(path)
        start(seed)
        admit(seed, 'prior')
        stop(seed)
        with closing(sqlite3.connect(path)) as connection:
            if kind == 'newer':
                connection.execute(f'PRAGMA user_version={o._SCHEMA_VERSION + 1}')
            else:
                connection.execute(f'UPDATE {o._V} SET ordinal=2')
            connection.commit()
    elif kind == 'foreign':
        with closing(sqlite3.connect(path)) as connection:
            connection.execute('CREATE TABLE business(value TEXT)')
            connection.execute('INSERT INTO business VALUES (?)', ('preserve',))
            connection.commit()
    else:
        path.write_bytes(b'not sqlite' if kind == 'corrupt' else b'')
    before = path.read_bytes()
    monitor = factory(path)
    monitor.start()
    eventually(lambda: monitor.health()['status'] == 'unavailable')
    admit(monitor, 'discarded')
    stop(monitor)
    with pytest.raises(HubRuntimeError):
        monitor.query(RESOURCE)
    assert path.exists() and path.read_bytes() == before
    assert monitor._queue is None
    assert monitor.health() == {
        'status': 'stopped', 'coverage_gap': True,
        'scope': 'registered_graphs_and_owned_sequence_resource_observations', 'usage': 'per_invocation_coverage',
    }


@pytest.mark.parametrize('kind', ['symlink', 'hardlink'])
def test_owned_file_aliases_are_rejected_without_rewrite(tmp_path, factory, kind):
    target, alias = tmp_path / 'target.sqlite', tmp_path / 'alias.sqlite'
    seed = factory(target)
    start(seed)
    stop(seed)
    before = target.read_bytes()
    try:
        if kind == 'symlink':
            os.symlink(target, alias)
        else:
            os.link(target, alias)
    except OSError:
        pytest.skip('filesystem does not support this alias')
    monitor = factory(alias)
    monitor.start()
    eventually(lambda: monitor.health()['status'] == 'unavailable')
    stop(monitor)
    with pytest.raises(HubRuntimeError):
        monitor.query(RESOURCE)
    assert target.read_bytes() == before


@pytest.mark.skipif(sys.platform != 'win32', reason='Windows junction boundary')
def test_parent_junction_is_rejected_before_creating_directories_or_monitor_data(tmp_path, factory):
    target, alias = tmp_path / 'ordinary-directory', tmp_path / 'junction'
    target.mkdir()
    result = subprocess.run(['cmd.exe', '/d', '/c', 'mklink', '/J', str(alias), str(target)],
        capture_output=True, timeout=5, creationflags=subprocess.CREATE_NO_WINDOW)
    if result.returncode != 0:
        pytest.skip('junction creation not allowed under this test identity')
    try:
        monitor = factory(alias / 'not-created' / 'monitor.sqlite3')
        monitor.start()
        eventually(lambda: monitor.health()['status'] == 'unavailable')
        assert monitor.health()['coverage_gap']
        assert list(target.iterdir()) == []
    finally:
        alias.rmdir()
