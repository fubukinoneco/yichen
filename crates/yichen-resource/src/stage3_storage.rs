//! Durable Stage 3 test-knowledge-base storage.
//!
//! Stage 3 is deliberately independent from the Stage 1 and Stage 2 index
//! records.  The only shared identity is the resource row owned by the resource
//! manager. Candidate publication copies an immutable snapshot into the test
//! corpus tables; queries never read mutable session rows.

use std::collections::BTreeSet;
use std::fmt;

use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceReviewClosureCommand, ResourceReviewClosureKind, ResourceReviewHeader,
    ResourceReviewPayloadKind, ResourceReviewPublicationClaim, ResourceReviewPublicationReceipt,
    ResourceReviewStage, ResourceReviewState, ResourceStage3ArtifactKind,
    ResourceStage3ArtifactRef, ResourceStage3CandidateManifest, ResourceStage3CandidateState,
    ResourceStage3CorpusReviewPending, ResourceStage3QueryRequest, ResourceStage3QueryResult,
    ResourceStage3ReviewDecision, ResourceStage3ReviewDecisionOutcome,
    ResourceStage3ReviewDecisionRecord, ResourceStage3Session, ResourceStage3SessionState,
    ResourceStage3SourceRef, ResourceStage3TestCorpus,
};

use crate::resource_review::{
    NewResourceReviewUnit, ResourceReviewErrorKind, begin_publication_in_transaction,
    close_resource_review_in_transaction, enqueue_resource_review_in_transaction,
    finish_publication_in_transaction, load_resource_review_header_by_payload_in_transaction,
    mark_resource_review_stale_in_transaction,
};
use crate::stage3::{
    Stage3LexicalDocument, Stage3LexicalIndex, build_stage3_replacement_session_at_generation,
    build_stage3_test_corpus, select_stage3_test_corpus_root_artifact, stage3_lexical_query_tokens,
    stage3_material_source_matches, stage3_test_corpus_id, validate_stage3_new_candidate_materials,
};
use crate::storage::PostgresResourceIdentityStore;

pub const RESOURCE_STAGE3_TEST_KNOWLEDGE_BASE_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage3_sessions (
    session_id text PRIMARY KEY CHECK (length(session_id) BETWEEN 1 AND 128),
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    workspace_id text,
    resource_id bigint NOT NULL REFERENCES yichen_resource.identities(resource_id),
    generation bigint NOT NULL CHECK (generation > 0),
    source_fence_sha256 text NOT NULL CHECK (source_fence_sha256 ~ '^[0-9a-f]{64}$'),
    source_payload jsonb NOT NULL CHECK (jsonb_typeof(source_payload) = 'object'),
    session_payload jsonb NOT NULL CHECK (jsonb_typeof(session_payload) = 'object'),
    state text NOT NULL CHECK (state IN (
        'queued', 'preflight', 'reading', 'cleaning', 'structuring', 'analyzing',
        'validating', 'ready_for_review', 'unsupported', 'failed', 'cancelled', 'stale'
    )),
    operation_ordinal bigint NOT NULL CHECK (operation_ordinal >= 0),
    revision bigint NOT NULL CHECK (revision > 0),
    idempotency_key text NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 128),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    UNIQUE (owner_id, idempotency_key),
    UNIQUE (owner_id, resource_id, generation)
);

CREATE INDEX IF NOT EXISTS resource_stage3_sessions_owner_resource
ON yichen_resource.resource_stage3_sessions(owner_id, resource_id, generation DESC);

CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage3_artifacts (
    artifact_id text PRIMARY KEY CHECK (length(artifact_id) BETWEEN 1 AND 128),
    session_id text NOT NULL
        REFERENCES yichen_resource.resource_stage3_sessions(session_id) ON DELETE CASCADE,
    generation bigint NOT NULL CHECK (generation > 0),
    artifact_kind text NOT NULL CHECK (length(artifact_kind) BETWEEN 1 AND 64),
    content_sha256 text NOT NULL CHECK (content_sha256 ~ '^[0-9a-f]{64}$'),
    managed_ref text NOT NULL CHECK (length(managed_ref) BETWEEN 1 AND 128),
    artifact_payload jsonb NOT NULL CHECK (jsonb_typeof(artifact_payload) = 'object'),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    UNIQUE (session_id, artifact_id)
);

CREATE INDEX IF NOT EXISTS resource_stage3_artifacts_session_kind
ON yichen_resource.resource_stage3_artifacts(session_id, artifact_kind, artifact_id);

CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage3_nodes (
    session_id text NOT NULL
        REFERENCES yichen_resource.resource_stage3_sessions(session_id) ON DELETE CASCADE,
    node_id text NOT NULL CHECK (length(node_id) BETWEEN 1 AND 128),
    parent_node_id text,
    node_kind text NOT NULL CHECK (length(node_kind) BETWEEN 1 AND 64),
    ordinal bigint NOT NULL CHECK (ordinal >= 0),
    body_artifact_id text NOT NULL,
    body_sha256 text NOT NULL CHECK (body_sha256 ~ '^[0-9a-f]{64}$'),
    analysis_revision bigint CHECK (analysis_revision > 0),
    retrievable boolean NOT NULL,
    node_payload jsonb NOT NULL CHECK (jsonb_typeof(node_payload) = 'object'),
    text_body text CHECK (text_body IS NULL OR octet_length(text_body) BETWEEN 1 AND 65536),
    PRIMARY KEY (session_id, node_id),
    CHECK (NOT retrievable OR text_body IS NOT NULL),
    FOREIGN KEY (session_id, body_artifact_id)
        REFERENCES yichen_resource.resource_stage3_artifacts(session_id, artifact_id),
    FOREIGN KEY (session_id, parent_node_id)
        REFERENCES yichen_resource.resource_stage3_nodes(session_id, node_id)
        DEFERRABLE INITIALLY DEFERRED
);

CREATE INDEX IF NOT EXISTS resource_stage3_nodes_session_retrievable
ON yichen_resource.resource_stage3_nodes(session_id, ordinal, node_id)
WHERE retrievable;

CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage3_candidates (
    candidate_id text PRIMARY KEY CHECK (length(candidate_id) BETWEEN 1 AND 128),
    session_id text NOT NULL UNIQUE
        REFERENCES yichen_resource.resource_stage3_sessions(session_id) ON DELETE CASCADE,
    generation bigint NOT NULL CHECK (generation > 0),
    manifest_sha256 text NOT NULL CHECK (manifest_sha256 ~ '^[0-9a-f]{64}$'),
    state text NOT NULL CHECK (state IN ('building', 'ready_for_review')),
    candidate_payload jsonb NOT NULL CHECK (jsonb_typeof(candidate_payload) = 'object'),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0)
);

CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage3_reviews (
    pending_id text PRIMARY KEY CHECK (length(pending_id) BETWEEN 1 AND 128),
    candidate_id text NOT NULL UNIQUE
        REFERENCES yichen_resource.resource_stage3_candidates(candidate_id),
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    state text NOT NULL CHECK (state IN ('pending', 'published', 'returned', 'rejected')),
    pending_payload jsonb NOT NULL CHECK (jsonb_typeof(pending_payload) = 'object'),
    decision_payload jsonb CHECK (decision_payload IS NULL OR jsonb_typeof(decision_payload) = 'object'),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CHECK ((state = 'pending' AND decision_payload IS NULL)
        OR (state <> 'pending' AND decision_payload IS NOT NULL))
);

CREATE INDEX IF NOT EXISTS resource_stage3_reviews_owner_state
ON yichen_resource.resource_stage3_reviews(owner_id, state, created_at_unix_ms, pending_id);

CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage3_test_corpora (
    corpus_id text NOT NULL CHECK (length(corpus_id) BETWEEN 1 AND 128),
    corpus_version bigint NOT NULL CHECK (corpus_version > 0),
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    resource_id bigint NOT NULL REFERENCES yichen_resource.identities(resource_id),
    generation bigint NOT NULL CHECK (generation > 0),
    candidate_id text NOT NULL UNIQUE
        REFERENCES yichen_resource.resource_stage3_candidates(candidate_id),
    corpus_tier text NOT NULL CHECK (corpus_tier = 'test'),
    default_query_enabled boolean NOT NULL CHECK (NOT default_query_enabled),
    corpus_payload jsonb NOT NULL CHECK (jsonb_typeof(corpus_payload) = 'object'),
    published_at_unix_ms bigint NOT NULL CHECK (published_at_unix_ms > 0),
    PRIMARY KEY (corpus_id, corpus_version)
);

CREATE INDEX IF NOT EXISTS resource_stage3_test_corpora_owner_latest
ON yichen_resource.resource_stage3_test_corpora(owner_id, corpus_id, corpus_version DESC);

CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage3_corpus_nodes (
    corpus_id text NOT NULL,
    corpus_version bigint NOT NULL,
    node_id text NOT NULL CHECK (length(node_id) BETWEEN 1 AND 128),
    node_kind text NOT NULL CHECK (length(node_kind) BETWEEN 1 AND 64),
    ordinal bigint NOT NULL CHECK (ordinal >= 0),
    body_sha256 text NOT NULL CHECK (body_sha256 ~ '^[0-9a-f]{64}$'),
    analysis_revision bigint CHECK (analysis_revision > 0),
    retrievable boolean NOT NULL,
    node_payload jsonb NOT NULL CHECK (jsonb_typeof(node_payload) = 'object'),
    text_body text CHECK (text_body IS NULL OR octet_length(text_body) BETWEEN 1 AND 65536),
    PRIMARY KEY (corpus_id, corpus_version, node_id),
    FOREIGN KEY (corpus_id, corpus_version)
        REFERENCES yichen_resource.resource_stage3_test_corpora(corpus_id, corpus_version),
    CHECK (NOT retrievable OR text_body IS NOT NULL)
);

CREATE INDEX IF NOT EXISTS resource_stage3_corpus_nodes_lexical
ON yichen_resource.resource_stage3_corpus_nodes
USING gin (to_tsvector('simple', text_body))
WHERE retrievable AND text_body IS NOT NULL;

CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage3_ocr_experiments (
    experiment_id text PRIMARY KEY CHECK (length(experiment_id) BETWEEN 1 AND 128),
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    resource_id bigint REFERENCES yichen_resource.identities(resource_id),
    engine_id text NOT NULL CHECK (length(engine_id) BETWEEN 1 AND 128),
    capability_payload jsonb NOT NULL CHECK (jsonb_typeof(capability_payload) = 'object'),
    result_payload jsonb,
    state text NOT NULL CHECK (state IN ('planned', 'running', 'completed', 'failed')),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    CHECK (result_payload IS NULL OR jsonb_typeof(result_payload) = 'object')
);
"#;

/// Adds the cross-process execution fence and durable fair-resume metadata.
///
/// This is deliberately a new migration instead of editing v29: deployed
/// databases have already recorded the v29 migration digest.
pub const RESOURCE_STAGE3_DURABLE_EXECUTION_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_resource.resource_stage3_sessions
    ADD COLUMN IF NOT EXISTS execution_worker_id text
        CHECK (execution_worker_id IS NULL OR length(execution_worker_id) BETWEEN 1 AND 128),
    ADD COLUMN IF NOT EXISTS execution_token text
        CHECK (execution_token IS NULL OR length(execution_token) BETWEEN 1 AND 128),
    ADD COLUMN IF NOT EXISTS execution_epoch bigint NOT NULL DEFAULT 0
        CHECK (execution_epoch >= 0),
    ADD COLUMN IF NOT EXISTS execution_lease_expires_at_unix_ms bigint
        CHECK (execution_lease_expires_at_unix_ms IS NULL OR execution_lease_expires_at_unix_ms > 0),
    ADD COLUMN IF NOT EXISTS resume_not_before_unix_ms bigint NOT NULL DEFAULT 0
        CHECK (resume_not_before_unix_ms >= 0),
    ADD COLUMN IF NOT EXISTS resume_attempt_count bigint NOT NULL DEFAULT 0
        CHECK (resume_attempt_count >= 0);

CREATE INDEX IF NOT EXISTS resource_stage3_sessions_owner_resume_due
ON yichen_resource.resource_stage3_sessions(
    owner_id, resume_not_before_unix_ms, updated_at_unix_ms, session_id
)
WHERE state IN (
    'queued', 'preflight', 'reading', 'cleaning',
    'structuring', 'analyzing', 'validating'
);
"#;

/// Adds terminal stale mirrors and the only mutable pointer into immutable
/// Stage 3 TEST corpus history. This must remain v32; v22/v28/v29 are already
/// deployed and their digests are immutable.
pub const RESOURCE_STAGE2_STAGE3_SOURCE_FENCE_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_resource.resource_stage2_reviews
    DROP CONSTRAINT IF EXISTS resource_stage2_reviews_state_check;
ALTER TABLE yichen_resource.resource_stage2_reviews
    ADD CONSTRAINT resource_stage2_reviews_state_check
    CHECK (state IN ('pending', 'publishing', 'published', 'returned', 'rejected', 'stale'));
ALTER TABLE yichen_resource.resource_stage2_reviews
    DROP CONSTRAINT IF EXISTS resource_stage2_reviews_check;
ALTER TABLE yichen_resource.resource_stage2_reviews
    DROP CONSTRAINT IF EXISTS resource_stage2_reviews_check1;
ALTER TABLE yichen_resource.resource_stage2_reviews
    ADD CONSTRAINT resource_stage2_reviews_payload_state_check CHECK (
        (state = 'pending' AND publishing_payload IS NULL AND receipt_payload IS NULL
            AND closure_payload IS NULL)
        OR (state = 'publishing' AND publishing_payload IS NOT NULL AND receipt_payload IS NULL
            AND closure_payload IS NULL)
        OR (state = 'published' AND publishing_payload IS NOT NULL AND receipt_payload IS NOT NULL
            AND closure_payload IS NULL)
        OR (state IN ('returned', 'rejected') AND publishing_payload IS NULL
            AND receipt_payload IS NULL AND closure_payload IS NOT NULL)
        OR (state = 'stale' AND closure_payload IS NULL
            AND (receipt_payload IS NULL OR publishing_payload IS NOT NULL))
    );

ALTER TABLE yichen_resource.resource_stage3_reviews
    DROP CONSTRAINT IF EXISTS resource_stage3_reviews_state_check;
ALTER TABLE yichen_resource.resource_stage3_reviews
    ADD CONSTRAINT resource_stage3_reviews_state_check
    CHECK (state IN ('pending', 'published', 'returned', 'rejected', 'stale'));
ALTER TABLE yichen_resource.resource_stage3_reviews
    DROP CONSTRAINT IF EXISTS resource_stage3_reviews_check;
ALTER TABLE yichen_resource.resource_stage3_reviews
    DROP CONSTRAINT IF EXISTS resource_stage3_reviews_check1;
ALTER TABLE yichen_resource.resource_stage3_reviews
    ADD CONSTRAINT resource_stage3_reviews_payload_state_check CHECK (
        (state = 'pending' AND decision_payload IS NULL)
        OR state = 'stale'
        OR (state IN ('published', 'returned', 'rejected') AND decision_payload IS NOT NULL)
    );

CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage3_test_corpus_heads (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    resource_id bigint NOT NULL REFERENCES yichen_resource.identities(resource_id),
    corpus_id text NOT NULL CHECK (length(corpus_id) BETWEEN 1 AND 128),
    corpus_version bigint NOT NULL CHECK (corpus_version > 0),
    source_fence_sha256 text NOT NULL CHECK (source_fence_sha256 ~ '^[0-9a-f]{64}$'),
    activated_at_unix_ms bigint NOT NULL CHECK (activated_at_unix_ms > 0),
    PRIMARY KEY (owner_id, resource_id),
    UNIQUE (owner_id, corpus_id),
    FOREIGN KEY (corpus_id, corpus_version)
        REFERENCES yichen_resource.resource_stage3_test_corpora(corpus_id, corpus_version)
);

CREATE INDEX IF NOT EXISTS resource_stage3_test_corpus_heads_corpus
ON yichen_resource.resource_stage3_test_corpus_heads(owner_id, corpus_id, corpus_version);
"#;

pub const RESOURCE_STAGE3_ARTIFACT_CLEANUP_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage3_artifact_cleanup_queue (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    session_id text NOT NULL CHECK (length(session_id) BETWEEN 1 AND 128),
    resource_id bigint NOT NULL CHECK (resource_id > 0),
    generation bigint NOT NULL CHECK (generation > 0),
    source_fence_sha256 text NOT NULL CHECK (source_fence_sha256 ~ '^[0-9a-f]{64}$'),
    quarantine_id bigint NOT NULL UNIQUE
        REFERENCES yichen_resource.resource_review_quarantine_events(quarantine_id),
    attempt_count bigint NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    not_before_unix_ms bigint NOT NULL CHECK (not_before_unix_ms > 0),
    claim_worker_id text CHECK (claim_worker_id IS NULL OR length(claim_worker_id) BETWEEN 1 AND 128),
    claim_token text CHECK (claim_token IS NULL OR length(claim_token) BETWEEN 1 AND 128),
    claim_epoch bigint NOT NULL DEFAULT 0 CHECK (claim_epoch >= 0),
    claim_expires_at_unix_ms bigint CHECK (claim_expires_at_unix_ms IS NULL OR claim_expires_at_unix_ms > 0),
    last_error_code text CHECK (last_error_code IS NULL OR length(last_error_code) BETWEEN 1 AND 128),
    enqueued_at_unix_ms bigint NOT NULL CHECK (enqueued_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= enqueued_at_unix_ms),
    completed_at_unix_ms bigint CHECK (
        completed_at_unix_ms IS NULL OR completed_at_unix_ms >= enqueued_at_unix_ms
    ),
    PRIMARY KEY (owner_id, session_id),
    CHECK (
        (claim_worker_id IS NULL AND claim_token IS NULL AND claim_expires_at_unix_ms IS NULL)
        OR (claim_worker_id IS NOT NULL AND claim_token IS NOT NULL
            AND claim_expires_at_unix_ms IS NOT NULL)
    ),
    CHECK (completed_at_unix_ms IS NULL OR claim_worker_id IS NULL)
);

CREATE INDEX IF NOT EXISTS resource_stage3_artifact_cleanup_owner_ready
ON yichen_resource.resource_stage3_artifact_cleanup_queue(
    owner_id, not_before_unix_ms, enqueued_at_unix_ms, session_id
) WHERE completed_at_unix_ms IS NULL;
"#;

/// Replaces session-row lifetime idempotency with a bounded command receipt.
///
/// Receipts deliberately do not reference the session table: quarantine may
/// retire a session while its accepted start result is still replayable. The
/// owner pump removes expired terminal/retired receipts in bounded batches,
/// then removes completed cleanup tombstones only after a longer retention.
pub const RESOURCE_STAGE3_START_RECEIPT_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_resource.resource_stage3_sessions
    DROP CONSTRAINT IF EXISTS resource_stage3_sessions_owner_id_idempotency_key_key;

CREATE INDEX IF NOT EXISTS resource_stage3_sessions_owner_idempotency
ON yichen_resource.resource_stage3_sessions(owner_id, idempotency_key);

CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage3_start_command_receipts (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    command_key text NOT NULL CHECK (length(command_key) BETWEEN 1 AND 128),
    request_fingerprint_sha256 text CHECK (
        request_fingerprint_sha256 IS NULL
        OR request_fingerprint_sha256 ~ '^[0-9a-f]{64}$'
    ),
    identity_epoch bigint NOT NULL CHECK (identity_epoch > 0),
    session_id text NOT NULL CHECK (length(session_id) BETWEEN 1 AND 128),
    session_payload jsonb NOT NULL CHECK (
        jsonb_typeof(session_payload) = 'object'
        AND octet_length(session_payload::text) <= 262144
    ),
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    expires_at_unix_ms bigint NOT NULL CHECK (expires_at_unix_ms > created_at_unix_ms),
    retired_at_unix_ms bigint CHECK (
        retired_at_unix_ms IS NULL OR retired_at_unix_ms >= created_at_unix_ms
    ),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    PRIMARY KEY (owner_id, command_key),
    UNIQUE (owner_id, session_id)
);

CREATE INDEX IF NOT EXISTS resource_stage3_start_receipts_owner_expiry
ON yichen_resource.resource_stage3_start_command_receipts(
    owner_id, expires_at_unix_ms, command_key
);

INSERT INTO yichen_resource.resource_stage3_start_command_receipts(
    owner_id, command_key, request_fingerprint_sha256, identity_epoch,
    session_id, session_payload, created_at_unix_ms, expires_at_unix_ms,
    retired_at_unix_ms, updated_at_unix_ms
)
SELECT owner_id, idempotency_key, NULL, GREATEST(created_at_unix_ms, 1),
       session_id, session_payload, created_at_unix_ms,
       GREATEST(updated_at_unix_ms + 604800000, created_at_unix_ms + 1),
       NULL, updated_at_unix_ms
FROM yichen_resource.resource_stage3_sessions
ON CONFLICT (owner_id, command_key) DO NOTHING;
"#;

/// Records permanently malformed scheduler rows without retaining their
/// potentially sensitive payload. This is v41; v39 owns the shared Workbench
/// cancellation outbox and v40 owns the Stage 2 durable scheduler migration.
pub const RESOURCE_STAGE3_EXECUTION_QUARANTINE_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage3_execution_quarantine (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    session_id text NOT NULL CHECK (length(session_id) BETWEEN 1 AND 128),
    reason_code text NOT NULL CHECK (length(reason_code) BETWEEN 1 AND 128),
    observed_state text NOT NULL CHECK (length(observed_state) BETWEEN 1 AND 64),
    observed_revision bigint NOT NULL,
    observed_execution_epoch bigint NOT NULL,
    quarantined_at_unix_ms bigint NOT NULL CHECK (quarantined_at_unix_ms > 0),
    PRIMARY KEY (owner_id, session_id)
);

CREATE INDEX IF NOT EXISTS resource_stage3_execution_quarantine_owner_time
ON yichen_resource.resource_stage3_execution_quarantine(
    owner_id, quarantined_at_unix_ms, session_id
);
"#;

/// Upgrades Stage 3 from one subject per package to an explicit package/item
/// identity. Existing rows remain package subjects. PostgreSQL 17's NULLS NOT
/// DISTINCT constraint keeps package and item generations independently
/// unique without manufacturing a fake item ID.
pub const RESOURCE_STAGE3_ITEM_SUBJECT_MIGRATION_SQL: &str = r#"
DO $$
DECLARE
    review_shape_constraint text;
-- This is the PL/pgSQL block body, not a transaction BEGIN.
BEGIN
    FOR review_shape_constraint IN
        SELECT conname
        FROM pg_constraint
        WHERE conrelid = 'yichen_resource.resource_review_units'::regclass
          AND contype = 'c'
          AND pg_get_constraintdef(oid) LIKE '%stage3%'
          AND pg_get_constraintdef(oid) LIKE '%classification_id%'
          AND pg_get_constraintdef(oid) LIKE '%item_id%'
    LOOP
        EXECUTE format(
            'ALTER TABLE yichen_resource.resource_review_units DROP CONSTRAINT %I',
            review_shape_constraint
        );
    END LOOP;
END $$;
ALTER TABLE yichen_resource.resource_review_units
    DROP CONSTRAINT IF EXISTS resource_review_units_stage_subject_shape_check;
ALTER TABLE yichen_resource.resource_review_units
    ADD CONSTRAINT resource_review_units_stage_subject_shape_check CHECK (
        (stage_id = 'stage2' AND item_id IS NOT NULL
            AND classification_id IS NOT NULL AND pipeline_id IS NOT NULL)
        OR
        (stage_id = 'stage3' AND classification_id IS NULL)
    );

ALTER TABLE yichen_resource.resource_stage3_sessions
    ADD COLUMN IF NOT EXISTS subject_kind text NOT NULL DEFAULT 'resource',
    ADD COLUMN IF NOT EXISTS item_id text;
ALTER TABLE yichen_resource.resource_stage3_sessions
    DROP CONSTRAINT IF EXISTS resource_stage3_sessions_owner_id_resource_id_generation_key;
ALTER TABLE yichen_resource.resource_stage3_sessions
    DROP CONSTRAINT IF EXISTS resource_stage3_sessions_subject_shape_check;
ALTER TABLE yichen_resource.resource_stage3_sessions
    ADD CONSTRAINT resource_stage3_sessions_subject_shape_check CHECK (
        (subject_kind = 'resource' AND item_id IS NULL)
        OR (subject_kind = 'item' AND length(item_id) BETWEEN 1 AND 128)
    );
ALTER TABLE yichen_resource.resource_stage3_sessions
    DROP CONSTRAINT IF EXISTS resource_stage3_sessions_owner_subject_generation_key;
ALTER TABLE yichen_resource.resource_stage3_sessions
    ADD CONSTRAINT resource_stage3_sessions_owner_subject_generation_key
    UNIQUE NULLS NOT DISTINCT (owner_id, resource_id, subject_kind, item_id, generation);
CREATE INDEX IF NOT EXISTS resource_stage3_sessions_owner_subject
ON yichen_resource.resource_stage3_sessions(
    owner_id, resource_id, subject_kind, item_id, generation DESC
);

ALTER TABLE yichen_resource.resource_stage3_test_corpora
    ADD COLUMN IF NOT EXISTS subject_kind text NOT NULL DEFAULT 'resource',
    ADD COLUMN IF NOT EXISTS item_id text;
