EXPERIENCE_JOURNAL_SCHEMA_VERSION = 2
EXPERIENCE_JOURNAL_DATABASE_IDENTITY = "beichen_experience_journal_v1"


EXPERIENCE_JOURNAL_SCHEMA = """
CREATE TABLE IF NOT EXISTS schema_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS journal_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS experience_entries (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    entry_id TEXT NOT NULL UNIQUE,
    producer_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    producer_runtime_generation INTEGER,
    kind TEXT NOT NULL,
    envelope_version TEXT NOT NULL,
    normalization_version TEXT NOT NULL,
    hash_algorithm TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    occurred_at TEXT,
    received_at TEXT,
    journaled_at TEXT NOT NULL,
    integrity_state TEXT NOT NULL,
    provenance TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    UNIQUE(producer_id, idempotency_key)
);
CREATE INDEX IF NOT EXISTS idx_experience_entry_id
ON experience_entries(entry_id);
CREATE INDEX IF NOT EXISTS idx_experience_kind_sequence
ON experience_entries(kind, sequence);

CREATE TABLE IF NOT EXISTS experience_payload_parts (
    sequence INTEGER NOT NULL REFERENCES experience_entries(sequence),
    part_index INTEGER NOT NULL CHECK(part_index >= 0),
    byte_offset INTEGER NOT NULL CHECK(byte_offset >= 0),
    payload BLOB NOT NULL,
    PRIMARY KEY(sequence, part_index),
    UNIQUE(sequence, byte_offset)
);

CREATE TABLE IF NOT EXISTS experience_correlations (
    sequence INTEGER NOT NULL,
    owner_module TEXT NOT NULL,
    reference_kind TEXT NOT NULL,
    reference_id TEXT NOT NULL,
    version_id TEXT NOT NULL DEFAULT '',
    PRIMARY KEY(
        sequence,
        owner_module,
        reference_kind,
        reference_id,
        version_id
    ),
    FOREIGN KEY(sequence) REFERENCES experience_entries(sequence)
);
CREATE INDEX IF NOT EXISTS idx_experience_correlation_lookup
ON experience_correlations(
    owner_module,
    reference_kind,
    reference_id,
    version_id,
    sequence
);

CREATE TABLE IF NOT EXISTS experience_conflict_audits (
    conflict_id TEXT PRIMARY KEY,
    producer_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    original_entry_id TEXT NOT NULL,
    original_content_hash TEXT NOT NULL,
    attempted_content_hash TEXT NOT NULL,
    hash_algorithm TEXT NOT NULL,
    normalization_version TEXT NOT NULL,
    first_observed_at TEXT NOT NULL,
    producer_runtime_generation INTEGER,
    diagnostic_reference_json TEXT,
    UNIQUE(producer_id, idempotency_key, attempted_content_hash),
    FOREIGN KEY(original_entry_id) REFERENCES experience_entries(entry_id)
);
CREATE INDEX IF NOT EXISTS idx_experience_conflict_original
ON experience_conflict_audits(original_entry_id, first_observed_at);
"""


EXPERIENCE_JOURNAL_MIGRATIONS: dict[int, str] = {
    1: """
        CREATE TABLE experience_payload_parts (
            sequence INTEGER NOT NULL REFERENCES experience_entries(sequence),
            part_index INTEGER NOT NULL CHECK(part_index >= 0),
            byte_offset INTEGER NOT NULL CHECK(byte_offset >= 0),
            payload BLOB NOT NULL,
            PRIMARY KEY(sequence, part_index),
            UNIQUE(sequence, byte_offset)
        );
    """,
}

