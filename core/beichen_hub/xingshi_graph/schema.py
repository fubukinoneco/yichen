TRACE_SCHEMA_VERSION = 4

MODEL_RESULT_PENDING_SCHEMA = """
CREATE TABLE IF NOT EXISTS model_result_pending (
    run_id TEXT NOT NULL,
    invocation_id TEXT NOT NULL,
    event_id TEXT NOT NULL,
    terminal_trace_id TEXT NOT NULL REFERENCES trace_records(trace_record_id),
    terminal_sha256 TEXT NOT NULL,
    terminal_bytes INTEGER NOT NULL CHECK(terminal_bytes >= 0),
    snapshot_id TEXT NOT NULL,
    snapshot_sha256 TEXT NOT NULL,
    snapshot_bindings_json TEXT NOT NULL,
    output_trace_id TEXT REFERENCES trace_records(trace_record_id),
    output_sha256 TEXT,
    completed_children_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending', 'completed')),
    state_sha256 TEXT NOT NULL,
    PRIMARY KEY(run_id, invocation_id)
);
"""

TRACE_DIAGNOSTICS_SCHEMA = """
CREATE TABLE IF NOT EXISTS trace_diagnostic_runs (
    run_id TEXT PRIMARY KEY,
    started_row INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS trace_record_gaps (
    row_number INTEGER PRIMARY KEY,
    run_id TEXT NOT NULL,
    category TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_trace_gaps_run_category
ON trace_record_gaps(run_id, category, row_number);
CREATE INDEX IF NOT EXISTS idx_trace_run_category
ON trace_records(run_id, category, row_number);
INSERT OR IGNORE INTO schema_meta(key, value)
VALUES('trace_diagnostic_cursor_key', lower(hex(randomblob(32))));
CREATE TRIGGER IF NOT EXISTS trace_diagnostic_retention_gap
AFTER DELETE ON trace_records
WHEN OLD.run_id IS NOT NULL AND OLD.category IN
    ('tool_call', 'tool_result', 'llm_request', 'llm_event', 'model_output', 'prompt_snapshot')
BEGIN
    INSERT OR IGNORE INTO trace_record_gaps(row_number, run_id, category)
    VALUES(OLD.row_number, OLD.run_id, OLD.category);
END;
"""

AUDIT_ARCHIVE_SCHEMA = """
CREATE TABLE IF NOT EXISTS audit_archive_copies (
    archive_id TEXT PRIMARY KEY,
    owner_person_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    information_id TEXT NOT NULL,
    origin_m01_seq INTEGER NOT NULL CHECK(origin_m01_seq > 0),
    final_hash TEXT NOT NULL,
    journal_content_hash TEXT NOT NULL,
    receipt_json TEXT NOT NULL,
    manifest_json TEXT NOT NULL,
    archive_sha256 TEXT NOT NULL,
    UNIQUE(owner_person_id, workspace_id, information_id, origin_m01_seq)
);
CREATE TABLE IF NOT EXISTS audit_archive_payloads (
    archive_id TEXT NOT NULL REFERENCES audit_archive_copies(archive_id),
    source_kind TEXT NOT NULL CHECK(source_kind IN ('channel', 'final', 'journal_receipt', 'm01')),
    payload BLOB NOT NULL,
    PRIMARY KEY(archive_id, source_kind)
);
CREATE TRIGGER IF NOT EXISTS audit_archive_copy_no_update BEFORE UPDATE ON audit_archive_copies
BEGIN SELECT RAISE(ABORT, 'audit archive copies are immutable'); END;
CREATE TRIGGER IF NOT EXISTS audit_archive_copy_no_delete BEFORE DELETE ON audit_archive_copies
BEGIN SELECT RAISE(ABORT, 'audit archive copies are immutable'); END;
CREATE TRIGGER IF NOT EXISTS audit_archive_payload_no_update BEFORE UPDATE ON audit_archive_payloads
BEGIN SELECT RAISE(ABORT, 'audit archive payloads are immutable'); END;
CREATE TRIGGER IF NOT EXISTS audit_archive_payload_no_delete BEFORE DELETE ON audit_archive_payloads
BEGIN SELECT RAISE(ABORT, 'audit archive payloads are immutable'); END;
"""

TRACE_MIGRATIONS = {
    1: MODEL_RESULT_PENDING_SCHEMA, 2: TRACE_DIAGNOSTICS_SCHEMA, 3: AUDIT_ARCHIVE_SCHEMA,
}


TRACE_SCHEMA = """
CREATE TABLE IF NOT EXISTS schema_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS trace_records (
    row_number INTEGER PRIMARY KEY AUTOINCREMENT,
    trace_record_id TEXT NOT NULL UNIQUE,
    category TEXT NOT NULL,
    name TEXT NOT NULL,
    severity TEXT NOT NULL,
    source_component TEXT NOT NULL,
    run_id TEXT,
    invocation_id TEXT,
    event_id TEXT,
    snapshot_id TEXT,
    tool_call_id TEXT,
    generation INTEGER,
    occurred_at TEXT NOT NULL,
    recorded_at TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_trace_run
ON trace_records(run_id, row_number);
CREATE INDEX IF NOT EXISTS idx_trace_invocation
ON trace_records(invocation_id, row_number);
CREATE INDEX IF NOT EXISTS idx_trace_category
ON trace_records(category, row_number);
CREATE INDEX IF NOT EXISTS idx_trace_event
ON trace_records(event_id, row_number);
CREATE INDEX IF NOT EXISTS idx_trace_snapshot
ON trace_records(snapshot_id);

CREATE TABLE IF NOT EXISTS prompt_snapshots (
    snapshot_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    invocation_id TEXT NOT NULL UNIQUE,
    root_event_id TEXT NOT NULL,
    trigger_event_id TEXT NOT NULL,
    work_mode_id INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    system_prompt_hash TEXT NOT NULL,
    messages_hash TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_prompt_snapshot_run
ON prompt_snapshots(run_id, created_at, snapshot_id);
CREATE INDEX IF NOT EXISTS idx_prompt_snapshot_created
ON prompt_snapshots(created_at, snapshot_id);
""" + MODEL_RESULT_PENDING_SCHEMA + TRACE_DIAGNOSTICS_SCHEMA + AUDIT_ARCHIVE_SCHEMA
