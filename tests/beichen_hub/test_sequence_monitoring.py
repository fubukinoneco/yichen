from __future__ import annotations

import hashlib
import json
import sqlite3
from contextlib import contextmanager

import pytest
from pydantic import ValidationError

from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.sequence_protocol import monitoring as m

RESOURCE = m.Resource(kind='skill', id='resource-1')
ROW_SQL = 'SELECT payload_json, payload_hash FROM sequence_monitoring_state WHERE singleton=1'


class Database:
    def __init__(self, path=':memory:'):
        self.connection = sqlite3.connect(path, isolation_level=None)
        self.connection.row_factory = sqlite3.Row
        self.fail_commit = False

    def read_one(self, sql):
        return self.connection.execute(sql).fetchone()

    @contextmanager
    def transaction(self):
        self.connection.execute('BEGIN IMMEDIATE')
        try:
            yield self.connection
            if self.fail_commit:
                raise RuntimeError('simulated commit failure')
            self.connection.commit()
        except BaseException:
            self.connection.rollback()
            raise


@pytest.fixture
def db():
    database = Database()
    m.install_sequence_monitoring_schema(database)
    yield database
    database.connection.close()


def snapshot(i='inv-1', *, seq=1, version='v1', vseq=1, **changes):
    data = dict(
        resource=RESOURCE, version=version,
        version_first_seen=None if version is None else vseq,
        invocation_id=i, invocation_first_seen=seq, revision=0,
        execution_harness='beichen', origin_harness='workbench', outcome='started',
    )
    data.update(changes)
    return m.InvocationSnapshot(**data)


def replace(s, **changes):
    data = s.model_dump(mode='python')
    data.update(changes)
    return m.InvocationSnapshot.model_validate(data, strict=True)


@contextmanager
def fails(code):
    with pytest.raises(HubRuntimeError) as caught:
        yield
    assert caught.value.code == code


def raw(db):
    return db.read_one(ROW_SQL)['payload_json']


def direct_record(state, observation):
    # Exercise the same bounded transition as record(), without thousands of
    # SQLite transactions or repeated whole-state serialization/loading.
    updated = m._advance(state, observation, m._hash(m._dump(observation)))
    assert updated is not None
    return updated


def seed_state(db, state):
    m._audit(state)
    payload = m._dump(state)
    assert len(payload.encode('utf-8')) <= m.MAX_STATE_BYTES
    with db.transaction() as connection:
        connection.execute(
            'INSERT INTO sequence_monitoring_state(singleton, payload_json, payload_hash) '
            'VALUES (1, ?, ?)',
            (payload, m._hash(payload)),
        )


def stream_snapshot(n):
    version = (n - 1) // 4 + 1
    requests = tuple(m.RequestUsage(
        provider='p', request_id=f'r{n}-{j}', actual_input_tokens=1,
    ) for j in range(3))
    return snapshot(
        f'call-{n}', seq=n, version=f'v{version}', vseq=version,
        attempts=(m.AttemptFact(attempt_id='a', outcome='started', requests=requests),),
    )


def test_explicit_install_and_persistent_replay(tmp_path):
    path = tmp_path / 'monitor.sqlite'
    database = Database(path)
    try:
        store = m.SequenceMonitoringStore(database)
        with pytest.raises(sqlite3.OperationalError):
            store.query(RESOURCE)
        m.install_sequence_monitoring_schema(database)
        m.install_sequence_monitoring_schema(database)
        assert store.record(snapshot()) is True
    finally:
        database.connection.close()
    database = Database(path)
    try:
        store = m.SequenceMonitoringStore(database)
        assert store.record(snapshot()) is False
        assert store.query(RESOURCE).invocation_count == 1
    finally:
        database.connection.close()


