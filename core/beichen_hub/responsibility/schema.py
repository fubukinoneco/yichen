from __future__ import annotations


RESPONSIBILITY_SCHEMA_SQL = """
CREATE TABLE IF NOT EXISTS responsibilities (
    responsibility_id TEXT PRIMARY KEY,
    status TEXT NOT NULL,
    revision INTEGER NOT NULL,
    goal_id TEXT NOT NULL,
    goal_revision INTEGER NOT NULL,
    checkpoint_sequence INTEGER NOT NULL,
    active_wait_id TEXT,
    active_run_id TEXT,
    budget_account_id TEXT NOT NULL UNIQUE,
    parent_responsibility_id TEXT,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_responsibilities_state
ON responsibilities(status, updated_at, responsibility_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_responsibilities_active_run
ON responsibilities(active_run_id) WHERE active_run_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS responsibility_revisions (
    responsibility_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    operation TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(responsibility_id, revision)
);

CREATE TABLE IF NOT EXISTS responsibility_goals (
    responsibility_id TEXT NOT NULL,
    goal_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(responsibility_id, revision),
    UNIQUE(goal_id, revision)
);

CREATE TABLE IF NOT EXISTS responsibility_checkpoints (
    checkpoint_id TEXT PRIMARY KEY,
    responsibility_id TEXT NOT NULL,
    sequence INTEGER NOT NULL,
    run_id TEXT,
    progress_signature TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE(responsibility_id, sequence)
);
CREATE INDEX IF NOT EXISTS idx_responsibility_checkpoints_run
ON responsibility_checkpoints(run_id, created_at);

CREATE TABLE IF NOT EXISTS responsibility_commands (
    command_id TEXT PRIMARY KEY,
    producer_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    command_hash TEXT NOT NULL,
    operation TEXT NOT NULL,
    receipt_codec TEXT NOT NULL,
    receipt_payload BLOB NOT NULL,
    receipt_sha256 TEXT NOT NULL,
    receipt_bytes INTEGER NOT NULL,
    committed_at TEXT NOT NULL,
    UNIQUE(producer_id, idempotency_key)
);

CREATE TABLE IF NOT EXISTS responsibility_conflicts (
    conflict_id TEXT PRIMARY KEY,
    producer_id TEXT NOT NULL,
    idempotency_key TEXT NOT NULL,
    original_command_id TEXT NOT NULL,
    original_hash TEXT NOT NULL,
    attempted_hash TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    observed_at TEXT NOT NULL,
    UNIQUE(producer_id, idempotency_key, attempted_hash)
);

CREATE TABLE IF NOT EXISTS responsibility_waits (
    wait_id TEXT PRIMARY KEY,
    responsibility_id TEXT NOT NULL,
    responsibility_revision INTEGER NOT NULL,
    kind TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_responsibility_waits_owner
ON responsibility_waits(responsibility_id, created_at);

CREATE TABLE IF NOT EXISTS responsibility_wait_closures (
    wait_id TEXT PRIMARY KEY,
    responsibility_id TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    closed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS responsibility_run_links (
    run_id TEXT PRIMARY KEY,
    responsibility_id TEXT NOT NULL,
    grant_id TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    linked_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_responsibility_run_links_owner
ON responsibility_run_links(responsibility_id, linked_at);

CREATE TABLE IF NOT EXISTS responsibility_run_closures (
    run_id TEXT PRIMARY KEY,
    responsibility_id TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    closed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS responsibility_budget_accounts (
    account_id TEXT PRIMARY KEY,
    owner_kind TEXT NOT NULL,
    owner_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(owner_kind, owner_id)
);

CREATE TABLE IF NOT EXISTS responsibility_budget_grants (
    grant_id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    renewal_id TEXT,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_responsibility_budget_grants_run
ON responsibility_budget_grants(run_id, created_at);

CREATE TABLE IF NOT EXISTS responsibility_budget_reservations (
    reservation_id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL,
    grant_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    operation_fingerprint TEXT NOT NULL,
    status TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(account_id, operation_fingerprint)
);
CREATE INDEX IF NOT EXISTS idx_responsibility_budget_reservation_state
ON responsibility_budget_reservations(status, updated_at);

CREATE TABLE IF NOT EXISTS responsibility_budget_ledger (
    entry_id INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    reservation_id TEXT,
    entry_kind TEXT NOT NULL,
    dimension TEXT NOT NULL,
    amount INTEGER NOT NULL,
    command_id TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_responsibility_budget_ledger_account
ON responsibility_budget_ledger(account_id, entry_id);

CREATE TABLE IF NOT EXISTS responsibility_budget_renewals (
    renewal_id TEXT PRIMARY KEY,
    account_id TEXT NOT NULL,
    run_id TEXT NOT NULL,
    outcome TEXT NOT NULL,
    request_codec TEXT NOT NULL,
    request_payload BLOB NOT NULL,
    request_sha256 TEXT NOT NULL,
    request_bytes INTEGER NOT NULL,
    decision_codec TEXT NOT NULL,
    decision_payload BLOB NOT NULL,
    decision_sha256 TEXT NOT NULL,
    decision_bytes INTEGER NOT NULL,
    decided_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS responsibility_budget_adoptions (
    adoption_id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL UNIQUE,
    source_account_id TEXT NOT NULL UNIQUE,
    responsibility_id TEXT NOT NULL,
    target_account_id TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_responsibility_budget_adoptions_target
ON responsibility_budget_adoptions(target_account_id, created_at);

CREATE TABLE IF NOT EXISTS responsibility_migration_candidates (
    candidate_id TEXT PRIMARY KEY,
    source_owner TEXT NOT NULL,
    source_id TEXT NOT NULL,
    status TEXT NOT NULL,
    payload_codec TEXT NOT NULL,
    payload BLOB NOT NULL,
    payload_sha256 TEXT NOT NULL,
    payload_bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(source_owner, source_id)
);
CREATE INDEX IF NOT EXISTS idx_responsibility_candidates_status
ON responsibility_migration_candidates(status, updated_at, candidate_id);
"""


