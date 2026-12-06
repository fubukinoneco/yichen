"""Verify the real V29 owner upgrade rolls back completely on its second step."""

import hashlib
import sqlite3
from contextlib import closing

import pytest

from core.beichen_hub.errors import HUB_STATE_DATABASE_FAILED, HubRuntimeError
from core.beichen_hub.state_store.config import RuntimeStateConfig
from core.beichen_hub.state_store.database import create_runtime_state_database
from tests.beichen_hub.runtime_state_fixtures import legacy_runtime_database


_VERSION = "SELECT value FROM schema_meta WHERE key = 'schema_version'"
_EVENT = "SELECT * FROM connector_ingress_spool WHERE spool_id = 'retained-v29'"
_SETTING = "SELECT value FROM schema_meta WHERE key = 'legacy-setting'"
_STEPS = "SELECT old_version, new_version FROM upgrade_steps ORDER BY rowid"
_GUARD = """
CREATE TRIGGER reject_v31_fixture BEFORE UPDATE OF value ON schema_meta
WHEN OLD.key = 'schema_version' AND OLD.value = '30' AND NEW.value = '31'
BEGIN
    SELECT RAISE(ABORT, 'fixture rejects v31 version stamp');
END;
"""
_ADDITIONS = {
    "onebot_private_reply_receipts",
    "sequence_caller_access_state",
    "sequence_caller_access_operations",
}


def _schema(connection):
    return [tuple(row) for row in connection.execute(
        "SELECT type, name, tbl_name, sql FROM sqlite_master "
        "WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name"
    )]


def test_v29_second_step_failure_rolls_back_both_migrations_and_allows_clean_retry(tmp_path):
    path = tmp_path / "runtime_state.sqlite3"
    config = RuntimeStateConfig(data_directory=str(tmp_path), database=path.name)
    payload = '{"legacy": true}'
    setting = '  {"retained": true}  '
    at = "2026-01-02T03:04:05Z"
    with legacy_runtime_database(path, version=29) as legacy:
        legacy.execute("CREATE TABLE upgrade_steps (old_version TEXT NOT NULL, new_version TEXT NOT NULL)")
        legacy.execute(
            """CREATE TRIGGER record_upgrade_steps AFTER UPDATE OF value ON schema_meta
            WHEN OLD.key = 'schema_version'
            BEGIN
                INSERT INTO upgrade_steps VALUES (OLD.value, NEW.value);
            END"""
        )
        legacy.execute(_GUARD)
        legacy.execute(
            "INSERT INTO schema_meta(key, value) VALUES (?, ?)",
            ("legacy-setting", setting),
        )
        legacy.execute(
            """INSERT INTO connector_ingress_spool (
                spool_id, stable_event_id, connector_instance_id, config_revision, raw_payload_json,
                raw_payload_sha256, status, attempt_count, next_attempt_at, created_at, updated_at, completed_at
            ) VALUES ('retained-v29', 'legacy-event', 'napcat-test', 'legacy-revision', ?, ?,
                      'completed', 2, ?, ?, ?, ?)""",
            (payload, hashlib.sha256(payload.encode()).hexdigest(), at, at, at, at),
        )
        original_event = dict(legacy.execute(_EVENT).fetchone())
        original_schema = _schema(legacy)
        assert legacy.execute(_VERSION).fetchone()[0] == "29"
        assert _ADDITIONS.isdisjoint({row[1] for row in original_schema})
        assert "onebot_quote_origin" not in original_event

    owner = create_runtime_state_database(config)
    try:
        with pytest.raises(HubRuntimeError) as caught:
            owner.start()
        assert caught.value.code == HUB_STATE_DATABASE_FAILED
        assert isinstance(caught.value.__cause__, sqlite3.IntegrityError)
        assert "fixture rejects v31 version stamp" in str(caught.value.__cause__)
        assert not owner.started
    finally:
        owner.stop()

    with closing(sqlite3.connect(path)) as inspected, inspected:
        inspected.row_factory = sqlite3.Row
        assert inspected.execute(_VERSION).fetchone()[0] == "29"
        assert _schema(inspected) == original_schema
        assert not inspected.execute(_STEPS).fetchall()
        assert dict(inspected.execute(_EVENT).fetchone()) == original_event
        assert inspected.execute(_SETTING).fetchone()[0] == setting
        # Remove only the fixture fault after proving the original state survived.
        inspected.execute("DROP TRIGGER reject_v31_fixture")

    for _ in range(2):
        owner = create_runtime_state_database(config)
        try:
            owner.start()
            assert owner.read_one(_VERSION)[0] == "31"
            assert [tuple(row) for row in owner.read_all(_STEPS)] == [("29", "30"), ("30", "31")]
            assert dict(owner.read_one(_EVENT)) == {**original_event, "onebot_quote_origin": None}
            assert owner.read_one(_SETTING)[0] == setting
            for table in sorted(_ADDITIONS):
                assert not owner.read_all(f"SELECT * FROM {table}")
        finally:
            owner.stop()