def test_retention_is_total_across_harnesses_and_unknown_is_separate(db):
    store = m.SequenceMonitoringStore(db)
    versions = [('v10', 10), ('v2', 20), ('v11', 30), ('v1', 40)]
    buckets = versions + [(None, None)]
    for bucket, (version, vseq) in enumerate(buckets):
        for i in range(35):
            store.record(snapshot(
                f'{version}-{i}', seq=bucket * 35 + i + 1, version=version, vseq=vseq,
                execution_harness='beichen' if i % 2 == 0 else 'workbench',
            ))
    view = store.query(RESOURCE)
    assert view.invocation_count == 120
    assert {s.version for s in view.snapshots} == {'v2', 'v11', 'v1', None}
    for bucket, (version, _) in enumerate(buckets):
        if version == 'v10':
            continue
        assert {s.invocation_first_seen for s in view.snapshots if s.version == version} == set(
            range(bucket * 35 + 6, (bucket + 1) * 35 + 1)
        )
    orders = [s.invocation_first_seen for s in view.snapshots]
    assert orders == sorted(orders, reverse=True)
    for harness in ('beichen', 'workbench'):
        filtered = store.query(RESOURCE, execution_harness=harness)
        assert filtered.invocation_count == 60
        assert all(s.execution_harness == harness for s in filtered.snapshots)
        assert all(s.origin_harness == 'workbench' for s in filtered.snapshots)
    other = m.Resource(kind='mcp', id=RESOURCE.id)
    store.record(snapshot('other', resource=other))
    assert store.query(other).invocation_count == 1
    assert store.query(RESOURCE).invocation_count == 120
    assert store.query(m.Resource(kind='skill', id='resource')).invocation_count == 0


def test_late_records_cannot_revive_versions_or_displace_newer_invocations(db):
    store = m.SequenceMonitoringStore(db)
    versions = [snapshot(f'version-{n}', seq=i, version=f'v{n}', vseq=n)
                for i, n in enumerate((10, 20, 30, 40), 1)]
    for s in versions:
        store.record(s)
    before = raw(db)
    # No historical receipt remains: even an exact old revision is RETIRED,
    # rather than claimed to be a verified replay or historical conflict.
    for s in (versions[0], replace(versions[0], revision=1, outcome='succeeded'),
              replace(versions[0], outcome='failed'),
              snapshot('retired-new-id', seq=5, version='v10', vseq=10),
              snapshot('unseen-old-version', seq=5, version='v5', vseq=5),
              snapshot('old-ordinal-new-version', seq=1, version='v50', vseq=50),
              snapshot('old-ordinal-unknown', seq=1, version=None)):
        with fails(m.RETIRED):
            store.record(s)
    assert raw(db) == before
    for n in range(100, 130):
        store.record(snapshot(f'fresh-{n}', seq=n, version='v40', vseq=40))
    before = raw(db)
    with fails(m.RETIRED):
        store.record(snapshot('unseen-old-invocation', seq=99, version='v40', vseq=40))
    assert raw(db) == before
    oldest = snapshot('fresh-100', seq=100, version='v40', vseq=40)
    final = replace(oldest, revision=1, outcome='succeeded')
    assert store.record(oldest) is False
    assert store.record(final) is True
    assert store.record(oldest) is False
    store.record(snapshot('fresh-130', seq=130, version='v40', vseq=40))
    assert {s.invocation_first_seen for s in store.query(RESOURCE).snapshots
            if s.version == 'v40'} == set(range(101, 131))
    before = raw(db)
    for s in (oldest, final, replace(oldest, revision=2, outcome='unknown'),
              snapshot('renamed-old-call', seq=100, version='v50', vseq=50)):
        with fails(m.RETIRED):
            store.record(s)
    assert raw(db) == before
    # A retained call below a mark raised by another version remains updateable.
    assert store.record(versions[1]) is False
    assert store.record(replace(versions[1], revision=1, outcome='succeeded')) is True


def test_creation_ordinals_not_delivery_order_select_the_version_window(db):
    store = m.SequenceMonitoringStore(db)
    for n in (20, 40, 30, 25):
        store.record(snapshot(f'v{n}', seq=n, version=f'v{n}', vseq=n))
    assert {s.version for s in store.query(RESOURCE).snapshots} == {'v25', 'v30', 'v40'}
    assert store.record(snapshot('late-35', seq=35, version='v30', vseq=30)) is True
    assert [s.invocation_first_seen for s in store.query(RESOURCE).snapshots] == [40, 35, 30, 25]
    before = raw(db)
    for s in (snapshot('v20', seq=20, version='v20', vseq=20),
              snapshot('unseen-v10', seq=50, version='v10', vseq=10),
              snapshot('unseen-below-floor', seq=19, version='v25', vseq=25)):
        with fails(m.RETIRED):
            store.record(s)
    assert raw(db) == before