RESPONSIBILITY_PROGRESS_FACTS_SCHEMA_SQL = """
CREATE TABLE IF NOT EXISTS responsibility_progress_baselines (
    responsibility_id TEXT PRIMARY KEY,
    checkpoint_id TEXT NOT NULL,
    progress_signature TEXT NOT NULL,
    migrated_from_schema INTEGER NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS responsibility_progress_facts (
    responsibility_id TEXT NOT NULL,
    goal_revision INTEGER NOT NULL,
    fact_hash TEXT NOT NULL,
    fact_kind TEXT NOT NULL,
    fact_payload TEXT NOT NULL,
    first_checkpoint_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY(responsibility_id, goal_revision, fact_hash)
);
CREATE INDEX IF NOT EXISTS idx_responsibility_progress_facts_checkpoint
ON responsibility_progress_facts(first_checkpoint_id, created_at);
"""


RESPONSIBILITY_PROGRESS_BASELINE_MANIFEST_SCHEMA_SQL = """
CREATE TABLE IF NOT EXISTS responsibility_progress_baseline_manifests (
    responsibility_id TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    fact_count INTEGER,
    facts_sha256 TEXT,
    hydrated_at TEXT,
    failure_code TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS responsibility_progress_baseline_facts (
    responsibility_id TEXT NOT NULL,
    fact_hash TEXT NOT NULL,
    fact_kind TEXT NOT NULL,
    fact_payload TEXT NOT NULL,
    PRIMARY KEY(responsibility_id, fact_hash)
);
"""


RESPONSIBILITY_SCHEMA_SQL += RESPONSIBILITY_PROGRESS_FACTS_SCHEMA_SQL
RESPONSIBILITY_SCHEMA_SQL += RESPONSIBILITY_PROGRESS_BASELINE_MANIFEST_SCHEMA_SQL


RESPONSIBILITY_MIGRATION_FROM_V5 = RESPONSIBILITY_SCHEMA_SQL
RESPONSIBILITY_MIGRATION_FROM_V6 = RESPONSIBILITY_PROGRESS_FACTS_SCHEMA_SQL + """
INSERT OR IGNORE INTO responsibility_progress_baselines(
    responsibility_id, checkpoint_id, progress_signature,
    migrated_from_schema, created_at
)
SELECT checkpoint.responsibility_id,
       checkpoint.checkpoint_id,
       checkpoint.progress_signature,
       6,
       checkpoint.created_at
FROM responsibility_checkpoints AS checkpoint
JOIN (
    SELECT responsibility_id, MAX(sequence) AS latest_sequence
    FROM responsibility_checkpoints
    GROUP BY responsibility_id
) AS latest
  ON latest.responsibility_id = checkpoint.responsibility_id
 AND latest.latest_sequence = checkpoint.sequence;
"""
RESPONSIBILITY_MIGRATION_FROM_V7 = (
    RESPONSIBILITY_PROGRESS_BASELINE_MANIFEST_SCHEMA_SQL
    + """
INSERT OR IGNORE INTO responsibility_progress_baseline_manifests(
    responsibility_id, state, fact_count, facts_sha256,
    hydrated_at, failure_code, updated_at
)
SELECT responsibility_id, 'pending', NULL, NULL, NULL, NULL, created_at
FROM responsibility_progress_baselines;
"""
)
