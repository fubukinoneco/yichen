from __future__ import annotations

import json
import sqlite3
from collections.abc import Iterator
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from pathlib import Path
from threading import Barrier

import pytest

from core.beichen_hub.caller_access_schema import SEQUENCE_CALLER_ACCESS_SCHEMA_SQL
from core.beichen_hub.contracts import canonical_json_hash
from core.beichen_hub.errors import HUB_STATE_DATABASE_FAILED, HubRuntimeError
from core.beichen_hub.sequence_protocol.caller_access import (
    REVISION_CONFLICT,
    SEQUENCE_CALLER_ACCESS_SCHEMA_SQL as PUBLIC_SCHEMA_SQL,
    CallerAccessFlags,
    CallerAccessTarget,
    SequenceCallerAccessStore,
)
from core.beichen_hub.state_store.config import RuntimeStateConfig
from core.beichen_hub.state_store.database import create_runtime_state_database
from core.beichen_hub.state_store.schema import (
    RUNTIME_STATE_MIGRATIONS,
    RUNTIME_STATE_SCHEMA,
    RUNTIME_STATE_SCHEMA_VERSION,
    validate_runtime_state_schema,
)
from core.beichen_hub.xingshi_graph.sqlite_database import SQLiteDatabase
from tests.beichen_hub.runtime_state_fixtures import legacy_runtime_database


ACCESS_TABLES = (
    'sequence_caller_access_state',
    'sequence_caller_access_operations',
)
ON = CallerAccessFlags(beichen=True, workbench=True)
OFF = CallerAccessFlags(beichen=False, workbench=False)
PARTIAL = CallerAccessFlags(beichen=False, workbench=True)
TARGET = CallerAccessTarget(kind='skill', id='opaque/Schema Target ')


def _config(path: Path) -> RuntimeStateConfig:
    return RuntimeStateConfig(
        data_directory=str(path.parent),
        database=path.name,
        busy_timeout_ms=10_000,
    )


@contextmanager
def _runtime(path: Path) -> Iterator[SQLiteDatabase]:
    database = create_runtime_state_database(_config(path))
    try:
        database.start()
        yield database
    finally:
        database.stop()


def _store(database: SQLiteDatabase) -> SequenceCallerAccessStore:
    # Persistence-only callbacks, not live permission or registration wiring.
    return SequenceCallerAccessStore(
        database,
        resolve_defaults=lambda target: ON if target == TARGET else None,
    )


def _edit(store, *, operation_id='edit', flags=OFF, expected_revision=0):
    return store.set_flags(
        operation_id=operation_id,
        actor_id='schema-test-actor',
        caller='native_admin',
        target=TARGET,
        flags=flags,
        expected_revision=expected_revision,
        authorize=lambda *_: True,
    )


def _version(database):
    row = database.read_one(
        'SELECT value FROM schema_meta WHERE key = ?', ('schema_version',),
    )
    assert row is not None
    return row['value']


def _assert_settings(database):
    for pragma, expected in (
        ('journal_mode', 'wal'),
        ('synchronous', 2),
        ('foreign_keys', 1),
        ('busy_timeout', 10_000),
    ):
        assert database.read_one(f'PRAGMA {pragma}')[0] == expected


def _quote_identifier(name):
    return '"' + name.replace('"', '""') + '"'


def _values(rows):
    return tuple(sorted((tuple(row) for row in rows), key=repr))


def _table_names(connection):
    return [
        row[0] for row in connection.execute(
            "SELECT name FROM sqlite_master WHERE type = 'table' "
            "AND name NOT LIKE 'sqlite_%' ORDER BY name"
        )
    ]


def _snapshot_original_columns(connection):
    snapshot = {}
    for table in _table_names(connection):
        columns = [
            row[1] for row in connection.execute(
                f'PRAGMA table_xinfo({_quote_identifier(table)})'
            )
        ]
        columns_sql = ', '.join(_quote_identifier(column) for column in columns)
        sql = f'SELECT {columns_sql} FROM {_quote_identifier(table)}'
        if table == 'schema_meta':
            # This is the sole migration counter and the sole expected change.
            sql += " WHERE key <> 'schema_version'"
        snapshot[table] = (sql, _values(connection.execute(sql)))
    return snapshot


def _assert_preserved(database, snapshot):
    for table, (sql, expected) in snapshot.items():
        assert _values(database.read_all(sql)) == expected, table


def _access_rows(database):
    return tuple(
        _values(database.read_all(f'SELECT * FROM {_quote_identifier(table)}'))
        for table in ACCESS_TABLES
    )