def test_revisions_identity_and_conflicting_historical_replay(db):
    store = m.SequenceMonitoringStore(db)
    first = snapshot(outcome='loaded')
    final = replace(first, revision=1, outcome='succeeded')
    assert store.record(first) is True
    assert store.record(final) is True
    assert store.record(first) is False
    assert store.record(final) is False
    assert store.query(RESOURCE).snapshots[0].outcome == 'succeeded'
    before = raw(db)
    for changes in ({'outcome': 'failed'}, {'execution_harness': 'workbench'},
                    {'origin_harness': None}, {'invocation_first_seen': 2},
                    {'version': 'v2', 'version_first_seen': 2}, {'revision': 3}):
        with fails(m.CONFLICT):
            store.record(replace(first, **changes))
    with fails(m.CONFLICT):
        store.record(snapshot('ordinal-collision'))
    with fails(m.CONFLICT):
        store.record(snapshot('cross-version-ordinal-collision', version='v2', vseq=2))
    with fails(m.CONFLICT):
        store.record(snapshot('version-collision', seq=2, version='another-version'))
    with fails(m.CONFLICT):
        store.record(snapshot('version-ordinal-rewrite', seq=2, vseq=2))
    with fails(m.CONFLICT):
        store.record(snapshot('missing-first-revision', seq=2, revision=1))
    assert raw(db) == before


def test_partial_actual_usage_and_distinct_attempt_errors(db):
    store = m.SequenceMonitoringStore(db)
    request = m.RequestUsage(provider='p', request_id='r1')
    error = m.AttemptError(error_id='e1', code='TIMEOUT')
    a1 = m.AttemptFact(attempt_id='a1', outcome='failed', errors=(error,), requests=(request,))
    first = snapshot(attempts=(a1,), artifact_refs=('artifact-1',))
    store.record(first)
    unknown = store.query(RESOURCE).usage
    assert unknown.actual_total_tokens == m.CounterSum(known_sum=None, unknown_count=1)
    partial = m.RequestUsage(provider='p', request_id='r1', actual_input_tokens=11)
    a1 = a1.model_copy(update={'requests': (partial,)})
    a2 = m.AttemptFact(
        attempt_id='a2', outcome='failed',
        errors=(m.AttemptError(error_id='e2', code='TIMEOUT'),),
        requests=(m.RequestUsage(provider='p', request_id='r2', actual_output_tokens=7),
                  m.RequestUsage(provider='p', request_id='r0', actual_input_tokens=0,
                                 actual_output_tokens=0, actual_total_tokens=0)),
    )
    final = replace(first, revision=1, outcome='failed', attempts=(a1, a2))
    store.record(final)
    assert store.record(first) is False
    assert store.record(final) is False
    store.record(snapshot('no-requests', seq=2))
    view = store.query(RESOURCE)
    assert (view.attempt_count, view.error_count, view.usage.request_count) == (2, 2, 3)
    assert view.usage.invocations_without_requests == 1
    assert view.usage.actual_input_tokens == m.CounterSum(known_sum=11, unknown_count=1)
    assert view.usage.actual_output_tokens == m.CounterSum(known_sum=7, unknown_count=1)
    assert view.usage.actual_total_tokens == m.CounterSum(known_sum=0, unknown_count=2)
    changed_error = m.AttemptError(error_id='e1', code='DIFFERENT')
    changed_attempts = [
        a1.model_copy(update={'errors': (changed_error,)}),
        a1.model_copy(update={'errors': ()}),
        a1.model_copy(update={'requests': ()}),
    ]
    for value in (None, 10, 12):
        changed_attempts.append(a1.model_copy(update={
            'requests': (partial.model_copy(update={'actual_input_tokens': value}),),
        }))
    for changed in changed_attempts:
        with fails(m.CONFLICT):
            store.record(replace(final, revision=2, attempts=(changed, a2)))
    with fails(m.CONFLICT):
        store.record(replace(final, revision=2, artifact_refs=()))
    with fails(m.CONFLICT):
        store.record(replace(final, revision=2, attempts=(a2,)))
    with pytest.raises(ValidationError):
        replace(final, attempts=(a1, a2.model_copy(update={'errors': (error,)})))
    with pytest.raises(ValidationError):
        replace(final, attempts=(a1, a2.model_copy(update={'requests': (partial,)})))