ALTER TABLE yichen_resource.resource_stage3_test_corpora
    DROP CONSTRAINT IF EXISTS resource_stage3_test_corpora_subject_shape_check;
ALTER TABLE yichen_resource.resource_stage3_test_corpora
    ADD CONSTRAINT resource_stage3_test_corpora_subject_shape_check CHECK (
        (subject_kind = 'resource' AND item_id IS NULL)
        OR (subject_kind = 'item' AND length(item_id) BETWEEN 1 AND 128)
    );

ALTER TABLE yichen_resource.resource_stage3_test_corpus_heads
    ADD COLUMN IF NOT EXISTS subject_kind text NOT NULL DEFAULT 'resource',
    ADD COLUMN IF NOT EXISTS item_id text;
ALTER TABLE yichen_resource.resource_stage3_test_corpus_heads
    DROP CONSTRAINT IF EXISTS resource_stage3_test_corpus_heads_pkey;
ALTER TABLE yichen_resource.resource_stage3_test_corpus_heads
    DROP CONSTRAINT IF EXISTS resource_stage3_test_corpus_heads_subject_shape_check;
ALTER TABLE yichen_resource.resource_stage3_test_corpus_heads
    ADD CONSTRAINT resource_stage3_test_corpus_heads_subject_shape_check CHECK (
        (subject_kind = 'resource' AND item_id IS NULL)
        OR (subject_kind = 'item' AND length(item_id) BETWEEN 1 AND 128)
    );
ALTER TABLE yichen_resource.resource_stage3_test_corpus_heads
    DROP CONSTRAINT IF EXISTS resource_stage3_test_corpus_heads_subject_key;
ALTER TABLE yichen_resource.resource_stage3_test_corpus_heads
    ADD CONSTRAINT resource_stage3_test_corpus_heads_subject_key
    UNIQUE NULLS NOT DISTINCT (owner_id, resource_id, subject_kind, item_id);
"#;

pub const RESOURCE_STAGE3_RESUMABLE_SESSION_LIMIT_MAX: u32 = 200;
pub const RESOURCE_STAGE3_ARTIFACT_CLEANUP_CLAIM_LIMIT_MAX: u32 = 32;
pub const RESOURCE_STAGE3_ARTIFACT_CLEANUP_LEASE_MS_MAX: u64 = 5 * 60 * 1_000;
pub const RESOURCE_STAGE3_START_RECEIPT_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
pub const RESOURCE_STAGE3_CLEANUP_TOMBSTONE_RETENTION_MS: u64 = 8 * 24 * 60 * 60 * 1_000;
pub const RESOURCE_STAGE3_MAINTENANCE_COMPACTION_LIMIT_MAX: u32 = 64;
const RESOURCE_STAGE3_EXECUTION_CLAIM_SCAN_LIMIT: u32 = 32;
const RESOURCE_STAGE3_EXECUTION_QUARANTINE_REASON: &str =
    "resource.stage3.execution_session_integrity";

fn stage3_subject_columns(
    subject: &yichen_contracts::ResourceStage3Subject,
) -> (&'static str, Option<&str>) {
    match subject {
        yichen_contracts::ResourceStage3Subject::Resource => ("resource", None),
        yichen_contracts::ResourceStage3Subject::Item { item_id } => {
            ("item", Some(item_id.as_str()))
        }
    }
}
const QUERY_STAGE3_TEST_CORPUS_SQL: &str = r#"
WITH active AS (
    SELECT h.corpus_id, h.corpus_version
    FROM yichen_resource.resource_stage3_test_corpus_heads h
JOIN yichen_resource.resource_stage3_test_corpora published
      ON published.corpus_id = h.corpus_id
     AND published.corpus_version = h.corpus_version
     AND published.owner_id = h.owner_id
     AND published.resource_id = h.resource_id
     AND published.subject_kind = h.subject_kind
     AND published.item_id IS NOT DISTINCT FROM h.item_id
     AND published.corpus_tier = 'test'
     AND published.default_query_enabled = false
     AND published.corpus_payload ->> 'source_fence_sha256' = h.source_fence_sha256
    JOIN yichen_resource.identities identity
      ON identity.resource_id = h.resource_id
     AND identity.state = 'active'
    JOIN yichen_resource.catalogs catalog
      ON catalog.owner_id = h.owner_id
    CROSS JOIN LATERAL jsonb_array_elements(catalog.resources) resource
    WHERE h.owner_id = $1
      AND ($2::text IS NULL OR h.corpus_id = $2)
      AND COALESCE(resource ->> 'resource_id', '') ~ '^[0-9]+$'
      AND (resource ->> 'resource_id')::bigint = h.resource_id
)
SELECT n.corpus_id, n.corpus_version, n.node_payload, n.text_body
FROM active c
JOIN yichen_resource.resource_stage3_corpus_nodes n
  ON n.corpus_id = c.corpus_id AND n.corpus_version = c.corpus_version
WHERE n.retrievable AND n.text_body IS NOT NULL
  AND n.text_body ILIKE ANY($3::text[])
ORDER BY n.corpus_id, n.corpus_version DESC, n.ordinal, n.node_id
"#;
const LIST_STAGE3_RESUMABLE_SESSIONS_SQL: &str = r#"
SELECT session_id, owner_id, workspace_id, resource_id, subject_kind, item_id, generation,
       source_fence_sha256, source_payload, session_payload, state,
       operation_ordinal, revision, created_at_unix_ms, updated_at_unix_ms
FROM yichen_resource.resource_stage3_sessions
WHERE owner_id = $1
  AND state IN (
      'queued', 'preflight', 'reading', 'cleaning',
      'structuring', 'analyzing', 'validating'
  )
ORDER BY created_at_unix_ms ASC, session_id ASC
LIMIT $2
"#;
const CLAIM_NEXT_STAGE3_EXECUTION_SQL: &str = r#"
    SELECT session_id, owner_id, workspace_id, resource_id, subject_kind, item_id, generation,
           source_fence_sha256, source_payload, session_payload, state,
           operation_ordinal, revision, created_at_unix_ms, updated_at_unix_ms,
           execution_worker_id, execution_token, execution_epoch,
           execution_lease_expires_at_unix_ms,
           resume_attempt_count
    FROM yichen_resource.resource_stage3_sessions
    WHERE owner_id = $1
      AND state IN (
          'queued', 'preflight', 'reading', 'cleaning',
          'structuring', 'analyzing', 'validating'
      )
      AND resume_not_before_unix_ms <= $2
      AND (
          execution_lease_expires_at_unix_ms IS NULL
          OR execution_lease_expires_at_unix_ms <= $2
      )
    ORDER BY resume_not_before_unix_ms ASC, updated_at_unix_ms ASC, session_id ASC
    FOR UPDATE SKIP LOCKED
    LIMIT 1
"#;
const LEASE_STAGE3_EXECUTION_CANDIDATE_SQL: &str = r#"
UPDATE yichen_resource.resource_stage3_sessions
SET execution_worker_id = $1,
    execution_token = $2,
    execution_epoch = execution_epoch + 1,
    execution_lease_expires_at_unix_ms = $3,
    resume_attempt_count = resume_attempt_count + 1
WHERE owner_id = $4 AND session_id = $5
  AND state = $6 AND revision = $7 AND execution_epoch = $8
  AND resume_attempt_count = $9
  AND (
      execution_lease_expires_at_unix_ms IS NULL
      OR execution_lease_expires_at_unix_ms <= $10
  )
RETURNING execution_epoch, execution_lease_expires_at_unix_ms,
          resume_attempt_count
"#;
const INSERT_STAGE3_EXECUTION_QUARANTINE_SQL: &str = r#"
INSERT INTO yichen_resource.resource_stage3_execution_quarantine(
    owner_id, session_id, reason_code, observed_state, observed_revision,
    observed_execution_epoch, quarantined_at_unix_ms
)
VALUES ($1, $2, $3, $4, $5, $6, $7)
ON CONFLICT (owner_id, session_id) DO NOTHING
"#;
const TERMINALIZE_STAGE3_EXECUTION_QUARANTINE_SQL: &str = r#"
UPDATE yichen_resource.resource_stage3_sessions
SET state = 'failed',
    session_payload = jsonb_set(
        jsonb_set(
            jsonb_set(session_payload, '{state}', '"failed"'::jsonb, true),
            '{last_error_code}', to_jsonb($1::text), true
        ),
        '{updated_at_unix_ms}', to_jsonb(GREATEST(updated_at_unix_ms, $2)), true
    ),
    updated_at_unix_ms = GREATEST(updated_at_unix_ms, $2),
    execution_worker_id = NULL,
    execution_token = NULL,
    execution_lease_expires_at_unix_ms = NULL,
    resume_not_before_unix_ms = GREATEST(resume_not_before_unix_ms, $2)
WHERE owner_id = $3 AND session_id = $4
  AND state = $5 AND revision = $6 AND execution_epoch = $7
"#;
const RENEW_STAGE3_EXECUTION_SQL: &str = r#"
UPDATE yichen_resource.resource_stage3_sessions
SET execution_lease_expires_at_unix_ms = $1
WHERE owner_id = $2 AND session_id = $3
  AND execution_worker_id = $4 AND execution_token = $5
  AND execution_epoch = $6
  AND execution_lease_expires_at_unix_ms >= $7
  AND state IN (
      'queued', 'preflight', 'reading', 'cleaning',
      'structuring', 'analyzing', 'validating'
  )
"#;
const RELEASE_STAGE3_EXECUTION_SQL: &str = r#"
UPDATE yichen_resource.resource_stage3_sessions
SET execution_worker_id = NULL, execution_token = NULL,
    execution_lease_expires_at_unix_ms = NULL,
    resume_not_before_unix_ms = $1,
    resume_attempt_count = CASE WHEN $2 THEN 0 ELSE resume_attempt_count END
WHERE owner_id = $3 AND session_id = $4
  AND execution_worker_id = $5 AND execution_token = $6
  AND execution_epoch = $7
  AND execution_lease_expires_at_unix_ms >= $8
"#;
pub(crate) const LOCK_STAGE3_ARTIFACT_CLEANUP_SESSION_SQL: &str =
    "SELECT pg_advisory_xact_lock(2305, hashtext($1))";
pub(crate) const LOCK_STAGE3_START_COMMAND_SQL: &str =
    "SELECT pg_advisory_xact_lock(2306, hashtext($1))";
const CLAIM_STAGE3_ARTIFACT_CLEANUPS_SQL: &str = r#"
WITH candidates AS (
    SELECT cleanup.owner_id, cleanup.session_id
    FROM yichen_resource.resource_stage3_artifact_cleanup_queue cleanup
    WHERE cleanup.owner_id = $1
      AND cleanup.completed_at_unix_ms IS NULL
      AND cleanup.not_before_unix_ms <= $4
      AND (
          cleanup.claim_expires_at_unix_ms IS NULL
          OR cleanup.claim_expires_at_unix_ms <= $4
      )
      AND NOT EXISTS (
          SELECT 1
          FROM yichen_resource.resource_stage3_sessions live_session
          WHERE live_session.owner_id = cleanup.owner_id
            AND live_session.session_id = cleanup.session_id
      )
    ORDER BY cleanup.not_before_unix_ms, cleanup.enqueued_at_unix_ms,
             cleanup.session_id
    FOR UPDATE OF cleanup SKIP LOCKED
    LIMIT $6
)
UPDATE yichen_resource.resource_stage3_artifact_cleanup_queue cleanup
SET claim_worker_id = $2,
    claim_token = $3,
    claim_epoch = cleanup.claim_epoch + 1,
    claim_expires_at_unix_ms = $5,
    attempt_count = cleanup.attempt_count + 1,
    updated_at_unix_ms = $4
FROM candidates
WHERE cleanup.owner_id = candidates.owner_id
  AND cleanup.session_id = candidates.session_id
RETURNING cleanup.owner_id, cleanup.session_id, cleanup.resource_id,
          cleanup.generation, cleanup.source_fence_sha256,
          cleanup.quarantine_id, cleanup.attempt_count,
          cleanup.claim_worker_id, cleanup.claim_token,
          cleanup.claim_epoch, cleanup.claim_expires_at_unix_ms
"#;
const VERIFY_STAGE3_ARTIFACT_CLEANUP_CLAIM_SQL: &str = r#"
SELECT 1
FROM yichen_resource.resource_stage3_artifact_cleanup_queue cleanup
JOIN yichen_resource.resource_review_quarantine_events quarantine
  ON quarantine.quarantine_id = cleanup.quarantine_id
 AND quarantine.owner_id = cleanup.owner_id
 AND quarantine.resource_id = cleanup.resource_id
WHERE cleanup.owner_id = $1 AND cleanup.session_id = $2
  AND cleanup.resource_id = $3 AND cleanup.generation = $4
  AND cleanup.source_fence_sha256 = $5
  AND cleanup.quarantine_id = $6
  AND cleanup.claim_worker_id = $7 AND cleanup.claim_token = $8
  AND cleanup.claim_epoch = $9
  AND cleanup.claim_expires_at_unix_ms = $10
  AND cleanup.claim_expires_at_unix_ms >= $11
  AND cleanup.completed_at_unix_ms IS NULL
  AND NOT EXISTS (
      SELECT 1
      FROM yichen_resource.resource_stage3_sessions live_session
      WHERE live_session.owner_id = cleanup.owner_id
        AND live_session.session_id = cleanup.session_id
  )
"#;
const ACK_STAGE3_ARTIFACT_CLEANUP_SQL: &str = r#"
UPDATE yichen_resource.resource_stage3_artifact_cleanup_queue
SET claim_worker_id = NULL, claim_token = NULL,
    claim_expires_at_unix_ms = NULL,
    completed_at_unix_ms = $1, last_error_code = NULL,
    updated_at_unix_ms = $1
WHERE owner_id = $2 AND session_id = $3
  AND claim_worker_id = $4 AND claim_token = $5
  AND claim_epoch = $6 AND claim_expires_at_unix_ms = $7
  AND claim_expires_at_unix_ms >= $1
  AND completed_at_unix_ms IS NULL
"#;
const RELEASE_STAGE3_ARTIFACT_CLEANUP_SQL: &str = r#"
UPDATE yichen_resource.resource_stage3_artifact_cleanup_queue
SET claim_worker_id = NULL, claim_token = NULL,
    claim_expires_at_unix_ms = NULL,
    not_before_unix_ms = $1, last_error_code = $2,
    updated_at_unix_ms = $3
WHERE owner_id = $4 AND session_id = $5
  AND claim_worker_id = $6 AND claim_token = $7
  AND claim_epoch = $8 AND claim_expires_at_unix_ms = $9
  AND claim_expires_at_unix_ms >= $3
  AND completed_at_unix_ms IS NULL
"#;
const COMPACT_STAGE3_START_RECEIPTS_SQL: &str = r#"
WITH candidates AS (
    SELECT receipt.owner_id, receipt.command_key
    FROM yichen_resource.resource_stage3_start_command_receipts receipt
    LEFT JOIN yichen_resource.resource_stage3_sessions session
      ON session.owner_id = receipt.owner_id
     AND session.session_id = receipt.session_id
    WHERE receipt.owner_id = $1
      AND receipt.expires_at_unix_ms <= $2
      AND (
          session.session_id IS NULL
          OR session.state IN ('ready_for_review', 'unsupported', 'failed', 'cancelled', 'stale')
      )
    ORDER BY receipt.expires_at_unix_ms, receipt.command_key
    FOR UPDATE OF receipt SKIP LOCKED
    LIMIT $3
)
DELETE FROM yichen_resource.resource_stage3_start_command_receipts receipt
USING candidates
WHERE receipt.owner_id = candidates.owner_id
  AND receipt.command_key = candidates.command_key
RETURNING receipt.command_key
"#;
const COMPACT_STAGE3_CLEANUP_TOMBSTONES_SQL: &str = r#"
WITH candidates AS (
    SELECT cleanup.owner_id, cleanup.session_id
    FROM yichen_resource.resource_stage3_artifact_cleanup_queue cleanup
    WHERE cleanup.owner_id = $1
      AND cleanup.completed_at_unix_ms IS NOT NULL
      AND cleanup.completed_at_unix_ms <= $2
      AND NOT EXISTS (
          SELECT 1
          FROM yichen_resource.resource_stage3_start_command_receipts receipt
          WHERE receipt.owner_id = cleanup.owner_id
            AND receipt.session_id = cleanup.session_id
      )
      AND NOT EXISTS (
          SELECT 1
          FROM yichen_resource.resource_stage3_sessions session
          WHERE session.owner_id = cleanup.owner_id
            AND session.session_id = cleanup.session_id
      )
    ORDER BY cleanup.completed_at_unix_ms, cleanup.session_id
    FOR UPDATE OF cleanup SKIP LOCKED
    LIMIT $3
)
DELETE FROM yichen_resource.resource_stage3_artifact_cleanup_queue cleanup
USING candidates
WHERE cleanup.owner_id = candidates.owner_id
  AND cleanup.session_id = candidates.session_id
RETURNING cleanup.session_id
"#;
const LOCK_STAGE3_REVIEW_SQL: &str = r#"
SELECT r.pending_payload, r.state, r.decision_payload, c.candidate_payload
FROM yichen_resource.resource_stage3_reviews r
JOIN yichen_resource.resource_stage3_candidates c
  ON c.candidate_id = r.candidate_id
WHERE r.owner_id = $1 AND r.pending_id = $2
FOR UPDATE OF r, c
"#;
const LOCK_STAGE3_SESSION_SQL: &str = r#"
SELECT session_payload, state, revision
FROM yichen_resource.resource_stage3_sessions
WHERE owner_id = $1 AND session_id = $2
FOR UPDATE
"#;
const LOCK_STAGE3_ACTIVE_SOURCE_SQL: &str = r#"
SELECT h.source_fence_sha256, s.source_payload
FROM yichen_resource.resource_stage3_test_corpus_heads h
JOIN yichen_resource.resource_stage3_test_corpora corpus
  ON corpus.owner_id = h.owner_id
 AND corpus.resource_id = h.resource_id
 AND corpus.subject_kind = h.subject_kind
 AND corpus.item_id IS NOT DISTINCT FROM h.item_id
 AND corpus.corpus_id = h.corpus_id
 AND corpus.corpus_version = h.corpus_version
JOIN yichen_resource.resource_stage3_candidates candidate
  ON candidate.candidate_id = corpus.candidate_id
JOIN yichen_resource.resource_stage3_sessions s
  ON s.owner_id = h.owner_id
 AND s.resource_id = h.resource_id
 AND s.subject_kind = h.subject_kind
 AND s.item_id IS NOT DISTINCT FROM h.item_id
 AND s.session_id = candidate.session_id
WHERE h.owner_id = $1 AND h.resource_id = $2
  AND h.subject_kind = $3 AND h.item_id IS NOT DISTINCT FROM $4
FOR UPDATE OF h
"#;
const LOCK_STAGE3_CORPUS_VERSION_SQL: &str = "SELECT pg_advisory_xact_lock(2304, hashtext($1))";
const DELETE_STAGE3_ACTIVE_HEAD_FOR_CANDIDATE_SQL: &str = r#"
DELETE FROM yichen_resource.resource_stage3_test_corpus_heads h
USING yichen_resource.resource_stage3_test_corpora corpus
WHERE h.owner_id = $1
  AND h.resource_id = $2
  AND h.subject_kind = $3
  AND h.item_id IS NOT DISTINCT FROM $4
  AND corpus.corpus_id = h.corpus_id
  AND corpus.corpus_version = h.corpus_version
  AND corpus.owner_id = h.owner_id
  AND corpus.resource_id = h.resource_id
  AND corpus.subject_kind = h.subject_kind
  AND corpus.item_id IS NOT DISTINCT FROM h.item_id
  AND corpus.candidate_id = $5
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3StorageErrorKind {
    InvalidInput,
    NotFound,
    RevisionConflict,
    StorageUnavailable,
    StorageIntegrity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stage3StorageError {
    kind: Stage3StorageErrorKind,
}

impl Stage3StorageError {
    #[must_use]
    pub const fn new(kind: Stage3StorageErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> Stage3StorageErrorKind {
        self.kind
    }
}

impl fmt::Display for Stage3StorageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Stage 3 storage error: {:?}", self.kind)
    }
}