def _seed_opaque_legacy_probe(connection, *, version):
    # SQL-valid preservation probes only. The directory-domain payload/result
    # contracts were not supplied; these must not be represented as domain-valid
    # directory business fixtures.
    connection.execute(
        'INSERT INTO schema_meta(key, value) VALUES (?, ?)',
        ('retained_setting', '  {"beichen": false, "workbench": true}  '),
    )
    connection.execute(
        'CREATE TABLE retained_business_probe ('
        'probe_id TEXT PRIMARY KEY, value TEXT NOT NULL, payload BLOB NOT NULL)'
    )
    connection.executemany(
        'INSERT INTO retained_business_probe VALUES (?, ?, ?)',
        [
            ('opaque/Keep ', '  Keep Case / 雪  ', bytes((0, 1, 254, 255))),
            ('second', 'unchanged', bytes((0,))),
        ],
    )
    # Directory tables first exist at version 28, not in a genuine v22 fixture.
    if version >= 28:
        payload = {
            'revision': 7,
            'opaque_probe': [' Keep/Case ', False, {'n': 5}],
        }
        connection.execute(
            'INSERT INTO capability_directory_state '
            '(singleton, revision, payload_json, payload_hash) VALUES (1, ?, ?, ?)',
            (7, json.dumps(payload, ensure_ascii=False, sort_keys=True, indent=2),
             canonical_json_hash(payload)),
        )
        connection.execute(
            'INSERT INTO capability_directory_operations '
            '(operation_id, run_id, fingerprint, result_json, committed_at) '
            'VALUES (?, ?, ?, ?, ?)',
            ('legacy-operation', 'legacy-origin-run',
             canonical_json_hash({'opaque_probe': 'original request'}),
             json.dumps({'revision': 7, 'opaque_probe': 'original result'}),
             '2025-01-02T03:04:05Z'),
        )


def test_schema_sql_keeps_compatibility_export():
    assert RUNTIME_STATE_SCHEMA_VERSION == 31
    assert PUBLIC_SCHEMA_SQL is SEQUENCE_CALLER_ACCESS_SCHEMA_SQL
    assert RUNTIME_STATE_MIGRATIONS[30] is SEQUENCE_CALLER_ACCESS_SCHEMA_SQL
    assert RUNTIME_STATE_SCHEMA.endswith(SEQUENCE_CALLER_ACCESS_SCHEMA_SQL)


def test_fresh_runtime_31_contains_valid_caller_access_tables(tmp_path):
    with _runtime(tmp_path / 'fresh.sqlite3') as database:
        assert _version(database) == '31'
        assert _access_rows(database) == ((), ())
        _assert_settings(database)
        with database.transaction() as connection:
            validate_runtime_state_schema(connection)
        store = _store(database)
        assert store.inspect(TARGET).revision == 0
        assert store.inspect(TARGET).flags == ON
        result = _edit(store)
        assert result['revision'] == 1
        assert result['changed'] is True
        assert store.inspect(TARGET).flags == OFF


@pytest.mark.parametrize('version', range(22, 31))
def test_legacy_fixture_does_not_preinstall_new_tables(tmp_path, version):
    with legacy_runtime_database(
        tmp_path / 'legacy.sqlite3', version=version,
    ) as connection:
        names = set(_table_names(connection))
        assert names.isdisjoint(ACCESS_TABLES)
        assert ('capability_directory_state' in names) == (version >= 28)
        assert ('capability_directory_operations' in names) == (version >= 28)
        assert ('onebot_private_reply_receipts' in names) == (version >= 30)


@pytest.mark.parametrize('version', (22, 30))
def test_legacy_upgrade_preserves_opaque_sql_rows_and_settings(tmp_path, version):
    path = tmp_path / 'legacy.sqlite3'
    with legacy_runtime_database(path, version=version) as connection:
        _seed_opaque_legacy_probe(connection, version=version)
        before = _snapshot_original_columns(connection)
    with _runtime(path) as database:
        assert database.path == path.resolve()
        assert _version(database) == '31'
        assert _access_rows(database) == ((), ())
        _assert_settings(database)
        _assert_preserved(database, before)
        result = _edit(_store(database), operation_id='after-migration')
    with _runtime(path) as database:
        assert _version(database) == '31'
        _assert_preserved(database, before)
        inspection = _store(database).inspect(TARGET)
        assert inspection.revision == 1
        assert inspection.flags == OFF
        assert _edit(_store(database), operation_id='after-migration') == result