@pytest.mark.parametrize('before,after', [
    ('succeeded', 'started'), ('succeeded', 'failed'), ('failed', 'succeeded'),
    ('cancelled', 'unknown'), ('denied', 'loaded'),
    ('started', 'loaded'), ('loaded', 'unknown'),
])
def test_invocation_and_attempt_outcomes_cannot_regress(db, before, after):
    store = m.SequenceMonitoringStore(db)
    attempt = m.AttemptFact(attempt_id='a', outcome=before)
    first = snapshot(outcome=before, attempts=(attempt,))
    store.record(first)
    persisted = raw(db)
    for changed in (
        replace(first, revision=1, outcome=after),
        replace(first, revision=1, attempts=(attempt.model_copy(update={'outcome': after}),)),
    ):
        with fails(m.CONFLICT):
            store.record(changed)
    assert raw(db) == persisted


def test_outcomes_progress_and_terminal_usage_can_become_known(db):
    store = m.SequenceMonitoringStore(db)
    request = m.RequestUsage(provider='p', request_id='r')
    for revision, outcome in enumerate(('unknown', 'loaded', 'started', 'succeeded')):
        current = snapshot(
            revision=revision, outcome=outcome,
            attempts=(m.AttemptFact(attempt_id='a', outcome=outcome, requests=(request,)),),
        )
        assert store.record(current) is True
    actual = request.model_copy(update={'actual_total_tokens': 5})
    enriched = replace(current, revision=4, attempts=(
        m.AttemptFact(attempt_id='a', outcome='succeeded', requests=(actual,)),
    ))
    assert store.record(enriched) is True
    assert store.record(current) is False
    usage = store.query(RESOURCE).usage
    assert usage.actual_total_tokens == m.CounterSum(known_sum=5, unknown_count=0)
    assert usage.actual_input_tokens == m.CounterSum(known_sum=None, unknown_count=1)
    assert usage.actual_output_tokens == m.CounterSum(known_sum=None, unknown_count=1)


def test_physical_request_conflicts_are_scoped_and_checked_before_pruning(db):
    store = m.SequenceMonitoringStore(db)
    usage = m.RequestUsage(provider='provider', request_id='physical', actual_input_tokens=9)
    attempt = m.AttemptFact(attempt_id='a', outcome='succeeded', requests=(usage,))
    owner = snapshot(attempts=(attempt,))
    store.record(owner)
    other = m.Resource(kind='tool_group', id='other')
    shared = snapshot('second-owner', resource=other, execution_harness='workbench', attempts=(attempt,))
    before = raw(db)
    with fails(m.CONFLICT):
        store.record(shared)
    assert raw(db) == before
    for n in range(2, 31):
        store.record(snapshot(f'inv-{n}', seq=n))
    before = raw(db)
    # This candidate would evict the owner, but may not transfer its request.
    with fails(m.CONFLICT):
        store.record(snapshot('would-transfer', seq=31, attempts=(attempt,)))
    assert raw(db) == before
    assert store.record(owner) is False
    store.record(snapshot('clean-31', seq=31))
    assert store.query(RESOURCE).usage.request_count == 0
    with fails(m.RETIRED):
        store.record(owner)
    # Scope qualification, not forever dedup: after expiry these labels alone
    # cannot recover the previous ownership. Trusted host provenance is required.
    assert store.record(shared) is True
    assert store.query(other).usage.request_count == 1