impl std::error::Error for Stage3StorageError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3StoredNode {
    pub node: yichen_contracts::ResourceStage3Node,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreateStage3SessionRequest {
    pub session: ResourceStage3Session,
    pub idempotency_key: String,
    pub request_fingerprint_sha256: String,
    pub receipt_expires_at_unix_ms: u64,
    pub identity_nonce: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateStage3SessionDisposition {
    Created,
    LiveReplay,
    RetiredReplay,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreateStage3SessionResult {
    pub session: ResourceStage3Session,
    pub disposition: CreateStage3SessionDisposition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stage3MaintenanceCompactionResult {
    pub receipts_removed: u64,
    pub cleanup_tombstones_removed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimStage3ExecutionRequest {
    pub owner_id: String,
    pub worker_id: String,
    pub execution_token: String,
    pub now_unix_ms: u64,
    pub lease_expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3ExecutionAuthority {
    pub owner_id: String,
    pub session_id: String,
    pub worker_id: String,
    pub execution_token: String,
    pub execution_epoch: u64,
    pub lease_expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3ExecutionClaim {
    pub session: ResourceStage3Session,
    pub authority: Stage3ExecutionAuthority,
    pub attempt_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseStage3ExecutionRequest {
    pub authority: Stage3ExecutionAuthority,
    pub now_unix_ms: u64,
    pub resume_not_before_unix_ms: u64,
    pub reset_attempt_count: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommitStage3CandidateRequest {
    pub expected_session_revision: u64,
    pub ready_session: ResourceStage3Session,
    pub artifacts: Vec<ResourceStage3ArtifactRef>,
    pub nodes: Vec<Stage3StoredNode>,
    pub candidate: ResourceStage3CandidateManifest,
    pub pending: ResourceStage3CorpusReviewPending,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage3PreReviewMaterialStagingRequest {
    pub expected_session_revision: u64,
    pub analyzing_session: ResourceStage3Session,
    pub artifacts: Vec<ResourceStage3ArtifactRef>,
    pub nodes: Vec<Stage3StoredNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3PreReviewMaterialStagingReceipt {
    pub session_id: String,
    pub generation: u64,
    pub source_fence_sha256: String,
    pub artifact_count: u64,
    pub node_count: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage3ReviewCandidate {
    pub pending: ResourceStage3CorpusReviewPending,
    pub candidate: ResourceStage3CandidateManifest,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DecideStage3ReviewRequest {
    pub owner_id: String,
    pub pending_id: String,
    pub expected_revision: u64,
    pub expected_draft_revision: u64,
    pub expected_decision_revision: u64,
    pub expected_publication_revision: u64,
    pub decision: ResourceStage3ReviewDecisionRecord,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3ActiveCorpusSource {
    pub owner_id: String,
    pub resource_id: u64,
    pub subject: yichen_contracts::ResourceStage3Subject,
    pub corpus_id: String,
    pub corpus_version: u64,
    pub pending_id: String,
    pub source_fence_sha256: String,
    pub session: ResourceStage3Session,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3ArtifactCleanupAuthority {
    pub owner_id: String,
    pub session_id: String,
    pub worker_id: String,
    pub claim_token: String,
    pub claim_epoch: u64,
    pub claim_expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3ArtifactCleanupClaim {
    pub authority: Stage3ArtifactCleanupAuthority,
    pub resource_id: u64,
    pub generation: u64,
    pub source_fence_sha256: String,
    pub quarantine_id: u64,
    pub attempt_count: u64,
}

#[derive(Debug, Clone, PartialEq)]
struct LockedStage3Review {
    pair: Stage3ReviewCandidate,
    state: String,
    decision: Option<ResourceStage3ReviewDecisionRecord>,
}

#[derive(Debug, Clone, PartialEq)]
struct Stage3SessionRowMirrors {
    session_id: String,
    owner_id: String,
    workspace_id: Option<String>,
    resource_id: i64,
    subject_kind: String,
    item_id: Option<String>,
    generation: i64,
    source_fence_sha256: String,
    source_payload: Value,
    state: String,
    operation_ordinal: i64,
    revision: i64,
    created_at_unix_ms: i64,
    updated_at_unix_ms: i64,
}

impl Stage3SessionRowMirrors {
    fn from_row(row: &postgres::Row) -> Self {
        Self {
            session_id: row.get("session_id"),
            owner_id: row.get("owner_id"),
            workspace_id: row.get("workspace_id"),
            resource_id: row.get("resource_id"),
            subject_kind: row.get("subject_kind"),
            item_id: row.get("item_id"),
            generation: row.get("generation"),
            source_fence_sha256: row.get("source_fence_sha256"),
            source_payload: row.get("source_payload"),
            state: row.get("state"),
            operation_ordinal: row.get("operation_ordinal"),
            revision: row.get("revision"),
            created_at_unix_ms: row.get("created_at_unix_ms"),
            updated_at_unix_ms: row.get("updated_at_unix_ms"),
        }
    }
}

struct ValidatedStage3ExecutionCandidate {
    session: ResourceStage3Session,
    mirrors: Stage3SessionRowMirrors,
    execution_epoch: i64,
    resume_attempt_count: i64,
}

enum Stage3ExecutionCandidateScan<T> {
    Claim(T),
    Quarantined,
}

fn scan_stage3_execution_candidates<T>(
    mut inspect_next: impl FnMut()
        -> Result<Option<Stage3ExecutionCandidateScan<T>>, Stage3StorageError>,
) -> Result<Option<T>, Stage3StorageError> {
    for _ in 0..RESOURCE_STAGE3_EXECUTION_CLAIM_SCAN_LIMIT {
        match inspect_next()? {
            Some(Stage3ExecutionCandidateScan::Claim(candidate)) => return Ok(Some(candidate)),
            Some(Stage3ExecutionCandidateScan::Quarantined) => {}
            None => return Ok(None),
        }
    }
    Ok(None)
}

#[allow(clippy::large_enum_variant)]
enum Stage3DecisionTransactionResult {
    Completed(ResourceStage3ReviewDecisionOutcome),
    IntegrityBlocked,
}

#[allow(clippy::large_enum_variant)]
enum Stage3PublicationTransactionResult {
    Published(ResourceStage3TestCorpus),
    IntegrityBlocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage3CommonPublicationDisposition {
    Published,
    IntegrityBlocked,
}

pub(crate) fn lock_stage3_artifact_cleanup_session<C: postgres::GenericClient>(
    client: &mut C,
    owner_id: &str,
    session_id: &str,
) -> Result<(), Stage3StorageError> {
    validate_id(owner_id)?;
    validate_id(session_id)?;
    let lock_key = format!("{owner_id}/{session_id}");
    client
        .query_one(LOCK_STAGE3_ARTIFACT_CLEANUP_SESSION_SQL, &[&lock_key])
        .map_err(map_postgres_error)?;
    Ok(())
}

pub(crate) fn lock_stage3_start_command<C: postgres::GenericClient>(
    client: &mut C,
    owner_id: &str,
    command_key: &str,
) -> Result<(), Stage3StorageError> {
    validate_id(owner_id)?;
    validate_id(command_key)?;
    let lock_key = format!("{owner_id}/{command_key}");
    client
        .query_one(LOCK_STAGE3_START_COMMAND_SQL, &[&lock_key])
        .map_err(map_postgres_error)?;
    Ok(())
}

fn require_stage3_cleanup_tombstone<C: postgres::GenericClient>(
    client: &mut C,
    owner_id: &str,
    session_id: &str,
) -> Result<(), Stage3StorageError> {
    lock_stage3_artifact_cleanup_session(client, owner_id, session_id)?;
    if client
        .query_opt(
            "SELECT 1
             FROM yichen_resource.resource_stage3_artifact_cleanup_queue
             WHERE owner_id = $1 AND session_id = $2
             FOR UPDATE",
            &[&owner_id, &session_id],
        )
        .map_err(map_postgres_error)?
        .is_none()
    {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    Ok(())
}

fn refresh_stage3_start_receipt<C: postgres::GenericClient>(
    client: &mut C,
    session: &ResourceStage3Session,
) -> Result<(), Stage3StorageError> {
    let session_payload = json_value(session)?;
    let expires_at = session
        .updated_at_unix_ms
        .checked_add(RESOURCE_STAGE3_START_RECEIPT_TTL_MS)
        .ok_or_else(|| error(Stage3StorageErrorKind::InvalidInput))?;
    let changed = client
        .execute(
            "UPDATE yichen_resource.resource_stage3_start_command_receipts
             SET session_payload = $1,
                 expires_at_unix_ms = GREATEST(expires_at_unix_ms, $2),
                 updated_at_unix_ms = GREATEST(updated_at_unix_ms, $3)
             WHERE owner_id = $4 AND session_id = $5
               AND retired_at_unix_ms IS NULL",
            &[
                &session_payload,
                &to_i64(expires_at)?,
                &to_i64(session.updated_at_unix_ms)?,
                &session.owner_id,
                &session.session_id,
            ],
        )
        .map_err(map_postgres_error)?;
    if changed > 1 {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    Ok(())
}

impl PostgresResourceIdentityStore {
    pub fn create_stage3_session(
        &self,
        request: &CreateStage3SessionRequest,
    ) -> Result<CreateStage3SessionResult, Stage3StorageError> {
        validate_create_session(request)?;
        let resource_id = to_i64(request.session.resource_id)?;

        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client.transaction().map_err(map_postgres_error)?;
        lock_stage3_start_command(
            &mut transaction,
            &request.session.owner_id,
            &request.idempotency_key,
        )?;
        lock_stage3_generation_in_transaction(
            &mut transaction,
            &request.session.owner_id,
            request.session.resource_id,
            &request.session.source.subject,
        )?;

        let owned_resource = transaction
            .query_opt(
                "SELECT 1
                 FROM yichen_resource.catalogs c
                 JOIN yichen_resource.identities i
                   ON i.resource_id = $3 AND i.state = 'active'
                 CROSS JOIN LATERAL jsonb_array_elements(c.resources) resource
                 WHERE c.owner_id = $1
                   AND resource ->> 'entry_id' = $2
                   AND COALESCE(resource ->> 'resource_id', '') ~ '^[0-9]+$'
                   AND (resource ->> 'resource_id')::bigint = $3
                 LIMIT 1",
                &[
                    &request.session.owner_id,
                    &request.session.source.entry_id,
                    &resource_id,
                ],
            )
            .map_err(map_postgres_error)?;
        if owned_resource.is_none() {
            return Err(error(Stage3StorageErrorKind::NotFound));
        }

        // Short-lived acquisition references and credential rotations are not
        // source drift. A materially different active source must still pass
        // through the typed/common stale adapter before a new session starts.
        let active_source = transaction
            .query_opt(
                LOCK_STAGE3_ACTIVE_SOURCE_SQL,
                &[
                    &request.session.owner_id,
                    &resource_id,
                    &stage3_subject_columns(&request.session.source.subject).0,
                    &stage3_subject_columns(&request.session.source.subject).1,
                ],
            )
            .map_err(map_postgres_error)?;
        if let Some(row) = active_source {
            let source = parse_json::<ResourceStage3SourceRef>(row.get("source_payload"))?;
            if source.source_fence_sha256 != row.get::<_, String>("source_fence_sha256") {
                return Err(error(Stage3StorageErrorKind::StorageIntegrity));
            }
            if !stage3_material_source_matches(&source, &request.session.source) {
                return Err(error(Stage3StorageErrorKind::RevisionConflict));
            }
        }

        let receipt = transaction
            .query_opt(
                "SELECT request_fingerprint_sha256, identity_epoch, session_id,
                        session_payload, created_at_unix_ms, expires_at_unix_ms,
                        retired_at_unix_ms, updated_at_unix_ms
                 FROM yichen_resource.resource_stage3_start_command_receipts
                 WHERE owner_id = $1 AND command_key = $2",
                &[&request.session.owner_id, &request.idempotency_key],
            )
            .map_err(map_postgres_error)?;
        let mut next_identity_epoch = request.session.created_at_unix_ms;
        if let Some(row) = receipt {
            let receipt_session_id: String = row.get("session_id");
            let receipt_session = parse_json::<ResourceStage3Session>(row.get("session_payload"))?;
            let receipt_fingerprint: Option<String> = row.get("request_fingerprint_sha256");
            let receipt_identity_epoch = from_i64(row.get("identity_epoch"))?;
            let receipt_created_at = from_i64(row.get("created_at_unix_ms"))?;
            let receipt_expires_at = from_i64(row.get("expires_at_unix_ms"))?;
            let receipt_retired_at = row
                .get::<_, Option<i64>>("retired_at_unix_ms")
                .map(from_i64)
                .transpose()?;
            let receipt_updated_at = from_i64(row.get("updated_at_unix_ms"))?;
            receipt_session
                .validate()
                .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
            if receipt_session.owner_id != request.session.owner_id
                || receipt_session.session_id != receipt_session_id
                || receipt_identity_epoch == 0
                || receipt_created_at == 0
                || receipt_expires_at <= receipt_created_at
                || receipt_updated_at < receipt_created_at
                || receipt_retired_at.is_some_and(|retired| retired < receipt_created_at)
            {
                return Err(error(Stage3StorageErrorKind::StorageIntegrity));
            }
            let live = transaction
                .query_opt(
                    "SELECT session_payload, state, revision
                     FROM yichen_resource.resource_stage3_sessions
                     WHERE owner_id = $1 AND session_id = $2
                     FOR UPDATE",
                    &[&request.session.owner_id, &receipt_session_id],
                )
                .map_err(map_postgres_error)?
                .map(|live| {
                    let session = parse_json::<ResourceStage3Session>(live.get("session_payload"))?;
                    validate_loaded_session(&session, live.get("state"), live.get("revision"))?;
                    Ok(session)
                })
                .transpose()?;
            let live_nonterminal = live
                .as_ref()
                .is_some_and(|session| is_stage3_resumable_state(session.state));
            let receipt_is_live = request.session.created_at_unix_ms < receipt_expires_at;
            if live_nonterminal || receipt_is_live {
                if receipt_fingerprint
                    .as_deref()
                    .is_some_and(|fingerprint| fingerprint != request.request_fingerprint_sha256)
                    || receipt_fingerprint.is_none()
                        && compute_stage3_start_request_fingerprint(&receipt_session)?
                            != request.request_fingerprint_sha256
                {
                    return Err(error(Stage3StorageErrorKind::RevisionConflict));
                }
                let replay = match live {
                    Some(session) if receipt_retired_at.is_none() => {
                        let replay_payload = json_value(&session)?;
                        let replay_expires_at = if is_stage3_resumable_state(session.state) {
                            receipt_expires_at.max(request.receipt_expires_at_unix_ms)
                        } else {
                            receipt_expires_at
                        };
                        let updated = transaction
                            .execute(
                                "UPDATE yichen_resource.resource_stage3_start_command_receipts
                                 SET request_fingerprint_sha256 = $1, session_payload = $2,
                                     expires_at_unix_ms = $3, updated_at_unix_ms = $4
                                 WHERE owner_id = $5 AND command_key = $6
                                   AND session_id = $7 AND identity_epoch = $8",
                                &[
                                    &request.request_fingerprint_sha256,
                                    &replay_payload,
                                    &to_i64(replay_expires_at)?,
                                    &to_i64(request.session.created_at_unix_ms)?,
                                    &request.session.owner_id,
                                    &request.idempotency_key,
                                    &receipt_session_id,
                                    &to_i64(receipt_identity_epoch)?,
                                ],
                            )
                            .map_err(map_postgres_error)?;
                        if updated != 1 {
                            return Err(error(Stage3StorageErrorKind::RevisionConflict));
                        }
                        CreateStage3SessionResult {
                            session,
                            disposition: CreateStage3SessionDisposition::LiveReplay,
                        }
                    }
                    None if receipt_retired_at.is_some() => {
                        require_stage3_cleanup_tombstone(
                            &mut transaction,
                            &request.session.owner_id,
                            &receipt_session_id,
                        )?;
                        CreateStage3SessionResult {
                            session: receipt_session,
                            disposition: CreateStage3SessionDisposition::RetiredReplay,
                        }
                    }
                    _ => return Err(error(Stage3StorageErrorKind::StorageIntegrity)),
                };
                transaction.commit().map_err(map_postgres_error)?;
                return Ok(replay);
            }
            if live.is_none() {
                if receipt_retired_at.is_none() {
                    return Err(error(Stage3StorageErrorKind::StorageIntegrity));
                }
                require_stage3_cleanup_tombstone(
                    &mut transaction,
                    &request.session.owner_id,
                    &receipt_session_id,
                )?;
            }
            next_identity_epoch = receipt_identity_epoch
                .checked_add(1)
                .map(|next| next.max(request.session.created_at_unix_ms))
                .ok_or_else(|| error(Stage3StorageErrorKind::StorageIntegrity))?;
        }

        let generation = next_stage3_generation_in_transaction(
            &mut transaction,
            &request.session.owner_id,
            request.session.resource_id,
            &request.session.source.subject,
        )?;
        let mut allocated_session = request.session.clone();
        let (session_id, instance_idempotency_key) = allocate_stage3_start_identity(
            &request.session.session_id,
            next_identity_epoch,
            &request.identity_nonce,
        )?;
        allocated_session.session_id = session_id;
        allocated_session.generation = generation;
        allocated_session
            .validate()
            .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
        let session_payload = json_value(&allocated_session)?;
        let source_payload = json_value(&allocated_session.source)?;
        let (subject_kind, item_id) = stage3_subject_columns(&allocated_session.source.subject);
        let generation = to_i64(allocated_session.generation)?;
        let operation_ordinal = to_i64(allocated_session.operation_ordinal)?;
        let revision = to_i64(allocated_session.revision)?;
        let created_at = to_i64(allocated_session.created_at_unix_ms)?;
        let updated_at = to_i64(allocated_session.updated_at_unix_ms)?;
        let state = enum_text(allocated_session.state)?;

        // The nonce-bearing identity is never intentionally reused. The
        // cleanup lock and tombstone check still close the improbable collision
        // and the cross-table create/quarantine ABA race.
        lock_stage3_artifact_cleanup_session(
            &mut transaction,
            &allocated_session.owner_id,
            &allocated_session.session_id,
        )?;
        if transaction
            .query_opt(
                "SELECT 1
                 FROM yichen_resource.resource_stage3_artifact_cleanup_queue
                 WHERE owner_id = $1 AND session_id = $2
                 FOR UPDATE",
                &[&allocated_session.owner_id, &allocated_session.session_id],
            )
            .map_err(map_postgres_error)?
            .is_some()
        {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }

        transaction
            .execute(
                "INSERT INTO yichen_resource.resource_stage3_sessions(
                    session_id, owner_id, workspace_id, resource_id, subject_kind, item_id, generation,
                    source_fence_sha256, source_payload, session_payload, state,
                    operation_ordinal, revision, idempotency_key,
                    created_at_unix_ms, updated_at_unix_ms
                 ) VALUES (
                    $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16
                 )",
                &[
                    &allocated_session.session_id,
                    &allocated_session.owner_id,
                    &allocated_session.workspace_id,
                    &resource_id,
                    &subject_kind,
                    &item_id,
                    &generation,
                    &allocated_session.source.source_fence_sha256,
                    &source_payload,
                    &session_payload,
                    &state,
                    &operation_ordinal,
                    &revision,
                    &instance_idempotency_key,
                    &created_at,
                    &updated_at,
                ],
            )
            .map_err(map_postgres_error)?;
        transaction
            .execute(
                "INSERT INTO yichen_resource.resource_stage3_start_command_receipts(
                    owner_id, command_key, request_fingerprint_sha256, identity_epoch,
                    session_id, session_payload, created_at_unix_ms, expires_at_unix_ms,
                    retired_at_unix_ms, updated_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULL, $7)
                 ON CONFLICT (owner_id, command_key) DO UPDATE
                 SET request_fingerprint_sha256 = EXCLUDED.request_fingerprint_sha256,
                     identity_epoch = EXCLUDED.identity_epoch,
                     session_id = EXCLUDED.session_id,
                     session_payload = EXCLUDED.session_payload,
                     created_at_unix_ms = EXCLUDED.created_at_unix_ms,
                     expires_at_unix_ms = EXCLUDED.expires_at_unix_ms,
                     retired_at_unix_ms = NULL,
                     updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                &[
                    &allocated_session.owner_id,
                    &request.idempotency_key,
                    &request.request_fingerprint_sha256,
                    &to_i64(next_identity_epoch)?,
                    &allocated_session.session_id,
                    &session_payload,
                    &created_at,
                    &to_i64(request.receipt_expires_at_unix_ms)?,
                ],
            )
            .map_err(map_postgres_error)?;
        transaction.commit().map_err(map_postgres_error)?;
        Ok(CreateStage3SessionResult {
            session: allocated_session,
            disposition: CreateStage3SessionDisposition::Created,
        })
    }

    pub fn load_stage3_session(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> Result<ResourceStage3Session, Stage3StorageError> {
        validate_id(owner_id)?;
        validate_id(session_id)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let row = client
            .query_opt(
                "SELECT session_payload, state, revision, subject_kind, item_id
                 FROM yichen_resource.resource_stage3_sessions
                 WHERE owner_id = $1 AND session_id = $2",
                &[&owner_id, &session_id],
            )
            .map_err(map_postgres_error)?
            .ok_or_else(|| error(Stage3StorageErrorKind::NotFound))?;
        let session = parse_json::<ResourceStage3Session>(row.get("session_payload"))?;
        validate_loaded_session(&session, row.get("state"), row.get("revision"))?;
        let (subject_kind, item_id) = stage3_subject_columns(&session.source.subject);
        if subject_kind != row.get::<_, String>("subject_kind")
            || item_id != row.get::<_, Option<String>>("item_id").as_deref()
        {
            return Err(error(Stage3StorageErrorKind::StorageIntegrity));
        }
        Ok(session)
    }

    pub fn claim_stage3_artifact_cleanups(
        &self,
        owner_id: &str,
        worker_id: &str,
        claim_token: &str,
        limit: u32,
        now_unix_ms: u64,
        lease_expires_at_unix_ms: u64,
    ) -> Result<Vec<Stage3ArtifactCleanupClaim>, Stage3StorageError> {
        for value in [owner_id, worker_id, claim_token] {
            validate_id(value)?;
        }
        if limit == 0
            || limit > RESOURCE_STAGE3_ARTIFACT_CLEANUP_CLAIM_LIMIT_MAX
            || now_unix_ms == 0
            || lease_expires_at_unix_ms <= now_unix_ms
            || lease_expires_at_unix_ms.saturating_sub(now_unix_ms)
                > RESOURCE_STAGE3_ARTIFACT_CLEANUP_LEASE_MS_MAX
        {
            return Err(error(Stage3StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let rows = client
            .query(
                CLAIM_STAGE3_ARTIFACT_CLEANUPS_SQL,
                &[
                    &owner_id,
                    &worker_id,
                    &claim_token,
                    &to_i64(now_unix_ms)?,
                    &to_i64(lease_expires_at_unix_ms)?,
                    &i64::from(limit),
                ],
            )
            .map_err(map_postgres_error)?;
        rows.into_iter()
            .map(|row| {
                let authority = Stage3ArtifactCleanupAuthority {
                    owner_id: row.get("owner_id"),
                    session_id: row.get("session_id"),
                    worker_id: row.get("claim_worker_id"),
                    claim_token: row.get("claim_token"),
                    claim_epoch: from_i64(row.get("claim_epoch"))?,
                    claim_expires_at_unix_ms: from_i64(row.get("claim_expires_at_unix_ms"))?,
                };
                let claim = Stage3ArtifactCleanupClaim {
                    authority,
                    resource_id: from_i64(row.get("resource_id"))?,
                    generation: from_i64(row.get("generation"))?,
                    source_fence_sha256: row.get("source_fence_sha256"),
                    quarantine_id: from_i64(row.get("quarantine_id"))?,
                    attempt_count: from_i64(row.get("attempt_count"))?,
                };
                if claim.authority.owner_id != owner_id
                    || claim.authority.worker_id != worker_id
                    || claim.authority.claim_token != claim_token
                    || claim.authority.claim_expires_at_unix_ms != lease_expires_at_unix_ms
                    || validate_stage3_artifact_cleanup_claim(&claim, now_unix_ms).is_err()
                {
                    return Err(error(Stage3StorageErrorKind::StorageIntegrity));
                }
                Ok(claim)
            })
            .collect()
    }

    /// Re-reads the exact durable tombstone immediately before filesystem IO.
    /// The permanent tombstone blocks session-id reuse; this full fence also
    /// prevents a corrupted or superseded claim from choosing a directory.
    pub fn verify_stage3_artifact_cleanup_claim(
        &self,
        claim: &Stage3ArtifactCleanupClaim,
        now_unix_ms: u64,
    ) -> Result<(), Stage3StorageError> {
        validate_stage3_artifact_cleanup_claim(claim, now_unix_ms)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let matched = client
            .query_opt(
                VERIFY_STAGE3_ARTIFACT_CLEANUP_CLAIM_SQL,
                &[
                    &claim.authority.owner_id,
                    &claim.authority.session_id,
                    &to_i64(claim.resource_id)?,
                    &to_i64(claim.generation)?,
                    &claim.source_fence_sha256,
                    &to_i64(claim.quarantine_id)?,
                    &claim.authority.worker_id,
                    &claim.authority.claim_token,
                    &to_i64(claim.authority.claim_epoch)?,
                    &to_i64(claim.authority.claim_expires_at_unix_ms)?,
                    &to_i64(now_unix_ms)?,
                ],
            )
            .map_err(map_postgres_error)?;
        if matched.is_none() {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        Ok(())
    }

    pub fn ack_stage3_artifact_cleanup(
        &self,
        authority: &Stage3ArtifactCleanupAuthority,
        now_unix_ms: u64,
    ) -> Result<(), Stage3StorageError> {
        validate_stage3_artifact_cleanup_authority(authority, now_unix_ms)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let changed = client
            .execute(
                ACK_STAGE3_ARTIFACT_CLEANUP_SQL,
                &[
                    &to_i64(now_unix_ms)?,
                    &authority.owner_id,
                    &authority.session_id,
                    &authority.worker_id,
                    &authority.claim_token,
                    &to_i64(authority.claim_epoch)?,
                    &to_i64(authority.claim_expires_at_unix_ms)?,
                ],
            )
            .map_err(map_postgres_error)?;
        if changed != 1 {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        Ok(())
    }

    pub fn release_stage3_artifact_cleanup(
        &self,
        authority: &Stage3ArtifactCleanupAuthority,
        error_code: &str,
        now_unix_ms: u64,
        retry_at_unix_ms: u64,
    ) -> Result<(), Stage3StorageError> {
        validate_stage3_artifact_cleanup_authority(authority, now_unix_ms)?;
        validate_id(error_code)?;
        if now_unix_ms == 0 || retry_at_unix_ms <= now_unix_ms {
            return Err(error(Stage3StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let changed = client
            .execute(
                RELEASE_STAGE3_ARTIFACT_CLEANUP_SQL,
                &[
                    &to_i64(retry_at_unix_ms)?,
                    &error_code,
                    &to_i64(now_unix_ms)?,
                    &authority.owner_id,
                    &authority.session_id,
                    &authority.worker_id,
                    &authority.claim_token,
                    &to_i64(authority.claim_epoch)?,
                    &to_i64(authority.claim_expires_at_unix_ms)?,
                ],
            )
            .map_err(map_postgres_error)?;
        if changed != 1 {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        Ok(())
    }

    pub fn compact_stage3_receipts_and_cleanup_tombstones(
        &self,
        owner_id: &str,
        now_unix_ms: u64,
        limit: u32,
    ) -> Result<Stage3MaintenanceCompactionResult, Stage3StorageError> {
        validate_id(owner_id)?;
        if now_unix_ms == 0
            || limit == 0
            || limit > RESOURCE_STAGE3_MAINTENANCE_COMPACTION_LIMIT_MAX
            || RESOURCE_STAGE3_CLEANUP_TOMBSTONE_RETENTION_MS
                <= RESOURCE_STAGE3_START_RECEIPT_TTL_MS
        {
            return Err(error(Stage3StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client.transaction().map_err(map_postgres_error)?;
        let receipt_rows = transaction
            .query(
                COMPACT_STAGE3_START_RECEIPTS_SQL,
                &[&owner_id, &to_i64(now_unix_ms)?, &i64::from(limit)],
            )
            .map_err(map_postgres_error)?;
        let tombstone_cutoff =
            now_unix_ms.saturating_sub(RESOURCE_STAGE3_CLEANUP_TOMBSTONE_RETENTION_MS);
        let tombstone_rows = if tombstone_cutoff == 0 {
            Vec::new()
        } else {
            transaction
                .query(
                    COMPACT_STAGE3_CLEANUP_TOMBSTONES_SQL,
                    &[&owner_id, &to_i64(tombstone_cutoff)?, &i64::from(limit)],
                )
                .map_err(map_postgres_error)?
        };
        transaction.commit().map_err(map_postgres_error)?;
        Ok(Stage3MaintenanceCompactionResult {
            receipts_removed: receipt_rows.len() as u64,
            cleanup_tombstones_removed: tombstone_rows.len() as u64,
        })
    }

    pub fn claim_next_stage3_execution(
        &self,
        request: &ClaimStage3ExecutionRequest,
    ) -> Result<Option<Stage3ExecutionClaim>, Stage3StorageError> {
        validate_execution_claim_request(request)?;
        let now_unix_ms = to_i64(request.now_unix_ms)?;
        let lease_expires_at_unix_ms = to_i64(request.lease_expires_at_unix_ms)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client.transaction().map_err(map_postgres_error)?;

        // The row lock is acquired before validation, but no execution
        // authority is written until the complete typed payload and every
        // relational mirror agree. A permanently malformed head is removed
        // from the runnable set in the same transaction and the ordered scan
        // continues, so it cannot monopolize the owner queue.
        let candidate = scan_stage3_execution_candidates(|| {
            let Some(row) = transaction
                .query_opt(
                    CLAIM_NEXT_STAGE3_EXECUTION_SQL,
                    &[&request.owner_id, &now_unix_ms],
                )
                .map_err(map_postgres_error)?
            else {
                return Ok(None);
            };
            let mirrors = Stage3SessionRowMirrors::from_row(&row);
            let raw_execution_epoch: i64 = row.get("execution_epoch");
            match parse_stage3_execution_candidate(&row, &request.owner_id, &mirrors, now_unix_ms) {
                Ok((session, execution_epoch, resume_attempt_count)) => Ok(Some(
                    Stage3ExecutionCandidateScan::Claim(ValidatedStage3ExecutionCandidate {
                        session,
                        mirrors,
                        execution_epoch,
                        resume_attempt_count,
                    }),
                )),
                Err(candidate_error) if stage3_claim_error_is_permanent(&candidate_error) => {
                    quarantine_stage3_execution_candidate(
                        &mut transaction,
                        &mirrors,
                        raw_execution_epoch,
                        now_unix_ms,
                    )?;
                    Ok(Some(Stage3ExecutionCandidateScan::Quarantined))
                }
                Err(candidate_error) => Err(candidate_error),
            }
        })?;

        if let Some(candidate) = candidate {
            let leased = transaction
                .query_opt(
                    LEASE_STAGE3_EXECUTION_CANDIDATE_SQL,
                    &[
                        &request.worker_id,
                        &request.execution_token,
                        &lease_expires_at_unix_ms,
                        &request.owner_id,
                        &candidate.mirrors.session_id,
                        &candidate.mirrors.state,
                        &candidate.mirrors.revision,
                        &candidate.execution_epoch,
                        &candidate.resume_attempt_count,
                        &now_unix_ms,
                    ],
                )
                .map_err(map_postgres_error)?
                .ok_or_else(|| error(Stage3StorageErrorKind::RevisionConflict))?;
            let claim = stage3_execution_claim_from_lease_row(&leased, request, candidate.session)?;
            transaction.commit().map_err(map_postgres_error)?;
            return Ok(Some(claim));
        }

        // A resident owner pump retries after its normal idle interval. The
        // bound prevents one transaction from holding an arbitrary number of
        // quarantined rows while still guaranteeing monotonic queue progress.
        transaction.commit().map_err(map_postgres_error)?;
        Ok(None)
    }

    pub fn renew_stage3_execution(
        &self,
        authority: &Stage3ExecutionAuthority,
        now_unix_ms: u64,
        lease_expires_at_unix_ms: u64,
    ) -> Result<Stage3ExecutionAuthority, Stage3StorageError> {
        validate_execution_authority(authority, now_unix_ms)?;
        if lease_expires_at_unix_ms <= now_unix_ms {
            return Err(error(Stage3StorageErrorKind::InvalidInput));
        }
        let now_unix_ms = to_i64(now_unix_ms)?;
        let lease_expires_at_unix_ms = to_i64(lease_expires_at_unix_ms)?;
        let execution_epoch = to_i64(authority.execution_epoch)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let renewed = client
            .execute(
                RENEW_STAGE3_EXECUTION_SQL,
                &[
                    &lease_expires_at_unix_ms,
                    &authority.owner_id,
                    &authority.session_id,
                    &authority.worker_id,
                    &authority.execution_token,
                    &execution_epoch,
                    &now_unix_ms,
                ],
            )
            .map_err(map_postgres_error)?;
        if renewed != 1 {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        let mut renewed = authority.clone();
        renewed.lease_expires_at_unix_ms = u64::try_from(lease_expires_at_unix_ms)
            .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
        Ok(renewed)
    }

    pub fn release_stage3_execution(
        &self,
        request: &ReleaseStage3ExecutionRequest,
    ) -> Result<(), Stage3StorageError> {
        validate_execution_release_request(request)?;
        let now_unix_ms = to_i64(request.now_unix_ms)?;
        let resume_not_before_unix_ms = to_nonnegative_i64(request.resume_not_before_unix_ms)?;
        let execution_epoch = to_i64(request.authority.execution_epoch)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let released = client
            .execute(
                RELEASE_STAGE3_EXECUTION_SQL,
                &[
                    &resume_not_before_unix_ms,
                    &request.reset_attempt_count,
                    &request.authority.owner_id,
                    &request.authority.session_id,
                    &request.authority.worker_id,
                    &request.authority.execution_token,
                    &execution_epoch,
                    &now_unix_ms,
                ],
            )
            .map_err(map_postgres_error)?;
        if released != 1 {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        Ok(())
    }

    pub fn list_stage3_resumable_sessions(
        &self,
        owner_id: &str,
        limit: u32,
    ) -> Result<Vec<ResourceStage3Session>, Stage3StorageError> {
        validate_resumable_session_list_request(owner_id, limit)?;
        let limit = i64::from(limit);
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let rows = client
            .query(LIST_STAGE3_RESUMABLE_SESSIONS_SQL, &[&owner_id, &limit])
            .map_err(map_postgres_error)?;
        rows.into_iter()
            .map(|row| {
                let mirrors = Stage3SessionRowMirrors::from_row(&row);
                let session = parse_json::<ResourceStage3Session>(row.get("session_payload"))?;
                validate_loaded_resumable_session(&session, owner_id, &mirrors)?;
                Ok(session)
            })
            .collect()
    }

    pub fn compare_and_swap_stage3_session(
        &self,
        expected_revision: u64,
        next: &ResourceStage3Session,
    ) -> Result<ResourceStage3Session, Stage3StorageError> {
        validate_stage3_session_compare_and_swap(expected_revision, next)?;
        let next_payload = json_value(next)?;
        let next_state = enum_text(next.state)?;
        let operation_ordinal = to_i64(next.operation_ordinal)?;
        let next_revision = to_i64(next.revision)?;
        let expected_revision = to_i64(expected_revision)?;
        let updated_at = to_i64(next.updated_at_unix_ms)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client.transaction().map_err(map_postgres_error)?;
        let row = transaction
            .query_opt(
                "SELECT session_payload FROM yichen_resource.resource_stage3_sessions
                 WHERE owner_id = $1 AND session_id = $2 AND revision = $3
                 FOR UPDATE",
                &[&next.owner_id, &next.session_id, &expected_revision],
            )
            .map_err(map_postgres_error)?
            .ok_or_else(|| error(Stage3StorageErrorKind::RevisionConflict))?;
        let current = parse_json::<ResourceStage3Session>(row.get("session_payload"))?;
        validate_stage3_session_immutable_transition(&current, next)?;
        let updated = transaction
            .execute(
                "UPDATE yichen_resource.resource_stage3_sessions
                 SET session_payload = $1, state = $2, operation_ordinal = $3,
                     revision = $4, updated_at_unix_ms = $5,
                     execution_worker_id = NULL, execution_token = NULL,
                     execution_lease_expires_at_unix_ms = NULL,
                     resume_not_before_unix_ms = $5, resume_attempt_count = 0
                 WHERE owner_id = $6 AND session_id = $7 AND revision = $8",
                &[
                    &next_payload,
                    &next_state,
                    &operation_ordinal,
                    &next_revision,
                    &updated_at,
                    &next.owner_id,
                    &next.session_id,
                    &expected_revision,
                ],
            )
            .map_err(map_postgres_error)?;
        if updated != 1 {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        refresh_stage3_start_receipt(&mut transaction, next)?;
        transaction.commit().map_err(map_postgres_error)?;
        Ok(next.clone())
    }

    pub fn compare_and_swap_claimed_stage3_session(
        &self,
        authority: &Stage3ExecutionAuthority,
        now_unix_ms: u64,
        expected_revision: u64,
        next: &ResourceStage3Session,
    ) -> Result<ResourceStage3Session, Stage3StorageError> {
        validate_execution_authority(authority, now_unix_ms)?;
        validate_stage3_session_compare_and_swap(expected_revision, next)?;
        if authority.owner_id != next.owner_id || authority.session_id != next.session_id {
            return Err(error(Stage3StorageErrorKind::InvalidInput));
        }
        let next_payload = json_value(next)?;
        let next_state = enum_text(next.state)?;
        let operation_ordinal = to_i64(next.operation_ordinal)?;
        let next_revision = to_i64(next.revision)?;
        let expected_revision = to_i64(expected_revision)?;
        let updated_at = to_i64(next.updated_at_unix_ms)?;
        let execution_epoch = to_i64(authority.execution_epoch)?;
        let now_unix_ms = to_i64(now_unix_ms)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client.transaction().map_err(map_postgres_error)?;
        let row = transaction
            .query_opt(
                "SELECT session_payload
                 FROM yichen_resource.resource_stage3_sessions
                 WHERE owner_id = $1 AND session_id = $2 AND revision = $3
                   AND execution_worker_id = $4 AND execution_token = $5
                   AND execution_epoch = $6
                   AND execution_lease_expires_at_unix_ms >= $7
                 FOR UPDATE",
                &[
                    &next.owner_id,
                    &next.session_id,
                    &expected_revision,
                    &authority.worker_id,
                    &authority.execution_token,
                    &execution_epoch,
                    &now_unix_ms,
                ],
            )
            .map_err(map_postgres_error)?
            .ok_or_else(|| error(Stage3StorageErrorKind::RevisionConflict))?;
        let current = parse_json::<ResourceStage3Session>(row.get("session_payload"))?;
        validate_stage3_session_immutable_transition(&current, next)?;
        let updated = transaction
            .execute(
                "UPDATE yichen_resource.resource_stage3_sessions
                 SET session_payload = $1, state = $2, operation_ordinal = $3,
                     revision = $4, updated_at_unix_ms = $5,
                     execution_worker_id = NULL, execution_token = NULL,
                     execution_lease_expires_at_unix_ms = NULL,
                     resume_not_before_unix_ms = $5, resume_attempt_count = 0
                 WHERE owner_id = $6 AND session_id = $7 AND revision = $8
                   AND execution_worker_id = $9 AND execution_token = $10
                   AND execution_epoch = $11
                   AND execution_lease_expires_at_unix_ms >= $12",
                &[
                    &next_payload,
                    &next_state,
                    &operation_ordinal,
                    &next_revision,
                    &updated_at,
                    &next.owner_id,
                    &next.session_id,
                    &expected_revision,
                    &authority.worker_id,
                    &authority.execution_token,
                    &execution_epoch,
                    &now_unix_ms,
                ],
            )
            .map_err(map_postgres_error)?;
        if updated != 1 {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        refresh_stage3_start_receipt(&mut transaction, next)?;
        transaction.commit().map_err(map_postgres_error)?;
        Ok(next.clone())
    }

    pub fn stage_stage3_pre_review_materials(
        &self,
        request: &Stage3PreReviewMaterialStagingRequest,
    ) -> Result<Stage3PreReviewMaterialStagingReceipt, Stage3StorageError> {
        self.stage_stage3_pre_review_materials_inner(request, None)
    }

    pub fn stage_stage3_pre_review_materials_claimed(
        &self,
        request: &Stage3PreReviewMaterialStagingRequest,
        authority: &Stage3ExecutionAuthority,
        now_unix_ms: u64,
    ) -> Result<Stage3PreReviewMaterialStagingReceipt, Stage3StorageError> {
        validate_execution_authority(authority, now_unix_ms)?;
        self.stage_stage3_pre_review_materials_inner(request, Some((authority, now_unix_ms)))
    }

    fn stage_stage3_pre_review_materials_inner(
        &self,
        request: &Stage3PreReviewMaterialStagingRequest,
        authority: Option<(&Stage3ExecutionAuthority, u64)>,
    ) -> Result<Stage3PreReviewMaterialStagingReceipt, Stage3StorageError> {
        validate_pre_review_material_staging(request)?;
        let owner_id = request.analyzing_session.owner_id.as_str();
        let session_id = request.analyzing_session.session_id.as_str();
        if authority.is_some_and(|(authority, _)| {
            authority.owner_id != owner_id || authority.session_id != session_id
        }) {
            return Err(error(Stage3StorageErrorKind::InvalidInput));
        }

        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client.transaction().map_err(map_postgres_error)?;
        let current_row = transaction
            .query_opt(
                "SELECT session_payload, state, revision, source_fence_sha256,
                        execution_worker_id, execution_token, execution_epoch,
                        execution_lease_expires_at_unix_ms
                 FROM yichen_resource.resource_stage3_sessions
                 WHERE owner_id = $1 AND session_id = $2
                 FOR UPDATE",
                &[&owner_id, &session_id],
            )
            .map_err(map_postgres_error)?
            .ok_or_else(|| error(Stage3StorageErrorKind::NotFound))?;
        let current = parse_json::<ResourceStage3Session>(current_row.get("session_payload"))?;
        validate_loaded_session(
            &current,
            current_row.get("state"),
            current_row.get("revision"),
        )?;
        let stored_fence: String = current_row.get("source_fence_sha256");
        if current.revision != request.expected_session_revision
            || current.state != ResourceStage3SessionState::Analyzing
            || current != request.analyzing_session
            || current.source.source_fence_sha256 != stored_fence
        {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        if let Some((authority, now_unix_ms)) = authority {
            validate_execution_row_authority(&current_row, authority, now_unix_ms)?;
        }

        insert_or_verify_stage3_materials(
            &mut transaction,
            &request.analyzing_session,
            &request.artifacts,
            &request.nodes,
        )?;
        transaction.commit().map_err(map_postgres_error)?;
        Ok(Stage3PreReviewMaterialStagingReceipt {
            session_id: request.analyzing_session.session_id.clone(),
            generation: request.analyzing_session.generation,
            source_fence_sha256: request.analyzing_session.source.source_fence_sha256.clone(),
            artifact_count: request.artifacts.len() as u64,
            node_count: request.nodes.len() as u64,
        })
    }

    pub fn commit_stage3_candidate_for_review(
        &self,
        request: &CommitStage3CandidateRequest,
    ) -> Result<Stage3ReviewCandidate, Stage3StorageError> {
        self.commit_stage3_candidate_for_review_inner(request, None)
    }

    pub fn commit_stage3_candidate_for_review_claimed(
        &self,
        request: &CommitStage3CandidateRequest,
        authority: &Stage3ExecutionAuthority,
        now_unix_ms: u64,
    ) -> Result<Stage3ReviewCandidate, Stage3StorageError> {
        validate_execution_authority(authority, now_unix_ms)?;
        self.commit_stage3_candidate_for_review_inner(request, Some((authority, now_unix_ms)))
    }

    fn commit_stage3_candidate_for_review_inner(
        &self,
        request: &CommitStage3CandidateRequest,
        authority: Option<(&Stage3ExecutionAuthority, u64)>,
    ) -> Result<Stage3ReviewCandidate, Stage3StorageError> {
        validate_candidate_commit(request)?;
        let owner_id = request.ready_session.owner_id.as_str();
        let session_id = request.ready_session.session_id.as_str();
        if authority.is_some_and(|(authority, _)| {
            authority.owner_id != owner_id || authority.session_id != session_id
        }) {
            return Err(error(Stage3StorageErrorKind::InvalidInput));
        }
        let expected_revision = to_i64(request.expected_session_revision)?;
        let next_revision = to_i64(request.ready_session.revision)?;
        let operation_ordinal = to_i64(request.ready_session.operation_ordinal)?;
        let updated_at = to_i64(request.ready_session.updated_at_unix_ms)?;
        let generation = to_i64(request.ready_session.generation)?;
        let ready_state = enum_text(request.ready_session.state)?;
        let candidate_state = enum_text(request.candidate.state)?;
        let ready_payload = json_value(&request.ready_session)?;
        let candidate_payload = json_value(&request.candidate)?;
        let pending_payload = json_value(&request.pending)?;

        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client.transaction().map_err(map_postgres_error)?;
        let current_row = transaction
            .query_opt(
                "SELECT session_payload, state, revision, source_fence_sha256,
                        execution_worker_id, execution_token, execution_epoch,
                        execution_lease_expires_at_unix_ms
                 FROM yichen_resource.resource_stage3_sessions
                 WHERE owner_id = $1 AND session_id = $2
                 FOR UPDATE",
                &[&owner_id, &session_id],
            )
            .map_err(map_postgres_error)?
            .ok_or_else(|| error(Stage3StorageErrorKind::NotFound))?;
        let current = parse_json::<ResourceStage3Session>(current_row.get("session_payload"))?;
        validate_loaded_session(
            &current,
            current_row.get("state"),
            current_row.get("revision"),
        )?;
        let stored_fence: String = current_row.get("source_fence_sha256");
        if current.revision != request.expected_session_revision
            || current.state != ResourceStage3SessionState::Validating
            || current.owner_id != request.ready_session.owner_id
            || current.resource_id != request.ready_session.resource_id
            || current.generation != request.ready_session.generation
            || current.source.source_fence_sha256 != stored_fence
            || current.source != request.ready_session.source
        {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        if let Some((authority, now_unix_ms)) = authority {
            validate_execution_row_authority(&current_row, authority, now_unix_ms)?;
        }

        insert_or_verify_stage3_materials(
            &mut transaction,
            &request.ready_session,
            &request.artifacts,
            &request.nodes,
        )?;
        transaction
            .execute(
                "INSERT INTO yichen_resource.resource_stage3_candidates(
                    candidate_id, session_id, generation, manifest_sha256,
                    state, candidate_payload, created_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7)",
                &[
                    &request.candidate.candidate_id,
                    &request.candidate.session_id,
                    &generation,
                    &request.candidate.manifest_sha256,
                    &candidate_state,
                    &candidate_payload,
                    &to_i64(request.candidate.created_at_unix_ms)?,
                ],
            )
            .map_err(map_postgres_error)?;
        transaction
            .execute(
                "INSERT INTO yichen_resource.resource_stage3_reviews(
                    pending_id, candidate_id, owner_id, state, pending_payload,
                    decision_payload, created_at_unix_ms, updated_at_unix_ms
                 ) VALUES ($1, $2, $3, 'pending', $4, NULL, $5, $5)",
                &[
                    &request.pending.pending_id,
                    &request.pending.candidate_id,
                    &request.pending.owner_id,
                    &pending_payload,
                    &to_i64(request.pending.created_at_unix_ms)?,
                ],
            )
            .map_err(map_postgres_error)?;

        // The typed pending payload and the common review header become visible
        // together. The shared table owns review workflow; this table owns the
        // Stage 3 payload and its immutable candidate digest.
        let pipeline_id = request
            .ready_session
            .rag_pipeline
            .as_ref()
            .map(|binding| binding.pipeline_id.clone());
        enqueue_resource_review_in_transaction(
            &mut transaction,
            &NewResourceReviewUnit {
                owner_id: request.pending.owner_id.clone(),
                resource_id: request.pending.resource_id,
                item_id: request
                    .ready_session
                    .source
                    .subject
                    .item_id()
                    .map(str::to_owned),
                stage: ResourceReviewStage::Stage3,
                payload_kind: ResourceReviewPayloadKind::Stage3Corpus,
                payload_ref: request.pending.pending_id.clone(),
                generation: request.pending.generation,
                classification_id: None,
                pipeline_id,
                source_fence_sha256: request.pending.source_fence_sha256.clone(),
                candidate_sha256: request.pending.candidate_manifest_sha256.clone(),
                pending_revision: 1,
                actor_id: request.ready_session.tool_package_id.clone(),
                created_at_unix_ms: request.pending.created_at_unix_ms,
            },
        )
        .map_err(map_resource_review_error)?;

        let updated = transaction
            .execute(
                "UPDATE yichen_resource.resource_stage3_sessions
                 SET session_payload = $1, state = $2, operation_ordinal = $3,
                     revision = $4, updated_at_unix_ms = $5,
                     execution_worker_id = NULL, execution_token = NULL,
                     execution_lease_expires_at_unix_ms = NULL,
                     resume_not_before_unix_ms = $5, resume_attempt_count = 0
                 WHERE owner_id = $6 AND session_id = $7 AND revision = $8
                   AND state = 'validating'",
                &[
                    &ready_payload,
                    &ready_state,
                    &operation_ordinal,
                    &next_revision,
                    &updated_at,
                    &owner_id,
                    &session_id,
                    &expected_revision,
                ],
            )
            .map_err(map_postgres_error)?;
        if updated != 1 {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        refresh_stage3_start_receipt(&mut transaction, &request.ready_session)?;
        transaction.commit().map_err(map_postgres_error)?;
        Ok(Stage3ReviewCandidate {
            pending: request.pending.clone(),
            candidate: request.candidate.clone(),
        })
    }

    pub fn load_stage3_review_candidate(
        &self,
        owner_id: &str,
        pending_id: &str,
    ) -> Result<Stage3ReviewCandidate, Stage3StorageError> {
        validate_id(owner_id)?;
        validate_id(pending_id)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let row = client
            .query_opt(
                "SELECT r.pending_payload, c.candidate_payload
                 FROM yichen_resource.resource_stage3_reviews r
                 JOIN yichen_resource.resource_stage3_candidates c
                   ON c.candidate_id = r.candidate_id
                 WHERE r.owner_id = $1 AND r.pending_id = $2",
                &[&owner_id, &pending_id],
            )
            .map_err(map_postgres_error)?
            .ok_or_else(|| error(Stage3StorageErrorKind::NotFound))?;
        let pending = parse_json(row.get("pending_payload"))?;
        let candidate = parse_json(row.get("candidate_payload"))?;
        validate_review_pair(&pending, &candidate)?;
        Ok(Stage3ReviewCandidate { pending, candidate })
    }

    pub fn mark_stage3_review_stale(
        &self,
        owner_id: &str,
        pending_id: &str,
        actor_id: &str,
        reason_code: &str,
        observed_source_fence_sha256: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<ResourceReviewHeader, Stage3StorageError> {
        self.mark_stage3_review_stale_inner(
            owner_id,
            pending_id,
            None,
            None,
            actor_id,
            reason_code,
            observed_source_fence_sha256,
            now_unix_ms,
        )
    }

    /// Mutation-coordinator entry point. Revision and source fences are
    /// verified while the common review row is locked, before the Stage 3
    /// session, review, or active corpus head is changed.
    #[allow(clippy::too_many_arguments)]
    pub fn mark_stage3_review_stale_at_revision(
        &self,
        owner_id: &str,
        pending_id: &str,
        expected_review_revision: u64,
        expected_source_fence_sha256: &str,
        actor_id: &str,
        reason_code: &str,
        observed_source_fence_sha256: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<ResourceReviewHeader, Stage3StorageError> {
        if expected_review_revision == 0
            || expected_source_fence_sha256.len() != 64
            || !expected_source_fence_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        {
            return Err(error(Stage3StorageErrorKind::InvalidInput));
        }
        self.mark_stage3_review_stale_inner(
            owner_id,
            pending_id,
            Some(expected_review_revision),
            Some(expected_source_fence_sha256),
            actor_id,
            reason_code,
            observed_source_fence_sha256,
            now_unix_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn mark_stage3_review_stale_inner(
        &self,
        owner_id: &str,
        pending_id: &str,
        expected_review_revision: Option<u64>,
        expected_source_fence_sha256: Option<&str>,
        actor_id: &str,
        reason_code: &str,
        observed_source_fence_sha256: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<ResourceReviewHeader, Stage3StorageError> {
        for value in [owner_id, pending_id, actor_id, reason_code] {
            validate_id(value)?;
        }
        if now_unix_ms == 0
            || observed_source_fence_sha256.is_some_and(|value| {
                value.len() != 64
                    || !value
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            })
        {
            return Err(error(Stage3StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client.transaction().map_err(map_postgres_error)?;
        let locked = lock_review(&mut transaction, owner_id, pending_id)?;
        let header = load_resource_review_header_by_payload_in_transaction(
            &mut transaction,
            owner_id,
            ResourceReviewPayloadKind::Stage3Corpus,
            pending_id,
        )
        .map_err(map_resource_review_error)?;
        if expected_source_fence_sha256
            .is_some_and(|expected| header.source_fence_sha256 != expected)
        {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        let session = lock_stage3_session(
            &mut transaction,
            owner_id,
            &locked.pair.candidate.session_id,
        )?;
        if locked.state == "stale"
            && header.state == ResourceReviewState::Stale
            && session.state == ResourceStage3SessionState::Stale
        {
            let (subject_kind, item_id) = stage3_subject_columns(&session.source.subject);
            if expected_review_revision
                .is_some_and(|expected| header.revision != expected.saturating_add(1))
            {
                return Err(error(Stage3StorageErrorKind::RevisionConflict));
            }
            transaction
                .execute(
                    DELETE_STAGE3_ACTIVE_HEAD_FOR_CANDIDATE_SQL,
                    &[
                        &owner_id,
                        &to_i64(session.resource_id)?,
                        &subject_kind,
                        &item_id,
                        &locked.pair.candidate.candidate_id,
                    ],
                )
                .map_err(map_postgres_error)?;
            transaction.commit().map_err(map_postgres_error)?;
            return Ok(header);
        }
        if expected_review_revision.is_some_and(|expected| header.revision != expected) {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        let published =
            locked.state == "published" && header.state == ResourceReviewState::Published;
        let pending = locked.state == "pending" && header.state == ResourceReviewState::Pending;
        if !(pending || published)
            || session.state != ResourceStage3SessionState::ReadyForReview
            || session.source.source_fence_sha256 != locked.pair.pending.source_fence_sha256
            || now_unix_ms < session.updated_at_unix_ms
            || now_unix_ms < header.updated_at_unix_ms
        {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        let mut stale_session = session.clone();
        stale_session.state = ResourceStage3SessionState::Stale;
        stale_session.operation_ordinal = stale_session
            .operation_ordinal
            .checked_add(1)
            .ok_or_else(|| error(Stage3StorageErrorKind::StorageIntegrity))?;
        stale_session.revision = stale_session
            .revision
            .checked_add(1)
            .ok_or_else(|| error(Stage3StorageErrorKind::StorageIntegrity))?;
        stale_session.last_error_code = Some(reason_code.to_owned());
        stale_session.updated_at_unix_ms = now_unix_ms;
        stale_session
            .validate()
            .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.resource_stage3_sessions
                 SET session_payload = $4, state = 'stale', operation_ordinal = $5,
                     revision = $6, updated_at_unix_ms = $7,
                     execution_worker_id = NULL, execution_token = NULL,
                     execution_lease_expires_at_unix_ms = NULL,
                     resume_not_before_unix_ms = 0
                 WHERE owner_id = $1 AND session_id = $2 AND revision = $3",
                &[
                    &owner_id,
                    &session.session_id,
                    &to_i64(session.revision)?,
                    &json_value(&stale_session)?,
                    &to_i64(stale_session.operation_ordinal)?,
                    &to_i64(stale_session.revision)?,
                    &to_i64(stale_session.updated_at_unix_ms)?,
                ],
            )
            .map_err(map_postgres_error)?;
        if changed != 1 {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.resource_stage3_reviews
                 SET state = 'stale', updated_at_unix_ms = $3
                 WHERE owner_id = $1 AND pending_id = $2
                   AND state IN ('pending', 'published')
                   AND updated_at_unix_ms <= $3",
                &[&owner_id, &pending_id, &to_i64(now_unix_ms)?],
            )
            .map_err(map_postgres_error)?;
        if changed != 1 {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        let (subject_kind, item_id) = stage3_subject_columns(&session.source.subject);
        transaction
            .execute(
                DELETE_STAGE3_ACTIVE_HEAD_FOR_CANDIDATE_SQL,
                &[
                    &owner_id,
                    &to_i64(session.resource_id)?,
                    &subject_kind,
                    &item_id,
                    &locked.pair.candidate.candidate_id,
                ],
            )
            .map_err(map_postgres_error)?;
        let stale_header = mark_resource_review_stale_in_transaction(
            &mut transaction,
            owner_id,
            &header.review_id,
            actor_id,
            reason_code,
            observed_source_fence_sha256,
            now_unix_ms,
        )
        .map_err(map_resource_review_error)?;
        transaction.commit().map_err(map_postgres_error)?;
        Ok(stale_header)
    }

    pub fn decide_stage3_review(
        &self,
        request: &DecideStage3ReviewRequest,
    ) -> Result<ResourceStage3ReviewDecisionOutcome, Stage3StorageError> {
        validate_decide_review_request(request)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client.transaction().map_err(map_postgres_error)?;
        let locked = lock_review(&mut transaction, &request.owner_id, &request.pending_id)?;
        if locked.pair.pending.owner_id != request.owner_id
            || locked.pair.pending.pending_id != request.pending_id
            || locked.pair.candidate.manifest_sha256 != request.decision.candidate_manifest_sha256
        {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        let header = load_resource_review_header_by_payload_in_transaction(
            &mut transaction,
            &request.owner_id,
            ResourceReviewPayloadKind::Stage3Corpus,
            &request.pending_id,
        )
        .map_err(map_resource_review_error)?;
        validate_review_header(&header, &locked.pair)?;
        let prior_session = lock_stage3_session(
            &mut transaction,
            &request.owner_id,
            &locked.pair.candidate.session_id,
        )?;
        if locked.state == "stale" || header.state == ResourceReviewState::Stale {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
        validate_review_session(&prior_session, &locked.pair)?;

        let transaction_result = if locked.state == "pending" {
            if header.state != ResourceReviewState::Pending || locked.decision.is_some() {
                return Err(error(Stage3StorageErrorKind::StorageIntegrity));
            }
            if header.revision != request.expected_revision
                || header.draft_revision != request.expected_draft_revision
                || header.decision_revision != request.expected_decision_revision
                || header.publication_revision != request.expected_publication_revision
            {
                return Err(error(Stage3StorageErrorKind::RevisionConflict));
            }
            apply_stage3_review_decision(
                &mut transaction,
                request,
                &locked.pair,
                &prior_session,
                &header,
            )?
        } else {
            Stage3DecisionTransactionResult::Completed(replay_stage3_review_decision(
                &mut transaction,
                request,
                &locked,
                &prior_session,
                &header,
            )?)
        };
        let outcome = match transaction_result {
            Stage3DecisionTransactionResult::Completed(outcome) => outcome,
            Stage3DecisionTransactionResult::IntegrityBlocked => {
                transaction.commit().map_err(map_postgres_error)?;
                return Err(error(Stage3StorageErrorKind::StorageIntegrity));
            }
        };
        outcome
            .validate()
            .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
        transaction.commit().map_err(map_postgres_error)?;
        Ok(outcome)
    }

    pub fn list_stage3_active_corpus_sources(
        &self,
        owner_id: &str,
        corpus_id: Option<&str>,
    ) -> Result<Vec<Stage3ActiveCorpusSource>, Stage3StorageError> {
        validate_id(owner_id)?;
        if let Some(corpus_id) = corpus_id {
            validate_id(corpus_id)?;
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let rows = client
            .query(
                "SELECT h.owner_id, h.resource_id, h.corpus_id, h.corpus_version,
                        review.pending_id, h.source_fence_sha256,
                        s.session_payload, s.state, s.revision
                 FROM yichen_resource.resource_stage3_test_corpus_heads h
                 JOIN yichen_resource.resource_stage3_test_corpora corpus
                   ON corpus.corpus_id = h.corpus_id
                  AND corpus.corpus_version = h.corpus_version
                  AND corpus.owner_id = h.owner_id
                  AND corpus.resource_id = h.resource_id
                  AND corpus.subject_kind = h.subject_kind
                  AND corpus.item_id IS NOT DISTINCT FROM h.item_id
                 JOIN yichen_resource.resource_stage3_candidates candidate
                   ON candidate.candidate_id = corpus.candidate_id
                 JOIN yichen_resource.resource_stage3_reviews review
                   ON review.candidate_id = candidate.candidate_id
                  AND review.owner_id = h.owner_id
                 JOIN yichen_resource.resource_stage3_sessions s
                   ON s.session_id = candidate.session_id
                  AND s.owner_id = h.owner_id
                  AND s.resource_id = h.resource_id
                  AND s.subject_kind = h.subject_kind
                  AND s.item_id IS NOT DISTINCT FROM h.item_id
                  AND s.source_fence_sha256 = h.source_fence_sha256
                 WHERE h.owner_id = $1
                   AND ($2::text IS NULL OR h.corpus_id = $2)
                 ORDER BY h.resource_id, h.corpus_id",
                &[&owner_id, &corpus_id],
            )
            .map_err(map_postgres_error)?;
        rows.into_iter()
            .map(|row| {
                let session = parse_json::<ResourceStage3Session>(row.get("session_payload"))?;
                validate_loaded_session(&session, row.get("state"), row.get("revision"))?;
                let source = Stage3ActiveCorpusSource {
                    owner_id: row.get("owner_id"),
                    resource_id: from_i64(row.get("resource_id"))?,
                    subject: session.source.subject.clone(),
                    corpus_id: row.get("corpus_id"),
                    corpus_version: from_i64(row.get("corpus_version"))?,
                    pending_id: row.get("pending_id"),
                    source_fence_sha256: row.get("source_fence_sha256"),
                    session,
                };
                if source.session.owner_id != source.owner_id
                    || source.session.resource_id != source.resource_id
                    || source.session.source.subject != source.subject
                    || source.session.source.source_fence_sha256 != source.source_fence_sha256
                    || validate_id(&source.pending_id).is_err()
                {
                    return Err(error(Stage3StorageErrorKind::StorageIntegrity));
                }
                Ok(source)
            })
            .collect()
    }

    pub fn retire_stage3_test_corpus_head(
        &self,
        source: &Stage3ActiveCorpusSource,
    ) -> Result<bool, Stage3StorageError> {
        validate_id(&source.owner_id)?;
        validate_id(&source.corpus_id)?;
        if source.resource_id == 0
            || source.corpus_version == 0
            || validate_id(&source.pending_id).is_err()
            || source.session.validate().is_err()
            || source.session.source.source_fence_sha256 != source.source_fence_sha256
        {
            return Err(error(Stage3StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let deleted = client
            .execute(
                "DELETE FROM yichen_resource.resource_stage3_test_corpus_heads
                 WHERE owner_id = $1 AND resource_id = $2
                   AND subject_kind = $3 AND item_id IS NOT DISTINCT FROM $4
                   AND corpus_id = $5 AND corpus_version = $6
                   AND source_fence_sha256 = $7",
                &[
                    &source.owner_id,
                    &to_i64(source.resource_id)?,
                    &stage3_subject_columns(&source.subject).0,
                    &stage3_subject_columns(&source.subject).1,
                    &source.corpus_id,
                    &to_i64(source.corpus_version)?,
                    &source.source_fence_sha256,
                ],
            )
            .map_err(map_postgres_error)?;
        Ok(deleted == 1)
    }

    pub fn query_stage3_test_corpus(
        &self,
        request: &ResourceStage3QueryRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceStage3QueryResult, Stage3StorageError> {
        request
            .validate()
            .map_err(|_| error(Stage3StorageErrorKind::InvalidInput))?;
        if now_unix_ms == 0 {
            return Err(error(Stage3StorageErrorKind::InvalidInput));
        }
        let corpus_id = request.corpus_id.as_deref();
        let candidate_patterns = stage3_lexical_candidate_patterns(&request.query)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage3StorageErrorKind::StorageUnavailable))?;
        let rows = client
            .query(
                QUERY_STAGE3_TEST_CORPUS_SQL,
                &[&request.owner_id, &corpus_id, &candidate_patterns],
            )
            .map_err(map_postgres_error)?;
        let mut documents = Vec::with_capacity(rows.len());
        for row in rows {
            let node = parse_json::<yichen_contracts::ResourceStage3Node>(row.get("node_payload"))?;
            node.validate()
                .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
            let text: String = row.get("text_body");
            if sha256_hex(text.as_bytes()) != node.body_sha256 {
                return Err(error(Stage3StorageErrorKind::StorageIntegrity));
            }
            documents.push(Stage3LexicalDocument {
                corpus_id: row.get("corpus_id"),
                corpus_version: from_i64(row.get("corpus_version"))?,
                node_id: node.node_id,
                node_kind: node.kind,
                text,
                source_locator: node.source_locator,
                body_sha256: node.body_sha256,
                analysis_revision: node.analysis_revision,
            });
        }
        let mut hits = if documents.is_empty() {
            Vec::new()
        } else {
            Stage3LexicalIndex::build(documents)
                .and_then(|index| index.search(&request.query, request.top_k))
                .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?
                .into_iter()
                .map(crate::stage3::Stage3LexicalMatch::into_query_hit)
                .collect()
        };
        if !request.include_source_preview {
            for hit in &mut hits {
                hit.preview.clear();
            }
        }
        let result = ResourceStage3QueryResult {
            query: request.query.clone(),
            projection_id: "stage3.lexical.v1".to_owned(),
            hits,
            executed_at_unix_ms: now_unix_ms,
        };
        result
            .validate()
            .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
        Ok(result)
    }
}

fn insert_or_verify_stage3_materials<C: postgres::GenericClient>(
    client: &mut C,
    session: &ResourceStage3Session,
    artifacts: &[ResourceStage3ArtifactRef],
    nodes: &[Stage3StoredNode],
) -> Result<(), Stage3StorageError> {
    for artifact in artifacts {
        let payload = json_value(artifact)?;
        let generation = to_i64(artifact.generation)?;
        let artifact_kind = enum_text(artifact.kind)?;
        let created_at = to_i64(artifact.created_at_unix_ms)?;
        if let Some(row) = client
            .query_opt(
                "SELECT session_id, generation, artifact_kind, content_sha256,
                        managed_ref, artifact_payload, created_at_unix_ms
                 FROM yichen_resource.resource_stage3_artifacts
                 WHERE artifact_id = $1
                 FOR UPDATE",
                &[&artifact.artifact_id],
            )
            .map_err(map_postgres_error)?
        {
            let stored = parse_json::<ResourceStage3ArtifactRef>(row.get("artifact_payload"))?;
            if stored != *artifact
                || row.get::<_, String>("session_id") != session.session_id
                || row.get::<_, i64>("generation") != generation
                || row.get::<_, String>("artifact_kind") != artifact_kind
                || row.get::<_, String>("content_sha256") != artifact.content_sha256
                || row.get::<_, String>("managed_ref") != artifact.managed_ref
                || row.get::<_, i64>("created_at_unix_ms") != created_at
            {
                return Err(error(Stage3StorageErrorKind::StorageIntegrity));
            }
            continue;
        }
        client
            .execute(
                "INSERT INTO yichen_resource.resource_stage3_artifacts(
                    artifact_id, session_id, generation, artifact_kind,
                    content_sha256, managed_ref, artifact_payload, created_at_unix_ms
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                &[
                    &artifact.artifact_id,
                    &artifact.session_id,
                    &generation,
                    &artifact_kind,
                    &artifact.content_sha256,
                    &artifact.managed_ref,
                    &payload,
                    &created_at,
                ],
            )
            .map_err(map_postgres_error)?;
    }

    for stored in nodes {
        let payload = json_value(&stored.node)?;
        let ordinal = to_i64(stored.node.ordinal)?;
        let analysis_revision = stored.node.analysis_revision.map(to_i64).transpose()?;
        let node_kind = enum_text(stored.node.kind)?;
        if let Some(row) = client
            .query_opt(
                "SELECT parent_node_id, node_kind, ordinal, body_artifact_id,
                        body_sha256, analysis_revision, retrievable, node_payload, text_body
                 FROM yichen_resource.resource_stage3_nodes
                 WHERE session_id = $1 AND node_id = $2
                 FOR UPDATE",
                &[&stored.node.session_id, &stored.node.node_id],
            )
            .map_err(map_postgres_error)?
        {
            let stored_node =
                parse_json::<yichen_contracts::ResourceStage3Node>(row.get("node_payload"))?;
            if stored_node != stored.node
                || row.get::<_, Option<String>>("parent_node_id") != stored.node.parent_node_id
                || row.get::<_, String>("node_kind") != node_kind
                || row.get::<_, i64>("ordinal") != ordinal
                || row.get::<_, String>("body_artifact_id") != stored.node.body_artifact_id
                || row.get::<_, String>("body_sha256") != stored.node.body_sha256
                || row.get::<_, Option<i64>>("analysis_revision") != analysis_revision
                || row.get::<_, bool>("retrievable") != stored.node.retrievable
                || row.get::<_, Option<String>>("text_body") != stored.text
            {
                return Err(error(Stage3StorageErrorKind::StorageIntegrity));
            }
            continue;
        }
        client
            .execute(
                "INSERT INTO yichen_resource.resource_stage3_nodes(
                    session_id, node_id, parent_node_id, node_kind, ordinal,
                    body_artifact_id, body_sha256, analysis_revision,
                    retrievable, node_payload, text_body
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
                &[
                    &stored.node.session_id,
                    &stored.node.node_id,
                    &stored.node.parent_node_id,
                    &node_kind,
                    &ordinal,
                    &stored.node.body_artifact_id,
                    &stored.node.body_sha256,
                    &analysis_revision,
                    &stored.node.retrievable,
                    &payload,
                    &stored.text,
                ],
            )
            .map_err(map_postgres_error)?;
    }
    Ok(())
}

fn lock_stage3_generation_in_transaction<C: postgres::GenericClient>(
    client: &mut C,
    owner_id: &str,
    resource_id: u64,
    subject: &yichen_contracts::ResourceStage3Subject,
) -> Result<(), Stage3StorageError> {
    let (subject_kind, item_id) = stage3_subject_columns(subject);
    let lock_key = format!(
        "{owner_id}:{resource_id}:{subject_kind}:{}",
        item_id.unwrap_or("")
    );
    client
        .query_one(
            "SELECT pg_advisory_xact_lock(2303, hashtext($1))",
            &[&lock_key],
        )
        .map_err(map_postgres_error)?;
    Ok(())
}

fn next_stage3_generation_in_transaction<C: postgres::GenericClient>(
    client: &mut C,
    owner_id: &str,
    resource_id: u64,
    subject: &yichen_contracts::ResourceStage3Subject,
) -> Result<u64, Stage3StorageError> {
    let resource_id = to_i64(resource_id)?;
    let (subject_kind, item_id) = stage3_subject_columns(subject);
    let latest = client
        .query_one(
            "SELECT COALESCE(MAX(generation), 0)
             FROM yichen_resource.resource_stage3_sessions
             WHERE owner_id = $1 AND resource_id = $2
               AND subject_kind = $3 AND item_id IS NOT DISTINCT FROM $4",
            &[&owner_id, &resource_id, &subject_kind, &item_id],
        )
        .map_err(map_postgres_error)?
        .get::<_, i64>(0);
    let latest =
        u64::try_from(latest).map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
    next_stage3_generation(latest)
}

fn next_stage3_generation(latest: u64) -> Result<u64, Stage3StorageError> {
    latest
        .checked_add(1)
        .filter(|generation| *generation > 0)
        .ok_or_else(|| error(Stage3StorageErrorKind::StorageIntegrity))
}

fn lock_review<C: postgres::GenericClient>(
    client: &mut C,
    owner_id: &str,
    pending_id: &str,
) -> Result<LockedStage3Review, Stage3StorageError> {
    let row = client
        .query_opt(LOCK_STAGE3_REVIEW_SQL, &[&owner_id, &pending_id])
        .map_err(map_postgres_error)?
        .ok_or_else(|| error(Stage3StorageErrorKind::NotFound))?;
    let pending = parse_json(row.get("pending_payload"))?;
    let candidate = parse_json(row.get("candidate_payload"))?;
    validate_review_pair(&pending, &candidate)?;
    let state: String = row.get("state");
    if !matches!(
        state.as_str(),
        "pending" | "published" | "returned" | "rejected" | "stale"
    ) {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    let decision = row
        .get::<_, Option<Value>>("decision_payload")
        .map(parse_json)
        .transpose()?;
    if !stage3_review_decision_shape_is_valid(&state, decision.is_some()) {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    Ok(LockedStage3Review {
        pair: Stage3ReviewCandidate { pending, candidate },
        state,
        decision,
    })
}

fn stage3_review_decision_shape_is_valid(state: &str, has_decision: bool) -> bool {
    match state {
        "pending" => !has_decision,
        "published" | "returned" | "rejected" => has_decision,
        "stale" => true,
        _ => false,
    }
}

fn lock_stage3_session<C: postgres::GenericClient>(
    client: &mut C,
    owner_id: &str,
    session_id: &str,
) -> Result<ResourceStage3Session, Stage3StorageError> {
    let row = client
        .query_opt(LOCK_STAGE3_SESSION_SQL, &[&owner_id, &session_id])
        .map_err(map_postgres_error)?
        .ok_or_else(|| error(Stage3StorageErrorKind::NotFound))?;
    let session = parse_json::<ResourceStage3Session>(row.get("session_payload"))?;
    validate_loaded_session(&session, row.get("state"), row.get("revision"))?;
    Ok(session)
}

fn apply_stage3_review_decision(
    transaction: &mut postgres::Transaction<'_>,
    request: &DecideStage3ReviewRequest,
    pair: &Stage3ReviewCandidate,
    prior_session: &ResourceStage3Session,
    header: &ResourceReviewHeader,
) -> Result<Stage3DecisionTransactionResult, Stage3StorageError> {
    match request.decision.decision {
        ResourceStage3ReviewDecision::PublishTestCorpus => {
            let publication = publish_stage3_test_corpus_in_transaction(
                transaction,
                pair,
                &request.decision,
                header,
                &prior_session.source,
            )?;
            match publication {
                Stage3PublicationTransactionResult::Published(corpus) => {
                    Ok(Stage3DecisionTransactionResult::Completed(
                        ResourceStage3ReviewDecisionOutcome {
                            decision: request.decision.clone(),
                            corpus: Some(corpus),
                            replacement_session: None,
                        },
                    ))
                }
                Stage3PublicationTransactionResult::IntegrityBlocked => {
                    Ok(Stage3DecisionTransactionResult::IntegrityBlocked)
                }
            }
        }
        ResourceStage3ReviewDecision::ReturnForNewGeneration => {
            lock_stage3_generation_in_transaction(
                transaction,
                &prior_session.owner_id,
                prior_session.resource_id,
                &prior_session.source.subject,
            )?;
            let replacement_generation = next_stage3_generation_in_transaction(
                transaction,
                &prior_session.owner_id,
                prior_session.resource_id,
                &prior_session.source.subject,
            )?;
            let replacement = build_stage3_replacement_session_at_generation(
                prior_session,
                &request.decision,
                replacement_generation,
            )
            .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
            insert_replacement_session_in_transaction(transaction, &replacement)?;
            mark_typed_review_terminal(
                transaction,
                request,
                "returned",
                request.decision.decided_at_unix_ms,
            )?;
            close_resource_review_in_transaction(
                transaction,
                &request.owner_id,
                &ResourceReviewClosureCommand {
                    review_id: header.review_id.clone(),
                    kind: ResourceReviewClosureKind::Return,
                    expected_revision: header.revision,
                    expected_decision_revision: header.decision_revision,
                    actor_id: request.decision.decided_by.clone(),
                    reason_code: request.decision.reason_code.clone(),
                    note: request.decision.note.clone(),
                    replacement_payload_ref: Some(replacement.session_id.clone()),
                    decided_at_unix_ms: request.decision.decided_at_unix_ms,
                },
            )
            .map_err(map_resource_review_error)?;
            Ok(Stage3DecisionTransactionResult::Completed(
                ResourceStage3ReviewDecisionOutcome {
                    decision: request.decision.clone(),
                    corpus: None,
                    replacement_session: Some(replacement),
                },
            ))
        }
        ResourceStage3ReviewDecision::Reject => {
            mark_typed_review_terminal(
                transaction,
                request,
                "rejected",
                request.decision.decided_at_unix_ms,
            )?;
            close_resource_review_in_transaction(
                transaction,
                &request.owner_id,
                &ResourceReviewClosureCommand {
                    review_id: header.review_id.clone(),
                    kind: ResourceReviewClosureKind::Reject,
                    expected_revision: header.revision,
                    expected_decision_revision: header.decision_revision,
                    actor_id: request.decision.decided_by.clone(),
                    reason_code: request.decision.reason_code.clone(),
                    note: request.decision.note.clone(),
                    replacement_payload_ref: None,
                    decided_at_unix_ms: request.decision.decided_at_unix_ms,
                },
            )
            .map_err(map_resource_review_error)?;
            Ok(Stage3DecisionTransactionResult::Completed(
                ResourceStage3ReviewDecisionOutcome {
                    decision: request.decision.clone(),
                    corpus: None,
                    replacement_session: None,
                },
            ))
        }
    }
}

fn replay_stage3_review_decision(
    transaction: &mut postgres::Transaction<'_>,
    request: &DecideStage3ReviewRequest,
    locked: &LockedStage3Review,
    prior_session: &ResourceStage3Session,
    header: &ResourceReviewHeader,
) -> Result<ResourceStage3ReviewDecisionOutcome, Stage3StorageError> {
    if locked.decision.as_ref() != Some(&request.decision) {
        return Err(error(Stage3StorageErrorKind::RevisionConflict));
    }
    match request.decision.decision {
        ResourceStage3ReviewDecision::PublishTestCorpus => {
            if locked.state != "published" || header.state != ResourceReviewState::Published {
                return Err(error(Stage3StorageErrorKind::RevisionConflict));
            }
            let corpus = load_published_stage3_corpus(transaction, &locked.pair.candidate)?;
            let artifacts = load_candidate_artifacts(transaction, &locked.pair.candidate)?;
            let root_artifact_id =
                select_stage3_test_corpus_root_artifact(&locked.pair.candidate, &artifacts)
                    .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
            let corpus_id = stage3_test_corpus_id(
                locked.pair.pending.resource_id,
                &locked.pair.pending.subject,
            )
            .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
            let expected = build_stage3_test_corpus(
                &corpus_id,
                corpus.corpus_version,
                &root_artifact_id,
                &locked.pair.pending,
                &locked.pair.candidate,
                &request.decision,
                request.decision.decided_at_unix_ms,
            )
            .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
            if corpus != expected {
                return Err(error(Stage3StorageErrorKind::RevisionConflict));
            }
            validate_published_review_receipt(
                transaction,
                header,
                &request.decision,
                &locked.pair.candidate,
            )?;
            Ok(ResourceStage3ReviewDecisionOutcome {
                decision: request.decision.clone(),
                corpus: Some(corpus),
                replacement_session: None,
            })
        }
        ResourceStage3ReviewDecision::ReturnForNewGeneration => {
            if locked.state != "returned" || header.state != ResourceReviewState::Returned {
                return Err(error(Stage3StorageErrorKind::RevisionConflict));
            }
            let replacement_session_id =
                closure_replacement_payload_ref(transaction, header, "returned")?
                    .ok_or_else(|| error(Stage3StorageErrorKind::StorageIntegrity))?;
            let current =
                lock_stage3_session(transaction, &request.owner_id, &replacement_session_id)?;
            let replacement = build_stage3_replacement_session_at_generation(
                prior_session,
                &request.decision,
                current.generation,
            )
            .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
            if !replacement_binding_matches(&replacement, &current) {
                return Err(error(Stage3StorageErrorKind::RevisionConflict));
            }
            validate_closure_event(
                transaction,
                header,
                "returned",
                Some(&replacement.session_id),
            )?;
            Ok(ResourceStage3ReviewDecisionOutcome {
                decision: request.decision.clone(),
                corpus: None,
                replacement_session: Some(replacement),
            })
        }
        ResourceStage3ReviewDecision::Reject => {
            if locked.state != "rejected" || header.state != ResourceReviewState::Rejected {
                return Err(error(Stage3StorageErrorKind::RevisionConflict));
            }
            validate_closure_event(transaction, header, "rejected", None)?;
            Ok(ResourceStage3ReviewDecisionOutcome {
                decision: request.decision.clone(),
                corpus: None,
                replacement_session: None,
            })
        }
    }
}

fn publish_stage3_test_corpus_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    pair: &Stage3ReviewCandidate,
    decision: &ResourceStage3ReviewDecisionRecord,
    header: &ResourceReviewHeader,
    publishing_source: &ResourceStage3SourceRef,
) -> Result<Stage3PublicationTransactionResult, Stage3StorageError> {
    let artifacts = load_candidate_artifacts(transaction, &pair.candidate)?;
    let root_artifact_id = select_stage3_test_corpus_root_artifact(&pair.candidate, &artifacts)
        .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
    let corpus_id = stage3_test_corpus_id(pair.pending.resource_id, &pair.pending.subject)
        .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
    transaction
        .query_one(LOCK_STAGE3_CORPUS_VERSION_SQL, &[&corpus_id])
        .map_err(map_postgres_error)?;
    // The per-corpus advisory lock serializes the no-head case as well as an
    // existing row. Without this second material check, two sessions created
    // before either publication could silently replace different source bytes.
    let locked_active_source = transaction
        .query_opt(
            LOCK_STAGE3_ACTIVE_SOURCE_SQL,
            &[
                &pair.pending.owner_id,
                &to_i64(pair.pending.resource_id)?,
                &stage3_subject_columns(&pair.pending.subject).0,
                &stage3_subject_columns(&pair.pending.subject).1,
            ],
        )
        .map_err(map_postgres_error)?;
    if let Some(row) = locked_active_source {
        let active_source = parse_json::<ResourceStage3SourceRef>(row.get("source_payload"))?;
        if active_source.source_fence_sha256 != row.get::<_, String>("source_fence_sha256") {
            return Err(error(Stage3StorageErrorKind::StorageIntegrity));
        }
        if !stage3_material_source_matches(&active_source, publishing_source) {
            return Err(error(Stage3StorageErrorKind::RevisionConflict));
        }
    }
    let latest_version = transaction
        .query_one(
            "SELECT COALESCE(MAX(corpus_version), 0)
             FROM yichen_resource.resource_stage3_test_corpora
             WHERE corpus_id = $1",
            &[&corpus_id],
        )
        .map_err(map_postgres_error)?
        .get::<_, i64>(0);
    let next_version = latest_version
        .checked_add(1)
        .and_then(|value| u64::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| error(Stage3StorageErrorKind::StorageIntegrity))?;
    let corpus = build_stage3_test_corpus(
        &corpus_id,
        next_version,
        &root_artifact_id,
        &pair.pending,
        &pair.candidate,
        decision,
        decision.decided_at_unix_ms,
    )
    .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
    let decision_payload = json_value(decision)?;
    let corpus_payload = json_value(&corpus)?;
    let corpus_version = to_i64(corpus.corpus_version)?;
    let resource_id = to_i64(corpus.resource_id)?;
    let generation = to_i64(corpus.generation)?;
    let (subject_kind, item_id) = stage3_subject_columns(&corpus.subject);
    let published_at = to_i64(corpus.published_at_unix_ms)?;

    begin_publication_in_transaction(
        transaction,
        &pair.pending.owner_id,
        &ResourceReviewPublicationClaim {
            review_id: header.review_id.clone(),
            claim_id: decision.decision_id.clone(),
            idempotency_key: format!(
                "stage3-publish-{}",
                &sha256_hex(decision.decision_id.as_bytes())[..40]
            ),
            candidate_sha256: pair.candidate.manifest_sha256.clone(),
            accepted_sha256: pair.candidate.manifest_sha256.clone(),
            expected_revision: header.revision,
            expected_publication_revision: header.publication_revision,
            actor_id: decision.decided_by.clone(),
            claimed_at_unix_ms: decision.decided_at_unix_ms,
        },
    )
    .map_err(map_resource_review_error)?;
    let canonical_content_sha256 = sha256_json(&corpus_payload)?;
    let stage_receipt_sha256 = sha256_json(&serde_json::json!({
        "decision": &decision_payload,
        "corpus": &corpus_payload,
    }))?;
    let finished_header = finish_publication_in_transaction(
        transaction,
        &pair.pending.owner_id,
        &ResourceReviewPublicationReceipt {
            review_id: header.review_id.clone(),
            claim_id: decision.decision_id.clone(),
            accepted_sha256: pair.candidate.manifest_sha256.clone(),
            canonical_content_sha256,
            stage_receipt_sha256,
            published_at_unix_ms: decision.decided_at_unix_ms,
        },
    )
    .map_err(map_resource_review_error)?;
    match stage3_common_publication_disposition(finished_header.state)? {
        Stage3CommonPublicationDisposition::Published => {}
        Stage3CommonPublicationDisposition::IntegrityBlocked => {
            return Ok(Stage3PublicationTransactionResult::IntegrityBlocked);
        }
    }

    transaction
        .execute(
            "INSERT INTO yichen_resource.resource_stage3_test_corpora(
                corpus_id, corpus_version, owner_id, resource_id, subject_kind, item_id, generation,
                candidate_id, corpus_tier, default_query_enabled, corpus_payload,
                published_at_unix_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'test', false, $9, $10)",
            &[
                &corpus.corpus_id,
                &corpus_version,
                &corpus.owner_id,
                &resource_id,
                &subject_kind,
                &item_id,
                &generation,
                &corpus.candidate_id,
                &corpus_payload,
                &published_at,
            ],
        )
        .map_err(map_postgres_error)?;
    let copied = transaction
        .execute(
            "INSERT INTO yichen_resource.resource_stage3_corpus_nodes(
                corpus_id, corpus_version, node_id, node_kind, ordinal,
                body_sha256, analysis_revision, retrievable, node_payload, text_body
             )
             SELECT $1, $2, node_id, node_kind, ordinal, body_sha256,
                    analysis_revision, retrievable, node_payload, text_body
             FROM yichen_resource.resource_stage3_nodes
             WHERE session_id = $3
             ORDER BY ordinal, node_id",
            &[
                &corpus.corpus_id,
                &corpus_version,
                &pair.candidate.session_id,
            ],
        )
        .map_err(map_postgres_error)?;
    if copied != corpus.node_count {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    transaction
        .execute(
            "INSERT INTO yichen_resource.resource_stage3_test_corpus_heads(
                owner_id, resource_id, subject_kind, item_id, corpus_id, corpus_version,
                source_fence_sha256, activated_at_unix_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT ON CONSTRAINT resource_stage3_test_corpus_heads_subject_key DO UPDATE SET
                corpus_id = EXCLUDED.corpus_id,
                corpus_version = EXCLUDED.corpus_version,
                source_fence_sha256 = EXCLUDED.source_fence_sha256,
                activated_at_unix_ms = EXCLUDED.activated_at_unix_ms",
            &[
                &corpus.owner_id,
                &resource_id,
                &subject_kind,
                &item_id,
                &corpus.corpus_id,
                &corpus_version,
                &corpus.source_fence_sha256,
                &published_at,
            ],
        )
        .map_err(map_postgres_error)?;
    mark_typed_review_terminal(
        transaction,
        &DecideStage3ReviewRequest {
            owner_id: pair.pending.owner_id.clone(),
            pending_id: pair.pending.pending_id.clone(),
            expected_revision: header.revision,
            expected_draft_revision: header.draft_revision,
            expected_decision_revision: header.decision_revision,
            expected_publication_revision: header.publication_revision,
            decision: decision.clone(),
        },
        "published",
        decision.decided_at_unix_ms,
    )?;
    Ok(Stage3PublicationTransactionResult::Published(corpus))
}

fn stage3_common_publication_disposition(
    state: ResourceReviewState,
) -> Result<Stage3CommonPublicationDisposition, Stage3StorageError> {
    match state {
        ResourceReviewState::Published => Ok(Stage3CommonPublicationDisposition::Published),
        ResourceReviewState::IntegrityBlocked => {
            Ok(Stage3CommonPublicationDisposition::IntegrityBlocked)
        }
        _ => Err(error(Stage3StorageErrorKind::StorageIntegrity)),
    }
}

fn insert_replacement_session_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    replacement: &ResourceStage3Session,
) -> Result<(), Stage3StorageError> {
    let instance_idempotency_key = format!(
        "stage3-return-{}",
        &sha256_hex(replacement.session_id.as_bytes())[..40]
    );
    validate_new_stage3_session_seed(replacement, &instance_idempotency_key)?;
    let session_payload = json_value(replacement)?;
    let source_payload = json_value(&replacement.source)?;
    let (subject_kind, item_id) = stage3_subject_columns(&replacement.source.subject);
    let resource_id = to_i64(replacement.resource_id)?;
    let generation = to_i64(replacement.generation)?;
    let operation_ordinal = to_i64(replacement.operation_ordinal)?;
    let revision = to_i64(replacement.revision)?;
    let created_at = to_i64(replacement.created_at_unix_ms)?;
    let updated_at = to_i64(replacement.updated_at_unix_ms)?;
    let state = enum_text(replacement.state)?;
    transaction
        .execute(
            "INSERT INTO yichen_resource.resource_stage3_sessions(
                session_id, owner_id, workspace_id, resource_id, subject_kind, item_id, generation,
                source_fence_sha256, source_payload, session_payload, state,
                operation_ordinal, revision, idempotency_key,
                created_at_unix_ms, updated_at_unix_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
            &[
                &replacement.session_id,
                &replacement.owner_id,
                &replacement.workspace_id,
                &resource_id,
                &subject_kind,
                &item_id,
                &generation,
                &replacement.source.source_fence_sha256,
                &source_payload,
                &session_payload,
                &state,
                &operation_ordinal,
                &revision,
                &instance_idempotency_key,
                &created_at,
                &updated_at,
            ],
        )
        .map_err(map_postgres_error)?;
    Ok(())
}

fn mark_typed_review_terminal(
    transaction: &mut postgres::Transaction<'_>,
    request: &DecideStage3ReviewRequest,
    terminal_state: &str,
    decided_at_unix_ms: u64,
) -> Result<(), Stage3StorageError> {
    let decision_payload = json_value(&request.decision)?;
    let changed = transaction
        .execute(
            "UPDATE yichen_resource.resource_stage3_reviews
             SET state = $1, decision_payload = $2, updated_at_unix_ms = $3
             WHERE owner_id = $4 AND pending_id = $5 AND state = 'pending'",
            &[
                &terminal_state,
                &decision_payload,
                &to_i64(decided_at_unix_ms)?,
                &request.owner_id,
                &request.pending_id,
            ],
        )
        .map_err(map_postgres_error)?;
    if changed != 1 {
        return Err(error(Stage3StorageErrorKind::RevisionConflict));
    }
    Ok(())
}

fn load_candidate_artifacts<C: postgres::GenericClient>(
    client: &mut C,
    candidate: &ResourceStage3CandidateManifest,
) -> Result<Vec<ResourceStage3ArtifactRef>, Stage3StorageError> {
    let rows = client
        .query(
            "SELECT artifact_payload
             FROM yichen_resource.resource_stage3_artifacts
             WHERE session_id = $1
             ORDER BY artifact_kind, artifact_id",
            &[&candidate.session_id],
        )
        .map_err(map_postgres_error)?;
    rows.into_iter()
        .map(|row| parse_json(row.get("artifact_payload")))
        .collect()
}

fn load_published_stage3_corpus<C: postgres::GenericClient>(
    client: &mut C,
    candidate: &ResourceStage3CandidateManifest,
) -> Result<ResourceStage3TestCorpus, Stage3StorageError> {
    let row = client
        .query_opt(
            "SELECT corpus_payload
             FROM yichen_resource.resource_stage3_test_corpora
             WHERE candidate_id = $1",
            &[&candidate.candidate_id],
        )
        .map_err(map_postgres_error)?
        .ok_or_else(|| error(Stage3StorageErrorKind::StorageIntegrity))?;
    let corpus = parse_json::<ResourceStage3TestCorpus>(row.get("corpus_payload"))?;
    corpus
        .validate()
        .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
    let node_count = client
        .query_one(
            "SELECT COUNT(*)
             FROM yichen_resource.resource_stage3_corpus_nodes
             WHERE corpus_id = $1 AND corpus_version = $2",
            &[&corpus.corpus_id, &to_i64(corpus.corpus_version)?],
        )
        .map_err(map_postgres_error)?
        .get::<_, i64>(0);
    if u64::try_from(node_count).ok() != Some(corpus.node_count) {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    Ok(corpus)
}

fn validate_published_review_receipt<C: postgres::GenericClient>(
    client: &mut C,
    header: &ResourceReviewHeader,
    decision: &ResourceStage3ReviewDecisionRecord,
    candidate: &ResourceStage3CandidateManifest,
) -> Result<(), Stage3StorageError> {
    let review_id = positive_decimal_i64(&header.review_id)?;
    let row = client
        .query_opt(
            "SELECT claim_id, accepted_sha256, state, receipt_payload, receipt_sha256
             FROM yichen_resource.resource_review_publications
             WHERE owner_id = $1 AND review_id = $2",
            &[&header.owner_id, &review_id],
        )
        .map_err(map_postgres_error)?
        .ok_or_else(|| error(Stage3StorageErrorKind::StorageIntegrity))?;
    if row.get::<_, String>("claim_id") != decision.decision_id
        || row.get::<_, String>("accepted_sha256") != candidate.manifest_sha256
        || row.get::<_, String>("state") != "published"
        || row.get::<_, Option<Value>>("receipt_payload").is_none()
        || row.get::<_, Option<String>>("receipt_sha256").is_none()
    {
        return Err(error(Stage3StorageErrorKind::RevisionConflict));
    }
    Ok(())
}

fn validate_closure_event<C: postgres::GenericClient>(
    client: &mut C,
    header: &ResourceReviewHeader,
    event_kind: &str,
    replacement_payload_ref: Option<&str>,
) -> Result<(), Stage3StorageError> {
    if closure_replacement_payload_ref(client, header, event_kind)?.as_deref()
        != replacement_payload_ref
    {
        return Err(error(Stage3StorageErrorKind::RevisionConflict));
    }
    Ok(())
}

fn closure_replacement_payload_ref<C: postgres::GenericClient>(
    client: &mut C,
    header: &ResourceReviewHeader,
    event_kind: &str,
) -> Result<Option<String>, Stage3StorageError> {
    let row = client
        .query_opt(
            "SELECT event_payload ->> 'replacement_payload_ref' AS replacement_payload_ref
             FROM yichen_resource.resource_review_events
             WHERE owner_id = $1 AND review_id = $2 AND event_kind = $3
             ORDER BY event_id DESC LIMIT 1",
            &[
                &header.owner_id,
                &positive_decimal_i64(&header.review_id)?,
                &event_kind,
            ],
        )
        .map_err(map_postgres_error)?
        .ok_or_else(|| error(Stage3StorageErrorKind::StorageIntegrity))?;
    Ok(row.get("replacement_payload_ref"))
}

fn replacement_binding_matches(
    expected: &ResourceStage3Session,
    current: &ResourceStage3Session,
) -> bool {
    current.session_id == expected.session_id
        && current.owner_id == expected.owner_id
        && current.workspace_id == expected.workspace_id
        && current.resource_id == expected.resource_id
        && current.generation == expected.generation
        && current.source == expected.source
        && current.read_pipeline == expected.read_pipeline
        && current.rag_pipeline == expected.rag_pipeline
        && current.prompt_bundle_sha256 == expected.prompt_bundle_sha256
        && current.tool_package_id == expected.tool_package_id
        && current.tool_package_version == expected.tool_package_version
        && current.tool_package_sha256 == expected.tool_package_sha256
        && current.created_at_unix_ms == expected.created_at_unix_ms
}

fn validate_review_header(
    header: &ResourceReviewHeader,
    pair: &Stage3ReviewCandidate,
) -> Result<(), Stage3StorageError> {
    if header.owner_id != pair.pending.owner_id
        || header.resource_id != pair.pending.resource_id
        || header.item_id.as_deref() != pair.pending.subject.item_id()
        || header.stage != ResourceReviewStage::Stage3
        || header.payload_kind != ResourceReviewPayloadKind::Stage3Corpus
        || header.payload_ref != pair.pending.pending_id
        || header.generation != pair.pending.generation
        || header.classification_id.is_some()
        || header.source_fence_sha256 != pair.pending.source_fence_sha256
        || header.candidate_sha256 != pair.candidate.manifest_sha256
    {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    Ok(())
}

fn validate_review_session(
    session: &ResourceStage3Session,
    pair: &Stage3ReviewCandidate,
) -> Result<(), Stage3StorageError> {
    if session.state != ResourceStage3SessionState::ReadyForReview
        || session.session_id != pair.candidate.session_id
        || session.owner_id != pair.pending.owner_id
        || session.resource_id != pair.pending.resource_id
        || session.source.subject != pair.pending.subject
        || session.generation != pair.pending.generation
        || session.source.source_fence_sha256 != pair.pending.source_fence_sha256
        || session.source.content_scope != pair.pending.content_scope
    {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    Ok(())
}

pub fn compute_stage3_start_request_fingerprint(
    session: &ResourceStage3Session,
) -> Result<String, Stage3StorageError> {
    let material = serde_json::json!({
        "source": {
            "owner_id": session.source.owner_id,
            "workspace_id": session.source.workspace_id,
            "entry_id": session.source.entry_id,
            "resource_id": session.source.resource_id,
            "subject": session.source.subject,
            "boundary_kind": session.source.boundary_kind,
            "primary_entry_ref": session.source.primary_entry_ref,
            "content_scope": session.source.content_scope,
            "byte_length": session.source.byte_length,
            "modified_at_unix_ms": session.source.modified_at_unix_ms,
            "content_sha256": session.source.content_sha256,
            "encoding": session.source.encoding,
            "decoder_version": session.source.decoder_version,
        },
        "selection": {
            "parser_binding": session.parser_binding,
            "read_pipeline": session.read_pipeline,
            "rag_pipeline": session.rag_pipeline,
            "prompt_bundle_sha256": session.prompt_bundle_sha256,
            "tool_package_id": session.tool_package_id,
            "tool_package_version": session.tool_package_version,
            "tool_package_sha256": session.tool_package_sha256,
        },
    });
    let encoded =
        serde_json::to_vec(&material).map_err(|_| error(Stage3StorageErrorKind::InvalidInput))?;
    Ok(sha256_hex(&encoded))
}

fn allocate_stage3_start_identity(
    session_seed: &str,
    identity_epoch: u64,
    nonce: &str,
) -> Result<(String, String), Stage3StorageError> {
    validate_id(session_seed)?;
    if identity_epoch == 0
        || !(32..=64).contains(&nonce.len())
        || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    let mut digest = Sha256::new();
    digest.update(b"stage3-start-session-v2");
    digest.update((session_seed.len() as u64).to_le_bytes());
    digest.update(session_seed.as_bytes());
    digest.update(identity_epoch.to_le_bytes());
    digest.update((nonce.len() as u64).to_le_bytes());
    digest.update(nonce.as_bytes());
    let digest = format!("{:x}", digest.finalize());
    Ok((
        format!("stage3-session-{digest}"),
        format!("stage3-instance-{digest}"),
    ))
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn validate_create_session(request: &CreateStage3SessionRequest) -> Result<(), Stage3StorageError> {
    validate_new_stage3_session_seed(&request.session, &request.idempotency_key)?;
    if !valid_sha256(&request.request_fingerprint_sha256)
        || request.request_fingerprint_sha256
            != compute_stage3_start_request_fingerprint(&request.session)?
        || request.receipt_expires_at_unix_ms
            != request
                .session
                .created_at_unix_ms
                .checked_add(RESOURCE_STAGE3_START_RECEIPT_TTL_MS)
                .ok_or_else(|| error(Stage3StorageErrorKind::InvalidInput))?
        || !(32..=64).contains(&request.identity_nonce.len())
        || !request
            .identity_nonce
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_new_stage3_session_seed(
    session: &ResourceStage3Session,
    idempotency_key: &str,
) -> Result<(), Stage3StorageError> {
    session
        .validate()
        .map_err(|_| error(Stage3StorageErrorKind::InvalidInput))?;
    validate_id(idempotency_key)?;
    if session.state != ResourceStage3SessionState::Queued
        || session.revision != 1
        || session.operation_ordinal != 0
        || session.last_error_code.is_some()
    {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_execution_claim_request(
    request: &ClaimStage3ExecutionRequest,
) -> Result<(), Stage3StorageError> {
    validate_id(&request.owner_id)?;
    validate_id(&request.worker_id)?;
    validate_id(&request.execution_token)?;
    if request.now_unix_ms == 0
        || request.lease_expires_at_unix_ms <= request.now_unix_ms
        || request
            .lease_expires_at_unix_ms
            .saturating_sub(request.now_unix_ms)
            > 15 * 60 * 1_000
    {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_execution_authority(
    authority: &Stage3ExecutionAuthority,
    now_unix_ms: u64,
) -> Result<(), Stage3StorageError> {
    validate_id(&authority.owner_id)?;
    validate_id(&authority.session_id)?;
    validate_id(&authority.worker_id)?;
    validate_id(&authority.execution_token)?;
    if now_unix_ms == 0
        || authority.execution_epoch == 0
        || authority.lease_expires_at_unix_ms < now_unix_ms
    {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_stage3_artifact_cleanup_authority(
    authority: &Stage3ArtifactCleanupAuthority,
    now_unix_ms: u64,
) -> Result<(), Stage3StorageError> {
    validate_id(&authority.owner_id)?;
    validate_id(&authority.session_id)?;
    validate_id(&authority.worker_id)?;
    validate_id(&authority.claim_token)?;
    if now_unix_ms == 0
        || authority.claim_epoch == 0
        || authority.claim_expires_at_unix_ms < now_unix_ms
    {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_stage3_artifact_cleanup_claim(
    claim: &Stage3ArtifactCleanupClaim,
    now_unix_ms: u64,
) -> Result<(), Stage3StorageError> {
    validate_stage3_artifact_cleanup_authority(&claim.authority, now_unix_ms)?;
    if claim.resource_id == 0
        || claim.generation == 0
        || claim.quarantine_id == 0
        || claim.attempt_count == 0
        || claim.source_fence_sha256.len() != 64
        || !claim
            .source_fence_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_execution_release_request(
    request: &ReleaseStage3ExecutionRequest,
) -> Result<(), Stage3StorageError> {
    validate_execution_authority(&request.authority, request.now_unix_ms)?;
    if request.resume_not_before_unix_ms < request.now_unix_ms {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_execution_row_authority(
    row: &postgres::Row,
    authority: &Stage3ExecutionAuthority,
    now_unix_ms: u64,
) -> Result<(), Stage3StorageError> {
    let worker_id = row.get::<_, Option<String>>("execution_worker_id");
    let execution_token = row.get::<_, Option<String>>("execution_token");
    let execution_epoch = row.get::<_, i64>("execution_epoch");
    let lease_expires_at_unix_ms = row
        .get::<_, Option<i64>>("execution_lease_expires_at_unix_ms")
        .ok_or_else(|| error(Stage3StorageErrorKind::RevisionConflict))?;
    if worker_id.as_deref() != Some(authority.worker_id.as_str())
        || execution_token.as_deref() != Some(authority.execution_token.as_str())
        || from_i64(execution_epoch)? != authority.execution_epoch
        || from_i64(lease_expires_at_unix_ms)? != authority.lease_expires_at_unix_ms
        || authority.lease_expires_at_unix_ms < now_unix_ms
    {
        return Err(error(Stage3StorageErrorKind::RevisionConflict));
    }
    Ok(())
}

fn parse_stage3_execution_candidate(
    row: &postgres::Row,
    expected_owner_id: &str,
    mirrors: &Stage3SessionRowMirrors,
    now_unix_ms: i64,
) -> Result<(ResourceStage3Session, i64, i64), Stage3StorageError> {
    let execution_worker_id: Option<String> = row.get("execution_worker_id");
    let execution_token: Option<String> = row.get("execution_token");
    let execution_epoch: i64 = row.get("execution_epoch");
    let execution_lease_expires_at_unix_ms: Option<i64> =
        row.get("execution_lease_expires_at_unix_ms");
    let resume_attempt_count: i64 = row.get("resume_attempt_count");
    validate_stage3_execution_scheduler_mirrors(
        execution_worker_id.as_deref(),
        execution_token.as_deref(),
        execution_epoch,
        execution_lease_expires_at_unix_ms,
        resume_attempt_count,
        now_unix_ms,
    )?;
    let session = parse_json::<ResourceStage3Session>(row.get("session_payload"))?;
    validate_loaded_resumable_session(&session, expected_owner_id, mirrors)?;
    Ok((session, execution_epoch, resume_attempt_count))
}

fn validate_stage3_execution_scheduler_mirrors(
    execution_worker_id: Option<&str>,
    execution_token: Option<&str>,
    execution_epoch: i64,
    execution_lease_expires_at_unix_ms: Option<i64>,
    resume_attempt_count: i64,
    now_unix_ms: i64,
) -> Result<(), Stage3StorageError> {
    if execution_epoch < 0
        || execution_epoch == i64::MAX
        || resume_attempt_count < 0
        || resume_attempt_count == i64::MAX
    {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    match (
        execution_worker_id,
        execution_token,
        execution_lease_expires_at_unix_ms,
    ) {
        (None, None, None) => {}
        (Some(worker_id), Some(execution_token), Some(lease_expires_at_unix_ms))
            if validate_id(worker_id).is_ok()
                && validate_id(execution_token).is_ok()
                && lease_expires_at_unix_ms > 0
                && lease_expires_at_unix_ms <= now_unix_ms => {}
        _ => return Err(error(Stage3StorageErrorKind::StorageIntegrity)),
    }
    Ok(())
}

fn stage3_claim_error_is_permanent(candidate_error: &Stage3StorageError) -> bool {
    candidate_error.kind() == Stage3StorageErrorKind::StorageIntegrity
}

fn quarantine_stage3_execution_candidate<C: postgres::GenericClient>(
    transaction: &mut C,
    mirrors: &Stage3SessionRowMirrors,
    execution_epoch: i64,
    now_unix_ms: i64,
) -> Result<(), Stage3StorageError> {
    transaction
        .execute(
            INSERT_STAGE3_EXECUTION_QUARANTINE_SQL,
            &[
                &mirrors.owner_id,
                &mirrors.session_id,
                &RESOURCE_STAGE3_EXECUTION_QUARANTINE_REASON,
                &mirrors.state,
                &mirrors.revision,
                &execution_epoch,
                &now_unix_ms,
            ],
        )
        .map_err(map_postgres_error)?;
    let terminalized = transaction
        .execute(
            TERMINALIZE_STAGE3_EXECUTION_QUARANTINE_SQL,
            &[
                &RESOURCE_STAGE3_EXECUTION_QUARANTINE_REASON,
                &now_unix_ms,
                &mirrors.owner_id,
                &mirrors.session_id,
                &mirrors.state,
                &mirrors.revision,
                &execution_epoch,
            ],
        )
        .map_err(map_postgres_error)?;
    if terminalized != 1 {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    Ok(())
}

fn stage3_execution_claim_from_lease_row(
    row: &postgres::Row,
    request: &ClaimStage3ExecutionRequest,
    session: ResourceStage3Session,
) -> Result<Stage3ExecutionClaim, Stage3StorageError> {
    let execution_epoch = from_i64(row.get("execution_epoch"))?;
    let lease_expires_at_unix_ms = from_i64(row.get("execution_lease_expires_at_unix_ms"))?;
    let attempt_count = from_i64(row.get("resume_attempt_count"))?;
    if lease_expires_at_unix_ms != request.lease_expires_at_unix_ms {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    Ok(Stage3ExecutionClaim {
        authority: Stage3ExecutionAuthority {
            owner_id: request.owner_id.clone(),
            session_id: session.session_id.clone(),
            worker_id: request.worker_id.clone(),
            execution_token: request.execution_token.clone(),
            execution_epoch,
            lease_expires_at_unix_ms,
        },
        session,
        attempt_count,
    })
}

fn validate_stage3_session_compare_and_swap(
    expected_revision: u64,
    next: &ResourceStage3Session,
) -> Result<(), Stage3StorageError> {
    next.validate()
        .map_err(|_| error(Stage3StorageErrorKind::InvalidInput))?;
    if expected_revision == 0
        || next.revision != expected_revision.saturating_add(1)
        || next.operation_ordinal == 0
    {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_stage3_session_immutable_transition(
    current: &ResourceStage3Session,
    next: &ResourceStage3Session,
) -> Result<(), Stage3StorageError> {
    if current.owner_id != next.owner_id
        || current.workspace_id != next.workspace_id
        || current.resource_id != next.resource_id
        || current.generation != next.generation
        || current.source != next.source
        || current.read_pipeline != next.read_pipeline
        || current.rag_pipeline != next.rag_pipeline
        || current.prompt_bundle_sha256 != next.prompt_bundle_sha256
        || current.tool_package_id != next.tool_package_id
        || current.tool_package_version != next.tool_package_version
        || current.tool_package_sha256 != next.tool_package_sha256
        || next.operation_ordinal != current.operation_ordinal.saturating_add(1)
    {
        return Err(error(Stage3StorageErrorKind::RevisionConflict));
    }
    Ok(())
}

fn validate_pre_review_material_staging(
    request: &Stage3PreReviewMaterialStagingRequest,
) -> Result<(), Stage3StorageError> {
    request
        .analyzing_session
        .validate()
        .map_err(|_| error(Stage3StorageErrorKind::InvalidInput))?;
    if request.expected_session_revision == 0
        || request.analyzing_session.state != ResourceStage3SessionState::Analyzing
        || request.analyzing_session.revision != request.expected_session_revision
        || request.artifacts.is_empty()
        || request.artifacts.len() > 32
        || request.nodes.is_empty()
        || request.nodes.len() > 10_000
    {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    validate_stage3_material_set(
        &request.analyzing_session,
        &request.artifacts,
        &request.nodes,
        true,
    )?;
    Ok(())
}

fn validate_stage3_material_set(
    session: &ResourceStage3Session,
    artifacts: &[ResourceStage3ArtifactRef],
    nodes: &[Stage3StoredNode],
    pre_review_baseline_only: bool,
) -> Result<u64, Stage3StorageError> {
    let artifact_ids = artifacts
        .iter()
        .map(|artifact| artifact.artifact_id.as_str())
        .collect::<BTreeSet<_>>();
    if artifact_ids.len() != artifacts.len() {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    if pre_review_baseline_only {
        for required in [
            ResourceStage3ArtifactKind::SourceOriginal,
            ResourceStage3ArtifactKind::NormalizedText,
            ResourceStage3ArtifactKind::SourceMap,
            ResourceStage3ArtifactKind::Structure,
            ResourceStage3ArtifactKind::Evidence,
            ResourceStage3ArtifactKind::RetrievalProjection,
        ] {
            if !artifacts.iter().any(|artifact| artifact.kind == required) {
                return Err(error(Stage3StorageErrorKind::InvalidInput));
            }
        }
    }
    for artifact in artifacts {
        artifact
            .validate()
            .map_err(|_| error(Stage3StorageErrorKind::InvalidInput))?;
        if artifact.session_id != session.session_id
            || artifact.generation != session.generation
            || artifact
                .source_artifact_id
                .as_ref()
                .is_some_and(|source_id| !artifact_ids.contains(source_id.as_str()))
            || (pre_review_baseline_only
                && !matches!(
                    artifact.kind,
                    ResourceStage3ArtifactKind::SourceOriginal
                        | ResourceStage3ArtifactKind::NormalizedText
                        | ResourceStage3ArtifactKind::SourceMap
                        | ResourceStage3ArtifactKind::CleanedText
                        | ResourceStage3ArtifactKind::Structure
                        | ResourceStage3ArtifactKind::Evidence
                        | ResourceStage3ArtifactKind::RetrievalProjection
                ))
        {
            return Err(error(Stage3StorageErrorKind::InvalidInput));
        }
    }

    let node_ids = nodes
        .iter()
        .map(|stored| stored.node.node_id.as_str())
        .collect::<BTreeSet<_>>();
    if node_ids.len() != nodes.len() {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    let mut retrievable = 0_u64;
    for stored in nodes {
        stored
            .node
            .validate()
            .map_err(|_| error(Stage3StorageErrorKind::InvalidInput))?;
        if stored.node.session_id != session.session_id
            || !artifact_ids.contains(stored.node.body_artifact_id.as_str())
            || stored
                .node
                .parent_node_id
                .as_ref()
                .is_some_and(|parent_id| !node_ids.contains(parent_id.as_str()))
            || stored.text.as_ref().is_some_and(|text| {
                text.is_empty()
                    || text.len() > 65_536
                    || sha256_hex(text.as_bytes()) != stored.node.body_sha256
            })
            || (stored.node.retrievable && stored.text.is_none())
        {
            return Err(error(Stage3StorageErrorKind::InvalidInput));
        }
        retrievable += u64::from(stored.node.retrievable);
    }
    Ok(retrievable)
}

fn validate_candidate_commit(
    request: &CommitStage3CandidateRequest,
) -> Result<(), Stage3StorageError> {
    request
        .ready_session
        .validate()
        .map_err(|_| error(Stage3StorageErrorKind::InvalidInput))?;
    request
        .candidate
        .validate()
        .map_err(|_| error(Stage3StorageErrorKind::InvalidInput))?;
    request
        .pending
        .validate()
        .map_err(|_| error(Stage3StorageErrorKind::InvalidInput))?;
    if request.expected_session_revision == 0
        || request.ready_session.state != ResourceStage3SessionState::ReadyForReview
        || request.ready_session.revision != request.expected_session_revision.saturating_add(1)
        || request.candidate.state != ResourceStage3CandidateState::ReadyForReview
        || request.candidate.session_id != request.ready_session.session_id
        || request.candidate.generation != request.ready_session.generation
        || request.candidate.source_fence_sha256 != request.ready_session.source.source_fence_sha256
        || request.pending.owner_id != request.ready_session.owner_id
        || request.pending.resource_id != request.ready_session.resource_id
        || request.pending.generation != request.ready_session.generation
        || request.pending.candidate_id != request.candidate.candidate_id
        || request.pending.candidate_manifest_sha256 != request.candidate.manifest_sha256
        || request.artifacts.is_empty()
        || request.nodes.is_empty()
        || request.artifacts.len() != request.candidate.artifact_ids.len()
        || request.nodes.len() as u64 != request.candidate.node_count
    {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }

    let artifact_ids = request
        .artifacts
        .iter()
        .map(|artifact| artifact.artifact_id.as_str())
        .collect::<BTreeSet<_>>();
    if artifact_ids.len() != request.artifacts.len()
        || artifact_ids
            != request
                .candidate
                .artifact_ids
                .iter()
                .map(String::as_str)
                .collect()
    {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    let retrievable = validate_stage3_material_set(
        &request.ready_session,
        &request.artifacts,
        &request.nodes,
        false,
    )?;
    let nodes = request
        .nodes
        .iter()
        .map(|stored| stored.node.clone())
        .collect::<Vec<_>>();
    validate_stage3_new_candidate_materials(&request.artifacts, &nodes, &request.candidate.gates)
        .map_err(|_| error(Stage3StorageErrorKind::InvalidInput))?;
    if retrievable != request.candidate.retrieval_node_count {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_review_pair(
    pending: &ResourceStage3CorpusReviewPending,
    candidate: &ResourceStage3CandidateManifest,
) -> Result<(), Stage3StorageError> {
    pending
        .validate()
        .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
    candidate
        .validate()
        .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
    if pending.candidate_id != candidate.candidate_id
        || pending.candidate_manifest_sha256 != candidate.manifest_sha256
        || pending.generation != candidate.generation
        || pending.source_fence_sha256 != candidate.source_fence_sha256
        || pending.node_count != candidate.node_count
        || pending.retrieval_node_count != candidate.retrieval_node_count
        || pending.artifact_ids != candidate.artifact_ids
        || candidate.state != ResourceStage3CandidateState::ReadyForReview
    {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    Ok(())
}

fn validate_decide_review_request(
    request: &DecideStage3ReviewRequest,
) -> Result<(), Stage3StorageError> {
    validate_id(&request.owner_id)?;
    validate_id(&request.pending_id)?;
    request
        .decision
        .validate()
        .map_err(|_| error(Stage3StorageErrorKind::InvalidInput))?;
    if request.expected_revision == 0 || request.decision.pending_id != request.pending_id {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_loaded_session(
    session: &ResourceStage3Session,
    stored_state: &str,
    stored_revision: i64,
) -> Result<(), Stage3StorageError> {
    session
        .validate()
        .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
    if enum_text(session.state)? != stored_state || to_i64(session.revision)? != stored_revision {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    Ok(())
}

fn validate_resumable_session_list_request(
    owner_id: &str,
    limit: u32,
) -> Result<(), Stage3StorageError> {
    validate_id(owner_id)?;
    if limit == 0 || limit > RESOURCE_STAGE3_RESUMABLE_SESSION_LIMIT_MAX {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_loaded_resumable_session(
    session: &ResourceStage3Session,
    expected_owner_id: &str,
    mirrors: &Stage3SessionRowMirrors,
) -> Result<(), Stage3StorageError> {
    session
        .validate()
        .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
    let stored_source = parse_json::<ResourceStage3SourceRef>(mirrors.source_payload.clone())?;
    let (subject_kind, item_id) = stage3_subject_columns(&session.source.subject);
    let operation_ordinal = u64::try_from(mirrors.operation_ordinal)
        .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))?;
    if !is_stage3_resumable_state(session.state)
        || session.owner_id != expected_owner_id
        || mirrors.owner_id != expected_owner_id
        || session.session_id != mirrors.session_id
        || session.owner_id != mirrors.owner_id
        || session.workspace_id != mirrors.workspace_id
        || session.resource_id != from_i64(mirrors.resource_id)?
        || subject_kind != mirrors.subject_kind
        || item_id != mirrors.item_id.as_deref()
        || session.generation != from_i64(mirrors.generation)?
        || session.source.source_fence_sha256 != mirrors.source_fence_sha256
        || session.source != stored_source
        || enum_text(session.state)? != mirrors.state
        || session.operation_ordinal != operation_ordinal
        || session.revision != from_i64(mirrors.revision)?
        || session.created_at_unix_ms != from_i64(mirrors.created_at_unix_ms)?
        || session.updated_at_unix_ms != from_i64(mirrors.updated_at_unix_ms)?
    {
        return Err(error(Stage3StorageErrorKind::StorageIntegrity));
    }
    Ok(())
}

const fn is_stage3_resumable_state(state: ResourceStage3SessionState) -> bool {
    matches!(
        state,
        ResourceStage3SessionState::Queued
            | ResourceStage3SessionState::Preflight
            | ResourceStage3SessionState::Reading
            | ResourceStage3SessionState::Cleaning
            | ResourceStage3SessionState::Structuring
            | ResourceStage3SessionState::Analyzing
            | ResourceStage3SessionState::Validating
    )
}

fn validate_id(value: &str) -> Result<(), Stage3StorageError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
    {
        return Err(error(Stage3StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn json_value<T: serde::Serialize>(value: &T) -> Result<Value, Stage3StorageError> {
    serde_json::to_value(value).map_err(|_| error(Stage3StorageErrorKind::InvalidInput))
}

fn parse_json<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Stage3StorageError> {
    serde_json::from_value(value).map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))
}

fn enum_text<T: serde::Serialize>(value: T) -> Result<String, Stage3StorageError> {
    match serde_json::to_value(value) {
        Ok(Value::String(value)) => Ok(value),
        _ => Err(error(Stage3StorageErrorKind::StorageIntegrity)),
    }
}

fn to_i64(value: u64) -> Result<i64, Stage3StorageError> {
    i64::try_from(value).map_err(|_| error(Stage3StorageErrorKind::InvalidInput))
}

fn to_nonnegative_i64(value: u64) -> Result<i64, Stage3StorageError> {
    i64::try_from(value).map_err(|_| error(Stage3StorageErrorKind::InvalidInput))
}

fn from_i64(value: i64) -> Result<u64, Stage3StorageError> {
    u64::try_from(value)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| error(Stage3StorageErrorKind::StorageIntegrity))
}

fn positive_decimal_i64(value: &str) -> Result<i64, Stage3StorageError> {
    value
        .parse::<i64>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| error(Stage3StorageErrorKind::StorageIntegrity))
}

fn stage3_lexical_candidate_patterns(query: &str) -> Result<Vec<String>, Stage3StorageError> {
    let tokens = stage3_lexical_query_tokens(query)
        .map_err(|_| error(Stage3StorageErrorKind::InvalidInput))?;
    Ok(tokens
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|token| format!("%{token}%"))
        .collect())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

fn sha256_json(value: &Value) -> Result<String, Stage3StorageError> {
    serde_json::to_vec(value)
        .map(|bytes| sha256_hex(&bytes))
        .map_err(|_| error(Stage3StorageErrorKind::StorageIntegrity))
}

fn map_postgres_error(error_value: postgres::Error) -> Stage3StorageError {
    use postgres::error::SqlState;

    let kind = error_value
        .as_db_error()
        .map(|database_error| database_error.code())
        .map_or(Stage3StorageErrorKind::StorageUnavailable, |code| {
            if code == &SqlState::UNIQUE_VIOLATION {
                Stage3StorageErrorKind::RevisionConflict
            } else if matches!(
                code,
                &SqlState::CHECK_VIOLATION
                    | &SqlState::FOREIGN_KEY_VIOLATION
                    | &SqlState::NOT_NULL_VIOLATION
                    | &SqlState::INVALID_TEXT_REPRESENTATION
            ) {
                Stage3StorageErrorKind::StorageIntegrity
            } else {
                Stage3StorageErrorKind::StorageUnavailable
            }
        });
    error(kind)
}

fn map_resource_review_error(
    review_error: crate::resource_review::ResourceReviewError,
) -> Stage3StorageError {
    let kind = match review_error.kind() {
        ResourceReviewErrorKind::InvalidInput | ResourceReviewErrorKind::PermissionDenied => {
            Stage3StorageErrorKind::InvalidInput
        }
        ResourceReviewErrorKind::NotFound => Stage3StorageErrorKind::NotFound,
        ResourceReviewErrorKind::RevisionConflict | ResourceReviewErrorKind::StateConflict => {
            Stage3StorageErrorKind::RevisionConflict
        }
        ResourceReviewErrorKind::StorageUnavailable => Stage3StorageErrorKind::StorageUnavailable,
        ResourceReviewErrorKind::StorageIntegrity => Stage3StorageErrorKind::StorageIntegrity,
    };
    error(kind)
}

const fn error(kind: Stage3StorageErrorKind) -> Stage3StorageError {
    Stage3StorageError::new(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_owns_real_test_corpus_and_unified_review_registration() {
        for required in [
            "resource_stage3_sessions",
            "resource_stage3_artifacts",
            "resource_stage3_nodes",
            "resource_stage3_candidates",
            "resource_stage3_reviews",
            "resource_stage3_test_corpora",
            "resource_stage3_corpus_nodes",
            "resource_stage3_ocr_experiments",
            "corpus_tier = 'test'",
            "NOT default_query_enabled",
            "to_tsvector('simple', text_body)",
        ] {
            assert!(
                RESOURCE_STAGE3_TEST_KNOWLEDGE_BASE_MIGRATION_SQL.contains(required),
                "missing {required}"
            );
        }
        assert!(!RESOURCE_STAGE3_TEST_KNOWLEDGE_BASE_MIGRATION_SQL.contains("stage1"));
        assert!(!RESOURCE_STAGE3_TEST_KNOWLEDGE_BASE_MIGRATION_SQL.contains("stage2"));
        assert!(
            RESOURCE_STAGE3_TEST_KNOWLEDGE_BASE_MIGRATION_SQL
                .contains("UNIQUE (owner_id, resource_id, generation)")
        );
        assert!(
            RESOURCE_STAGE3_TEST_KNOWLEDGE_BASE_MIGRATION_SQL
                .contains("candidate_id text NOT NULL UNIQUE")
        );
    }

    #[test]
    fn review_decisions_lock_typed_state_session_and_corpus_version() {
        assert!(LOCK_STAGE3_REVIEW_SQL.contains("FOR UPDATE OF r, c"));
        assert!(LOCK_STAGE3_SESSION_SQL.contains("FOR UPDATE"));
        assert!(LOCK_STAGE3_ACTIVE_SOURCE_SQL.contains("s.source_payload"));
        assert!(!LOCK_STAGE3_ACTIVE_SOURCE_SQL.contains("source_fence_sha256 <>"));
        assert!(LOCK_STAGE3_CORPUS_VERSION_SQL.contains("pg_advisory_xact_lock"));
    }

    #[test]
    fn pre_review_staging_is_analyzing_fenced_and_rejects_candidate_only_artifacts() {
        let bytes = b"# Staging\nWorkbench must read these frozen nodes.";
        let source = crate::stage3_service::prepare_stage3_source_ref(
            crate::stage3_service::PrepareStage3SourceRefRequest {
                owner_id: "owner-stage".to_owned(),
                workspace_id: None,
                entry_id: "entry-stage".to_owned(),
                resource_id: 11,
                subject: yichen_contracts::ResourceStage3Subject::Resource,
                credential_revision: 1,
                boundary_kind: yichen_contracts::ResourceBoundaryKind::SingleFile,
                primary_entry_ref: "stage.txt".to_owned(),
                controlled_file_reference_id: "controlled-stage".to_owned(),
                modified_at_unix_ms: 1,
            },
            bytes,
            1024,
        )
        .expect("source")
        .source;
        let mut analyzing = crate::stage3_service::prepare_stage3_session(
            crate::stage3_service::PrepareStage3SessionRequest {
                session_id: "session-stage".to_owned(),
                generation: 1,
                source,
                selection: crate::stage3_service::stage3_default_start_selection(),
                now_unix_ms: 10,
            },
        )
        .expect("session");
        for (state, now) in [
            (ResourceStage3SessionState::Preflight, 11),
            (ResourceStage3SessionState::Reading, 12),
            (ResourceStage3SessionState::Cleaning, 13),
            (ResourceStage3SessionState::Structuring, 14),
            (ResourceStage3SessionState::Analyzing, 15),
        ] {
            analyzing = crate::stage3::advance_stage3_session(
                &analyzing,
                analyzing.revision,
                state,
                None,
                now,
            )
            .expect("transition");
        }
        let baseline = crate::stage3_service::build_stage3_deterministic_baseline(
            &analyzing, bytes, 1024, 1000,
        )
        .expect("baseline");
        let request = Stage3PreReviewMaterialStagingRequest {
            expected_session_revision: analyzing.revision,
            analyzing_session: analyzing,
            artifacts: baseline.artifact_refs(),
            nodes: baseline.nodes,
        };
        validate_pre_review_material_staging(&request).expect("valid staged baseline");

        let mut forbidden = request.clone();
        forbidden.artifacts[0].kind = ResourceStage3ArtifactKind::Analysis;
        assert_eq!(
            validate_pre_review_material_staging(&forbidden)
                .expect_err("analysis is produced only after finalized Workbench drafts")
                .kind(),
            Stage3StorageErrorKind::InvalidInput
        );
    }

    #[test]
    fn generation_allocator_advances_past_newer_independent_runs() {
        assert_eq!(next_stage3_generation(7).expect("next"), 8);
        assert_eq!(
            next_stage3_generation(u64::MAX)
                .expect_err("overflow")
                .kind(),
            Stage3StorageErrorKind::StorageIntegrity
        );
    }

    #[test]
    fn start_receipt_fingerprint_binds_material_source_and_selection_only() {
        let bytes = b"generation seed";
        let source = crate::stage3_service::prepare_stage3_source_ref(
            crate::stage3_service::PrepareStage3SourceRefRequest {
                owner_id: "owner-seed".to_owned(),
                workspace_id: None,
                entry_id: "entry-seed".to_owned(),
                resource_id: 12,
                subject: yichen_contracts::ResourceStage3Subject::Resource,
                credential_revision: 1,
                boundary_kind: yichen_contracts::ResourceBoundaryKind::SingleFile,
                primary_entry_ref: "seed.txt".to_owned(),
                controlled_file_reference_id: "controlled-seed".to_owned(),
                modified_at_unix_ms: 1,
            },
            bytes,
            1024,
        )
        .expect("source")
        .source;
        let requested = crate::stage3_service::prepare_stage3_session(
            crate::stage3_service::PrepareStage3SessionRequest {
                session_id: "session-seed".to_owned(),
                generation: 99_999,
                source,
                selection: crate::stage3_service::stage3_default_start_selection(),
                now_unix_ms: 10,
            },
        )
        .expect("seed");
        let fingerprint =
            compute_stage3_start_request_fingerprint(&requested).expect("fingerprint");
        let mut replay = requested.clone();
        replay.source.credential_revision = 9;
        replay.source.controlled_file_reference_id = "new-controlled-ref".to_owned();
        replay.source.source_fence_sha256 = "f".repeat(64);
        assert_eq!(
            compute_stage3_start_request_fingerprint(&replay).expect("transport replay"),
            fingerprint
        );

        replay.source.content_sha256 = "e".repeat(64);
        assert_ne!(
            compute_stage3_start_request_fingerprint(&replay).expect("material change"),
            fingerprint
        );
        replay = requested.clone();
        replay
            .rag_pipeline
            .as_mut()
            .expect("rag binding")
            .pipeline_version += 1;
        assert_ne!(
            compute_stage3_start_request_fingerprint(&replay).expect("selection change"),
            fingerprint
        );

        let first = allocate_stage3_start_identity("session-seed", 100, &"a".repeat(32))
            .expect("first identity");
        let next_epoch = allocate_stage3_start_identity("session-seed", 101, &"a".repeat(32))
            .expect("next epoch");
        let next_nonce = allocate_stage3_start_identity("session-seed", 100, &"b".repeat(32))
            .expect("next nonce");
        assert_ne!(first, next_epoch);
        assert_ne!(first, next_nonce);
    }

    #[test]
    fn resumable_session_query_is_owner_scoped_bounded_and_stably_ordered() {
        assert!(LIST_STAGE3_RESUMABLE_SESSIONS_SQL.contains("WHERE owner_id = $1"));
        for state in [
            "'queued'",
            "'preflight'",
            "'reading'",
            "'cleaning'",
            "'structuring'",
            "'analyzing'",
            "'validating'",
        ] {
            assert!(
                LIST_STAGE3_RESUMABLE_SESSIONS_SQL.contains(state),
                "missing resumable state {state}"
            );
        }
        for terminal in [
            "'ready_for_review'",
            "'unsupported'",
            "'failed'",
            "'cancelled'",
            "'stale'",
        ] {
            assert!(
                !LIST_STAGE3_RESUMABLE_SESSIONS_SQL.contains(terminal),
                "terminal state leaked into resumable query: {terminal}"
            );
        }
        assert!(
            LIST_STAGE3_RESUMABLE_SESSIONS_SQL
                .contains("ORDER BY created_at_unix_ms ASC, session_id ASC")
        );
        assert!(LIST_STAGE3_RESUMABLE_SESSIONS_SQL.contains("LIMIT $2"));
        assert_eq!(RESOURCE_STAGE3_RESUMABLE_SESSION_LIMIT_MAX, 200);
        assert!(validate_resumable_session_list_request("owner-1", 1).is_ok());
        assert!(validate_resumable_session_list_request("owner-1", 200).is_ok());
        assert_eq!(
            validate_resumable_session_list_request("owner-1", 0)
                .expect_err("zero limit")
                .kind(),
            Stage3StorageErrorKind::InvalidInput
        );
        assert_eq!(
            validate_resumable_session_list_request("owner-1", 201)
                .expect_err("oversized limit")
                .kind(),
            Stage3StorageErrorKind::InvalidInput
        );
    }

    #[test]
    fn durable_execution_claim_is_due_ordered_validated_then_lease_fenced() {
        for required in [
            "FOR UPDATE SKIP LOCKED",
            "resume_not_before_unix_ms <= $2",
            "execution_lease_expires_at_unix_ms <= $2",
            "ORDER BY resume_not_before_unix_ms ASC, updated_at_unix_ms ASC, session_id ASC",
        ] {
            assert!(
                CLAIM_NEXT_STAGE3_EXECUTION_SQL.contains(required),
                "missing durable claim fence: {required}"
            );
        }
        for required in [
            "execution_epoch = execution_epoch + 1",
            "resume_attempt_count = resume_attempt_count + 1",
            "state = $6",
            "revision = $7",
            "execution_epoch = $8",
            "resume_attempt_count = $9",
            "execution_lease_expires_at_unix_ms <= $10",
        ] {
            assert!(
                LEASE_STAGE3_EXECUTION_CANDIDATE_SQL.contains(required),
                "missing post-validation lease fence: {required}"
            );
        }
        for required in [
            "execution_worker_id",
            "execution_token",
            "execution_epoch",
            "execution_lease_expires_at_unix_ms",
            "resume_not_before_unix_ms",
            "resume_attempt_count",
            "resource_stage3_sessions_owner_resume_due",
        ] {
            assert!(
                RESOURCE_STAGE3_DURABLE_EXECUTION_MIGRATION_SQL.contains(required),
                "missing v31 scheduler field: {required}"
            );
        }
    }

    #[test]
    fn seventeenth_due_session_is_not_hidden_behind_a_fixed_oldest_window() {
        assert!(CLAIM_NEXT_STAGE3_EXECUTION_SQL.contains("LIMIT 1"));
        assert!(!CLAIM_NEXT_STAGE3_EXECUTION_SQL.contains("LIMIT $3"));
        assert!(!CLAIM_NEXT_STAGE3_EXECUTION_SQL.contains("created_at_unix_ms ASC"));
        assert!(
            CLAIM_NEXT_STAGE3_EXECUTION_SQL
                .contains("ORDER BY resume_not_before_unix_ms ASC, updated_at_unix_ms ASC")
        );
        assert!(RELEASE_STAGE3_EXECUTION_SQL.contains("resume_not_before_unix_ms = $1"));
        assert!(RELEASE_STAGE3_EXECUTION_SQL.contains("execution_worker_id = NULL"));
    }

    #[test]
    fn corrupt_head_is_quarantined_and_scan_reaches_the_next_valid_candidate() {
        let mut inspected = 0_u32;
        let selected = scan_stage3_execution_candidates(|| {
            inspected += 1;
            Ok(match inspected {
                1 => Some(Stage3ExecutionCandidateScan::Quarantined),
                2 => Some(Stage3ExecutionCandidateScan::Claim("valid-next")),
                _ => None,
            })
        })
        .expect("scan must continue after a durable quarantine");

        assert_eq!(selected, Some("valid-next"));
        assert_eq!(inspected, 2);
        const { assert!(RESOURCE_STAGE3_EXECUTION_CLAIM_SCAN_LIMIT >= 2) };
    }

    #[test]
    fn invalid_candidate_has_no_lease_grant_and_quarantine_is_idempotent() {
        for forbidden in [
            "execution_epoch = execution_epoch + 1",
            "resume_attempt_count = resume_attempt_count + 1",
            "execution_worker_id = $",
            "execution_token = $",
        ] {
            assert!(
                !TERMINALIZE_STAGE3_EXECUTION_QUARANTINE_SQL.contains(forbidden),
                "quarantine accidentally grants execution authority: {forbidden}"
            );
        }
        assert!(TERMINALIZE_STAGE3_EXECUTION_QUARANTINE_SQL.contains("execution_worker_id = NULL"));
        assert!(TERMINALIZE_STAGE3_EXECUTION_QUARANTINE_SQL.contains("state = 'failed'"));
        assert!(INSERT_STAGE3_EXECUTION_QUARANTINE_SQL.contains("ON CONFLICT"));
        assert!(INSERT_STAGE3_EXECUTION_QUARANTINE_SQL.contains("DO NOTHING"));
        assert!(
            RESOURCE_STAGE3_EXECUTION_QUARANTINE_MIGRATION_SQL
                .contains("PRIMARY KEY (owner_id, session_id)")
        );
        assert!(
            RESOURCE_STAGE3_EXECUTION_QUARANTINE_MIGRATION_SQL.contains("quarantined_at_unix_ms")
        );
        assert!(!RESOURCE_STAGE3_EXECUTION_QUARANTINE_MIGRATION_SQL.contains("payload jsonb"));
        for (version, sql) in [
            (
                39,
                crate::workbench_cancel_outbox::RESOURCE_WORKBENCH_CANCEL_OUTBOX_MIGRATION_SQL,
            ),
            (
                40,
                crate::stage2_storage::RESOURCE_STAGE2_DURABLE_EXECUTION_MIGRATION_SQL,
            ),
            (41, RESOURCE_STAGE3_EXECUTION_QUARANTINE_MIGRATION_SQL),
        ] {
            yichen_postgres_runtime::MigrationDefinition::new(version, sql)
                .unwrap_or_else(|_| panic!("v{version} migration must be valid"));
        }

        validate_stage3_execution_scheduler_mirrors(None, None, 0, None, 0, 1_000)
            .expect("new unleased row");
        validate_stage3_execution_scheduler_mirrors(
            Some("old-worker"),
            Some("old-token"),
            3,
            Some(999),
            4,
            1_000,
        )
        .expect("expired complete lease tuple");
        for invalid in [
            validate_stage3_execution_scheduler_mirrors(
                Some("orphan-worker"),
                None,
                1,
                Some(999),
                1,
                1_000,
            ),
            validate_stage3_execution_scheduler_mirrors(None, None, i64::MAX, None, 1, 1_000),
            validate_stage3_execution_scheduler_mirrors(
                Some("worker"),
                Some("token"),
                1,
                Some(1_001),
                1,
                1_000,
            ),
        ] {
            assert_eq!(
                invalid.expect_err("invalid scheduler mirror tuple").kind(),
                Stage3StorageErrorKind::StorageIntegrity
            );
        }
    }

    #[test]
    fn quarantine_terminalization_enqueues_both_stage3_lanes_via_shared_outbox() {
        let outbox = crate::workbench_cancel_outbox::RESOURCE_WORKBENCH_CANCEL_OUTBOX_MIGRATION_SQL;
        assert!(outbox.contains("AFTER UPDATE OF state"));
        assert!(outbox.contains("NEW.state IN ('cancelled', 'failed', 'stale')"));
        assert!(outbox.contains("'stage3_session'"));
        assert!(outbox.contains("enqueue_resource_workbench_cancel"));
        assert!(TERMINALIZE_STAGE3_EXECUTION_QUARANTINE_SQL.contains("state = 'failed'"));
    }

    #[test]
    fn transient_candidate_error_is_never_classified_for_quarantine() {
        assert!(stage3_claim_error_is_permanent(&error(
            Stage3StorageErrorKind::StorageIntegrity
        )));
        assert!(!stage3_claim_error_is_permanent(&error(
            Stage3StorageErrorKind::StorageUnavailable
        )));
        assert!(!stage3_claim_error_is_permanent(&error(
            Stage3StorageErrorKind::RevisionConflict
        )));
    }

    #[test]
    fn lease_renewal_and_release_require_the_same_live_epoch_token() {
        for required in [
            "execution_worker_id = $4",
            "execution_token = $5",
            "execution_epoch = $6",
            "execution_lease_expires_at_unix_ms >= $7",
        ] {
            assert!(
                RENEW_STAGE3_EXECUTION_SQL.contains(required),
                "renewal lost fence {required}"
            );
        }
        for required in [
            "execution_worker_id = $5",
            "execution_token = $6",
            "execution_epoch = $7",
            "execution_lease_expires_at_unix_ms >= $8",
        ] {
            assert!(
                RELEASE_STAGE3_EXECUTION_SQL.contains(required),
                "release lost fence {required}"
            );
        }
    }

    #[test]
    fn execution_claim_and_release_validation_rejects_unbounded_or_expired_leases() {
        let valid = ClaimStage3ExecutionRequest {
            owner_id: "owner-1".to_owned(),
            worker_id: "worker-1".to_owned(),
            execution_token: "token-1".to_owned(),
            now_unix_ms: 1_000,
            lease_expires_at_unix_ms: 121_000,
        };
        validate_execution_claim_request(&valid).expect("bounded lease");
        let mut unbounded = valid.clone();
        unbounded.lease_expires_at_unix_ms = 1_000 + 15 * 60 * 1_000 + 1;
        assert_eq!(
            validate_execution_claim_request(&unbounded)
                .expect_err("unbounded lease")
                .kind(),
            Stage3StorageErrorKind::InvalidInput
        );
        let authority = Stage3ExecutionAuthority {
            owner_id: valid.owner_id,
            session_id: "session-1".to_owned(),
            worker_id: valid.worker_id,
            execution_token: valid.execution_token,
            execution_epoch: 1,
            lease_expires_at_unix_ms: 2_000,
        };
        validate_execution_authority(&authority, 2_000).expect("last valid instant");
        assert_eq!(
            validate_execution_authority(&authority, 2_001)
                .expect_err("expired authority")
                .kind(),
            Stage3StorageErrorKind::InvalidInput
        );
    }

    #[test]
    fn resumable_session_rows_recheck_owner_state_and_relational_mirrors() {
        let bytes = b"# Resume\nA bounded Stage 3 source.";
        let source = crate::stage3_service::prepare_stage3_source_ref(
            crate::stage3_service::PrepareStage3SourceRefRequest {
                owner_id: "owner-1".to_owned(),
                workspace_id: Some("workspace-1".to_owned()),
                entry_id: "entry-1".to_owned(),
                resource_id: 7,
                subject: yichen_contracts::ResourceStage3Subject::Resource,
                credential_revision: 2,
                boundary_kind: yichen_contracts::ResourceBoundaryKind::SingleFile,
                primary_entry_ref: "resume.txt".to_owned(),
                controlled_file_reference_id: "file-ref-1".to_owned(),
                modified_at_unix_ms: 1,
            },
            bytes,
            1024,
        )
        .expect("prepared source")
        .source;
        let session = crate::stage3_service::prepare_stage3_session(
            crate::stage3_service::PrepareStage3SessionRequest {
                session_id: "session-resume".to_owned(),
                generation: 3,
                source,
                selection: crate::stage3_service::stage3_default_start_selection(),
                now_unix_ms: 5,
            },
        )
        .expect("queued session");
        let mirrors = Stage3SessionRowMirrors {
            session_id: session.session_id.clone(),
            owner_id: session.owner_id.clone(),
            workspace_id: session.workspace_id.clone(),
            resource_id: i64::try_from(session.resource_id).expect("resource id"),
            subject_kind: "resource".to_owned(),
            item_id: None,
            generation: i64::try_from(session.generation).expect("generation"),
            source_fence_sha256: session.source.source_fence_sha256.clone(),
            source_payload: serde_json::to_value(&session.source).expect("source json"),
            state: enum_text(session.state).expect("state"),
            operation_ordinal: i64::try_from(session.operation_ordinal).expect("ordinal"),
            revision: i64::try_from(session.revision).expect("revision"),
            created_at_unix_ms: i64::try_from(session.created_at_unix_ms).expect("created"),
            updated_at_unix_ms: i64::try_from(session.updated_at_unix_ms).expect("updated"),
        };
        validate_loaded_resumable_session(&session, "owner-1", &mirrors).expect("consistent row");

        assert_eq!(
            validate_loaded_resumable_session(&session, "owner-2", &mirrors)
                .expect_err("owner drift")
                .kind(),
            Stage3StorageErrorKind::StorageIntegrity
        );
        let mut revision_drift = mirrors.clone();
        revision_drift.revision += 1;
        assert_eq!(
            validate_loaded_resumable_session(&session, "owner-1", &revision_drift)
                .expect_err("revision mirror drift")
                .kind(),
            Stage3StorageErrorKind::StorageIntegrity
        );
        let mut terminal = session;
        terminal.state = ResourceStage3SessionState::ReadyForReview;
        assert_eq!(
            validate_loaded_resumable_session(&terminal, "owner-1", &mirrors)
                .expect_err("terminal session")
                .kind(),
            Stage3StorageErrorKind::StorageIntegrity
        );
    }

    #[test]
    fn typed_publication_requires_the_common_header_to_be_published() {
        assert_eq!(
            stage3_common_publication_disposition(ResourceReviewState::Published)
                .expect("published"),
            Stage3CommonPublicationDisposition::Published
        );
        assert_eq!(
            stage3_common_publication_disposition(ResourceReviewState::IntegrityBlocked)
                .expect("blocked is a committed disposition"),
            Stage3CommonPublicationDisposition::IntegrityBlocked
        );
        assert_eq!(
            stage3_common_publication_disposition(ResourceReviewState::Pending)
                .expect_err("pending cannot authorize typed publication")
                .kind(),
            Stage3StorageErrorKind::StorageIntegrity
        );
    }

    #[test]
    fn source_fence_batch_stage3_stale_preserves_historical_decision() {
        assert!(stage3_review_decision_shape_is_valid("stale", false));
        assert!(stage3_review_decision_shape_is_valid("stale", true));
        assert!(stage3_review_decision_shape_is_valid("pending", false));
        assert!(!stage3_review_decision_shape_is_valid("pending", true));
        assert!(stage3_review_decision_shape_is_valid("published", true));
        assert!(!stage3_review_decision_shape_is_valid("published", false));
    }

    #[test]
    fn source_fence_batch_v32_retains_history_and_adds_active_head() {
        assert!(
            RESOURCE_STAGE2_STAGE3_SOURCE_FENCE_MIGRATION_SQL
                .contains("resource_stage3_test_corpus_heads")
        );
        assert!(
            RESOURCE_STAGE2_STAGE3_SOURCE_FENCE_MIGRATION_SQL
                .contains("receipt_payload IS NULL OR publishing_payload IS NOT NULL")
        );
        assert!(RESOURCE_STAGE2_STAGE3_SOURCE_FENCE_MIGRATION_SQL.contains("OR state = 'stale'"));
    }

    #[test]
    fn item_subject_v42_replaces_resource_only_uniqueness_with_exact_subject_fences() {
        assert!(
            yichen_postgres_runtime::MigrationDefinition::new(
                42,
                RESOURCE_STAGE3_ITEM_SUBJECT_MIGRATION_SQL,
            )
            .is_ok(),
            "v42 must pass the runtime migration safety check"
        );
        for required in [
            "resource_review_units_stage_subject_shape_check",
            "stage_id = 'stage3' AND classification_id IS NULL",
            "DROP CONSTRAINT IF EXISTS resource_stage3_sessions_owner_id_resource_id_generation_key",
            "UNIQUE NULLS NOT DISTINCT (owner_id, resource_id, subject_kind, item_id, generation)",
            "DROP CONSTRAINT IF EXISTS resource_stage3_test_corpus_heads_pkey",
            "DROP CONSTRAINT IF EXISTS resource_stage3_test_corpus_heads_subject_key",
            "UNIQUE NULLS NOT DISTINCT (owner_id, resource_id, subject_kind, item_id)",
        ] {
            assert!(RESOURCE_STAGE3_ITEM_SUBJECT_MIGRATION_SQL.contains(required));
        }
        assert!(LOCK_STAGE3_ACTIVE_SOURCE_SQL.contains("corpus.subject_kind = h.subject_kind"));
        assert!(
            LOCK_STAGE3_ACTIVE_SOURCE_SQL.contains("corpus.item_id IS NOT DISTINCT FROM h.item_id")
        );
        assert!(LOCK_STAGE3_ACTIVE_SOURCE_SQL.contains("s.subject_kind = h.subject_kind"));
        assert!(LOCK_STAGE3_ACTIVE_SOURCE_SQL.contains("s.item_id IS NOT DISTINCT FROM h.item_id"));
        assert!(QUERY_STAGE3_TEST_CORPUS_SQL.contains("published.subject_kind = h.subject_kind"));
        assert!(
            QUERY_STAGE3_TEST_CORPUS_SQL
                .contains("published.item_id IS NOT DISTINCT FROM h.item_id")
        );
    }

    #[test]
    fn artifact_cleanup_v36_is_durable_owner_scoped_and_lease_claimed() {
        for required in [
            "resource_stage3_artifact_cleanup_queue",
            "PRIMARY KEY (owner_id, session_id)",
            "generation bigint NOT NULL",
            "quarantine_id bigint NOT NULL UNIQUE",
            "claim_epoch bigint NOT NULL DEFAULT 0",
            "claim_expires_at_unix_ms",
            "last_error_code",
            "completed_at_unix_ms",
            "WHERE completed_at_unix_ms IS NULL",
        ] {
            assert!(RESOURCE_STAGE3_ARTIFACT_CLEANUP_MIGRATION_SQL.contains(required));
        }
        assert!(CLAIM_STAGE3_ARTIFACT_CLEANUPS_SQL.contains("FOR UPDATE OF cleanup SKIP LOCKED"));
        assert!(CLAIM_STAGE3_ARTIFACT_CLEANUPS_SQL.contains("claim_expires_at_unix_ms <= $4"));
        assert!(CLAIM_STAGE3_ARTIFACT_CLEANUPS_SQL.contains("claim_epoch + 1"));
        assert!(CLAIM_STAGE3_ARTIFACT_CLEANUPS_SQL.contains("NOT EXISTS"));
        for required in [
            "cleanup.resource_id = $3",
            "cleanup.generation = $4",
            "cleanup.source_fence_sha256 = $5",
            "cleanup.quarantine_id = $6",
            "cleanup.claim_epoch = $9",
            "cleanup.claim_expires_at_unix_ms = $10",
        ] {
            assert!(VERIFY_STAGE3_ARTIFACT_CLEANUP_CLAIM_SQL.contains(required));
        }
        assert!(ACK_STAGE3_ARTIFACT_CLEANUP_SQL.starts_with("\nUPDATE"));
        assert!(ACK_STAGE3_ARTIFACT_CLEANUP_SQL.contains("completed_at_unix_ms = $1"));
        assert!(!ACK_STAGE3_ARTIFACT_CLEANUP_SQL.contains("DELETE"));
        assert!(RELEASE_STAGE3_ARTIFACT_CLEANUP_SQL.contains("claim_epoch = $8"));
        assert!(RELEASE_STAGE3_ARTIFACT_CLEANUP_SQL.contains("claim_expires_at_unix_ms = $9"));
        assert!(LOCK_STAGE3_ARTIFACT_CLEANUP_SESSION_SQL.contains("pg_advisory_xact_lock(2305"));
    }

    #[test]
    fn start_receipt_v37_is_bounded_and_cleanup_retention_is_strictly_longer() {
        for required in [
            "resource_stage3_start_command_receipts",
            "PRIMARY KEY (owner_id, command_key)",
            "UNIQUE (owner_id, session_id)",
            "request_fingerprint_sha256",
            "identity_epoch bigint NOT NULL",
            "expires_at_unix_ms",
            "retired_at_unix_ms",
            "octet_length(session_payload::text) <= 262144",
            "DROP CONSTRAINT IF EXISTS resource_stage3_sessions_owner_id_idempotency_key_key",
        ] {
            assert!(RESOURCE_STAGE3_START_RECEIPT_MIGRATION_SQL.contains(required));
        }
        const {
            assert!(
                RESOURCE_STAGE3_CLEANUP_TOMBSTONE_RETENTION_MS
                    > RESOURCE_STAGE3_START_RECEIPT_TTL_MS
            )
        };
        assert!(COMPACT_STAGE3_START_RECEIPTS_SQL.contains("expires_at_unix_ms <= $2"));
        assert!(COMPACT_STAGE3_START_RECEIPTS_SQL.contains("FOR UPDATE OF receipt SKIP LOCKED"));
        assert!(COMPACT_STAGE3_START_RECEIPTS_SQL.contains("session.state IN"));
        assert!(COMPACT_STAGE3_CLEANUP_TOMBSTONES_SQL.contains("completed_at_unix_ms <= $2"));
        assert!(COMPACT_STAGE3_CLEANUP_TOMBSTONES_SQL.contains("start_command_receipts"));
        assert!(
            COMPACT_STAGE3_CLEANUP_TOMBSTONES_SQL
                .matches("NOT EXISTS")
                .count()
                >= 2
        );
        assert!(LOCK_STAGE3_START_COMMAND_SQL.contains("pg_advisory_xact_lock(2306"));
    }

    #[test]
    fn artifact_cleanup_claim_requires_a_live_full_authority_fence() {
        let claim = Stage3ArtifactCleanupClaim {
            authority: Stage3ArtifactCleanupAuthority {
                owner_id: "owner-cleanup".to_owned(),
                session_id: "session-cleanup".to_owned(),
                worker_id: "worker-cleanup".to_owned(),
                claim_token: "token-cleanup".to_owned(),
                claim_epoch: 2,
                claim_expires_at_unix_ms: 2_000,
            },
            resource_id: 7,
            generation: 3,
            source_fence_sha256: "a".repeat(64),
            quarantine_id: 11,
            attempt_count: 1,
        };
        validate_stage3_artifact_cleanup_claim(&claim, 2_000).expect("last valid instant");
        assert_eq!(
            validate_stage3_artifact_cleanup_claim(&claim, 2_001)
                .expect_err("expired claim must fail closed")
                .kind(),
            Stage3StorageErrorKind::InvalidInput
        );
        let mut invalid_source_fence = claim.clone();
        invalid_source_fence.source_fence_sha256 = "A".repeat(64);
        assert_eq!(
            validate_stage3_artifact_cleanup_claim(&invalid_source_fence, 1_999)
                .expect_err("source fence must be canonical")
                .kind(),
            Stage3StorageErrorKind::InvalidInput
        );
        let mut missing_generation = claim;
        missing_generation.generation = 0;
        assert_eq!(
            validate_stage3_artifact_cleanup_claim(&missing_generation, 1_999)
                .expect_err("source identity must be complete")
                .kind(),
            Stage3StorageErrorKind::InvalidInput
        );
    }

    #[test]
    fn stale_review_retires_only_the_head_owned_by_its_candidate() {
        assert!(DELETE_STAGE3_ACTIVE_HEAD_FOR_CANDIDATE_SQL.contains("corpus.candidate_id = $5"));
        assert!(DELETE_STAGE3_ACTIVE_HEAD_FOR_CANDIDATE_SQL.contains("h.subject_kind = $3"));
        assert!(
            DELETE_STAGE3_ACTIVE_HEAD_FOR_CANDIDATE_SQL
                .contains("h.item_id IS NOT DISTINCT FROM $4")
        );
        assert!(
            DELETE_STAGE3_ACTIVE_HEAD_FOR_CANDIDATE_SQL.contains("corpus.corpus_id = h.corpus_id")
        );
        assert!(
            DELETE_STAGE3_ACTIVE_HEAD_FOR_CANDIDATE_SQL
                .contains("corpus.corpus_version = h.corpus_version")
        );
    }

    #[test]
    fn lexical_candidate_patterns_use_any_bm25_token_without_a_fixed_window() {
        assert_eq!(
            stage3_lexical_candidate_patterns("Justice 城邦").expect("patterns"),
            vec!["%justice%", "%城%", "%城邦%", "%邦%"]
        );
        assert!(QUERY_STAGE3_TEST_CORPUS_SQL.contains("ILIKE ANY($3::text[])"));
        assert!(!QUERY_STAGE3_TEST_CORPUS_SQL.contains("plainto_tsquery"));
        assert!(!QUERY_STAGE3_TEST_CORPUS_SQL.contains("LIMIT"));
    }

    #[test]
    fn storage_error_kinds_are_stable() {
        assert_eq!(
            error(Stage3StorageErrorKind::RevisionConflict).kind(),
            Stage3StorageErrorKind::RevisionConflict
        );
    }
}
