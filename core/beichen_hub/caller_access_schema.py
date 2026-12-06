"""Sequence caller-access persistence DDL without protocol imports."""

SEQUENCE_CALLER_ACCESS_SCHEMA_SQL = '''
CREATE TABLE IF NOT EXISTS sequence_caller_access_state (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    revision INTEGER NOT NULL CHECK (
        typeof(revision) = 'integer' AND revision BETWEEN 0 AND 9223372036854775807),
    payload_json TEXT NOT NULL,
    payload_hash TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sequence_caller_access_operations (
    operation_id TEXT PRIMARY KEY NOT NULL,
    actor_id TEXT NOT NULL,
    caller TEXT NOT NULL CHECK (caller IN ('beichen', 'workbench', 'native_admin')),
    fingerprint TEXT NOT NULL,
    result_json TEXT NOT NULL
);
'''