def test_pruned_active_completion_is_partial_telemetry_not_business_termination(db):
    # An unrelated fixture, not an assumed runtime/business schema.
    db.connection.execute('CREATE TABLE business_fixture (id INTEGER PRIMARY KEY, state TEXT NOT NULL)')
    db.connection.execute('INSERT INTO business_fixture VALUES (1, ?)', ('running',))
    first = snapshot('running-call', seq=1)
    state = direct_record(m._State(), first)
    for n in range(2, 32):
        state = direct_record(state, snapshot(f'active-{n}', seq=n))
    seed_state(db, state)
    store = m.SequenceMonitoringStore(db)
    view = store.query(RESOURCE)
    assert view.invocation_count == 30
    assert all(s.outcome == 'started' for s in view.snapshots)
    assert all(s.invocation_id != first.invocation_id for s in view.snapshots)
    before = raw(db)
    with fails(m.RETIRED):
        store.record(replace(first, revision=1, outcome='succeeded'))
    assert raw(db) == before
    assert db.read_one('SELECT state FROM business_fixture WHERE id=1')['state'] == 'running'
    # The host can finish business execution independently of a lost telemetry slot.
    db.connection.execute('UPDATE business_fixture SET state=? WHERE id=1', ('finished',))
    assert db.read_one('SELECT state FROM business_fixture WHERE id=1')['state'] == 'finished'


def test_transaction_rollback_and_artifact_reference_retention_do_not_touch_artifact(db, tmp_path):
    artifact = tmp_path / 'artifact.bin'
    artifact.write_bytes(b'artifact contents')
    store = m.SequenceMonitoringStore(db)
    for n in range(1, 4):
        store.record(snapshot(f'v{n}', seq=n, version=f'v{n}', vseq=n, artifact_refs=('artifact-1',)))
    candidate = snapshot('v4', seq=4, version='v4', vseq=4)
    before = raw(db)
    db.fail_commit = True
    try:
        with pytest.raises(RuntimeError, match='simulated commit failure'):
            store.record(candidate)
    finally:
        db.fail_commit = False
    assert raw(db) == before
    assert {s.version for s in store.query(RESOURCE).snapshots} == {'v1', 'v2', 'v3'}
    store.record(candidate)
    assert {s.version for s in store.query(RESOURCE).snapshots} == {'v2', 'v3', 'v4'}
    assert str(tmp_path) not in raw(db)
    assert artifact.read_bytes() == b'artifact contents'


@pytest.mark.parametrize('damage', [
    'json', 'hash', 'duplicate', 'tombstone', 'outcome', 'watermark', 'old_schema',
])
def test_corrupt_content_is_exposed_and_never_overwritten(db, damage):
    store = m.SequenceMonitoringStore(db)
    store.record(snapshot())
    payload = json.loads(raw(db))
    if damage == 'duplicate':
        payload['records'].append(payload['records'][0])
    elif damage == 'tombstone':
        payload['records'][0]['snapshot'] = None
    elif damage == 'outcome':
        payload['records'][0]['snapshot']['outcome'] = 'invented'
    elif damage == 'watermark':
        payload['watermarks'][0]['version_retired_through'] = 1
    elif damage == 'old_schema':
        payload['schema_version'] = 1
    damaged = '{' if damage == 'json' else json.dumps(payload, sort_keys=True, separators=(',', ':'))
    digest = '0' * 64 if damage == 'hash' else hashlib.sha256(damaged.encode()).hexdigest()
    db.connection.execute(
        'UPDATE sequence_monitoring_state SET payload_json=?, payload_hash=? WHERE singleton=1',
        (damaged, digest),
    )
    with fails(m.INVALID):
        store.query(RESOURCE)
    with fails(m.INVALID):
        store.record(snapshot('next', seq=2))
    assert raw(db) == damaged


@pytest.mark.parametrize('changes', [
    {'resource': {'kind': 'ability', 'id': 'r'}},
    {'resource': {'kind': 'skill', 'id': '/local/path'}},
    {'version': None}, {'version_first_seen': None},
    {'execution_harness': 'model'}, {'origin_harness': 'native_admin'},
    {'invocation_first_seen': True}, {'invocation_id': 'x' * 129},
    {'revision': 32}, {'outcome': 'best'}, {'attempts': []},
    {'artifact_refs': ('/not-an-opaque-reference',)}, {'prompt': 'not accepted'},
])
def test_snapshot_validation(changes):
    with pytest.raises(ValidationError):
        replace(snapshot(), **changes)


@pytest.mark.parametrize('value', [-1, True, 1.5, 1 << 63])
def test_actual_counters_are_strict_and_bounded(value):
    with pytest.raises(ValidationError):
        m.RequestUsage(provider='p', request_id='r', actual_input_tokens=value)