@pytest.mark.parametrize('table', ACCESS_TABLES)
def test_current_version_malformed_table_is_rejected_not_recreated(tmp_path, table):
    path = tmp_path / 'malformed.sqlite3'
    with _runtime(path) as database:
        _edit(_store(database), operation_id='before-corruption')
    with closing(sqlite3.connect(path)) as connection, connection:
        connection.execute(f'DROP TABLE {_quote_identifier(table)}')
        connection.execute(
            f'CREATE TABLE {_quote_identifier(table)} (legacy_marker TEXT NOT NULL)'
        )
        connection.execute(
            f'INSERT INTO {_quote_identifier(table)} VALUES (?)',
            ('keep-malformed-row',),
        )
        before = _snapshot_original_columns(connection)
        before_sql = connection.execute(
            'SELECT sql FROM sqlite_master WHERE name = ?', (table,),
        ).fetchone()[0]
    database = create_runtime_state_database(_config(path))
    try:
        with pytest.raises(HubRuntimeError) as caught:
            database.start()
        assert caught.value.code == HUB_STATE_DATABASE_FAILED
        assert isinstance(caught.value.__cause__, ValueError)
        assert table in str(caught.value.__cause__)
        assert not database.started
    finally:
        database.stop()
    with closing(sqlite3.connect(path)) as connection:
        assert _snapshot_original_columns(connection) == before
        assert connection.execute(
            'SELECT sql FROM sqlite_master WHERE name = ?', (table,),
        ).fetchone()[0] == before_sql
        assert connection.execute(
            'SELECT value FROM schema_meta WHERE key = ?', ('schema_version',),
        ).fetchone()[0] == '31'


def test_two_connections_revision_zero_edits_commit_exactly_once(tmp_path):
    path = tmp_path / 'concurrent.sqlite3'
    with _runtime(path) as first, _runtime(path) as second:
        with first.transaction() as first_connection:
            pass
        with second.transaction() as second_connection:
            assert first_connection is not second_connection
        assert _store(first).inspect(TARGET).revision == 0
        assert _store(second).inspect(TARGET).revision == 0
        gate = Barrier(2)

        def attempt(database, operation_id, flags):
            # Synchronize requests before entering either serialized transaction.
            gate.wait(timeout=10)
            try:
                return operation_id, _edit(
                    _store(database), operation_id=operation_id, flags=flags,
                    expected_revision=0,
                ), None
            except HubRuntimeError as exc:
                return operation_id, None, exc.code

        requests = ((first, 'left', OFF), (second, 'right', PARTIAL))
        with ThreadPoolExecutor(max_workers=2) as executor:
            futures = [executor.submit(attempt, *request) for request in requests]
            outcomes = [future.result(timeout=30) for future in futures]
        committed = [item for item in outcomes if item[1] is not None]
        failed = [item for item in outcomes if item[2] is not None]
        assert len(committed) == 1
        assert len(failed) == 1
        assert failed[0][2] == REVISION_CONFLICT
        winner, result, _ = committed[0]
        assert result is not None
        winning_flags = next(
            flags for _, operation_id, flags in requests if operation_id == winner
        )
        assert result['revision'] == 1
        assert result['changed'] is True
        receipts = first.read_all(
            'SELECT operation_id, result_json FROM sequence_caller_access_operations'
        )
        assert len(receipts) == 1
        assert receipts[0]['operation_id'] == winner
        assert json.loads(receipts[0]['result_json']) == result
        state = first.read_one('SELECT * FROM sequence_caller_access_state')
        assert state is not None
        payload = json.loads(state['payload_json'])
        assert state['revision'] == payload['revision'] == 1
        assert state['payload_hash'] == canonical_json_hash(payload)
        assert _store(second).inspect(TARGET).flags == winning_flags
        saved = _access_rows(first)
        assert _access_rows(second) == saved
    with _runtime(path) as database:
        assert _access_rows(database) == saved
        inspection = _store(database).inspect(TARGET)
        assert inspection.revision == 1
        assert inspection.flags == winning_flags


@pytest.mark.parametrize('table', ACCESS_TABLES)
@pytest.mark.parametrize('with_state', (False, True))
def test_state_and_receipt_roll_back_together_and_keep_old_flags(
    tmp_path, table, with_state,
):
    path = tmp_path / 'atomic.sqlite3'
    with _runtime(path) as database:
        store = _store(database)
        previous = _edit(store, operation_id='initial') if with_state else None
        old_revision = 1 if with_state else 0
        old_flags = OFF if with_state else ON
        before = _access_rows(database)
        with database.transaction() as connection:
            connection.execute(
                f'CREATE TRIGGER fail_caller_access_test_write '
                f'BEFORE INSERT ON {_quote_identifier(table)} '
                "BEGIN SELECT RAISE(ABORT, 'caller-access test abort'); END;"
            )
        with pytest.raises(sqlite3.IntegrityError, match='caller-access test abort'):
            _edit(
                store, operation_id='rejected',
                flags=ON if with_state else OFF,
                expected_revision=old_revision,
            )
        assert _access_rows(database) == before
        assert store.inspect(TARGET).revision == old_revision
        assert store.inspect(TARGET).flags == old_flags
        with database.transaction() as connection:
            connection.execute('DROP TRIGGER fail_caller_access_test_write')
    with _runtime(path) as database:
        assert _access_rows(database) == before
        inspection = _store(database).inspect(TARGET)
        assert inspection.revision == old_revision
        assert inspection.flags == old_flags
        if previous is not None:
            assert _edit(_store(database), operation_id='initial') == previous
            assert _access_rows(database) == before