def test_immutable_models_optional_attempt_and_untrusted_constructed_instance(db):
    s = snapshot(attempts=(m.AttemptFact(outcome='unknown'),))
    with pytest.raises(ValidationError):
        s.resource.id = 'changed'
    with pytest.raises(ValidationError):
        s.outcome = 'succeeded'
    with pytest.raises(ValidationError):
        replace(s, attempts=s.attempts + s.attempts)
    with pytest.raises(ValidationError):
        m.RequestUsage(provider='p', request_id='r', estimated_input_tokens=10)
    with pytest.raises(ValidationError):
        m.AttemptError(error_id='e', code='FAIL', message='not accepted')
    with pytest.raises(ValidationError):
        m.AttemptFact(outcome='failed', errors=tuple(
            m.AttemptError(error_id=f'e-{n}', code='FAIL') for n in range(9)
        ))
    with pytest.raises(ValidationError):
        m.SequenceMonitoringStore(db).record(s.model_copy(update={'invocation_first_seen': True}))
    with pytest.raises(ValidationError):
        m.SequenceMonitoringStore(db).query(RESOURCE, execution_harness='model')
    assert db.read_one(ROW_SQL) is None


def test_resource_registration_cap_is_stable_without_a_call_lifetime_cap(db, monkeypatch):
    monkeypatch.setattr(m, 'MAX_RESOURCES', 2)
    store = m.SequenceMonitoringStore(db)
    store.record(snapshot())
    other = m.Resource(kind='skill', id='resource-2')
    third = m.Resource(kind='skill', id='resource-3')
    store.record(snapshot('resource-2-call', resource=other))
    before = raw(db)
    with fails(m.CAPACITY):
        store.record(snapshot('resource-3-call', resource=third))
    assert raw(db) == before
    assert store.record(snapshot()) is False
    assert store.record(snapshot('next-call', seq=2)) is True
    state = m._load(db.read_one(ROW_SQL))
    assert len(state.watermarks) == 2
    assert store.query(RESOURCE).invocation_count == 2
    assert store.query(other).invocation_count == 1
    assert store.query(third).invocation_count == 0


def test_serial_stream_exceeds_former_lifetime_caps_with_bounded_direct_fixtures(db):
    # 4,108 calls, 1,027 versions and 12,324 distinct provider request IDs.
    # Only the final bounded state is seeded into SQLite; the production record
    # path then checks replay, rollover, persisted marks and old-record rejection.
    state = m._State()
    for n in range(1, 4109):
        state = direct_record(state, stream_snapshot(n))
        assert len(state.watermarks) == 1
        assert len(state.records) <= 12
    assert {r.snapshot.invocation_id for r in state.records} == {
        f'call-{n}' for n in range(4097, 4109)
    }
    assert {r.snapshot.version for r in state.records} == {'v1025', 'v1026', 'v1027'}
    assert sum(len(m._requests(r.snapshot)) for r in state.records) == 36
    assert state.watermarks[0].invocation_retired_through == 4096
    assert state.watermarks[0].version_retired_through == 1024
    assert len(m._dump(state).encode('utf-8')) < 64 * 1024
    seed_state(db, state)
    store = m.SequenceMonitoringStore(db)
    assert store.record(stream_snapshot(4108)) is False
    assert store.record(stream_snapshot(4109)) is True
    assert store.record(stream_snapshot(4109)) is False
    persisted = m._load(db.read_one(ROW_SQL))
    assert len(persisted.watermarks) == 1
    assert len(persisted.records) == 9
    assert persisted.watermarks[0].invocation_retired_through == 4100
    assert persisted.watermarks[0].version_retired_through == 1025
    before = raw(db)
    for old in (stream_snapshot(1), snapshot('renamed-old', seq=1, version=None)):
        with fails(m.RETIRED):
            store.record(old)
    assert raw(db) == before
    usage = store.query(RESOURCE).usage
    assert usage.request_count == 27
    assert usage.actual_total_tokens == m.CounterSum(known_sum=None, unknown_count=27)


def test_record_byte_bound_is_checked_before_storage(db, monkeypatch):
    monkeypatch.setattr(m, 'MAX_RECORD_BYTES', 128)
    with fails(m.CAPACITY):
        m.SequenceMonitoringStore(db).record(snapshot())
    assert db.read_one(ROW_SQL) is None
