use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LlmToolboxRoute, RESOURCE_STAGE2_MAX_NODES, ResourceIndexClassificationDefinition,
    ResourceIndexPipelineFieldContract, ResourceIndexPublishedSection, ResourceIndexReadRequest,
    ResourceIndexSchemaManifest, ResourceManagerResourceInfo, ResourceStage2AuthoringBinding,
    ResourceStage2CandidateStatus, ResourceStage2ClassificationCatalogAggregate,
    ResourceStage2NodeState, ResourceStage2PackageRunState, ResourceStage2PendingField,
    ResourceStage2PipelineCatalogAggregate, ResourceStage2Session, ResourceStage2SessionState,
    ResourceStage2Stage1FactContext, ResourceStage2Stage1SourceRef,
    ResourceStage2ToolTrustedContext, ResourceStage2VerificationStatus,
};

use crate::stage1_direct::read_stage1_direct_published_roster;
use crate::stage2::{
    RESOURCE_STAGE1_PUBLICATION_STAGE_ID, Stage2CleanupCounts, Stage2DomainError,
    Stage2DomainErrorKind, Stage2RunWriteStore, prepare_stage2_session,
    resolve_stage2_pipeline_for_stage1, stage1_classification_catalog_version_key,
    validate_stage2_catalogs, validate_stage2_classification_catalog_for_storage,
    validate_stage2_pipeline_catalog_for_storage, validate_stage2_pipeline_coverage_for_stage1,
};
use crate::stage2_read_adapter::{
    Stage2ReadAdapterError, build_stage2_stage1_fact_context, select_stage1_published_source,
    stage2_stage1_source_classification,
};
use crate::storage::{
    PostgresResourceIdentityStore, ResourceIdentityError, ResourceIdentityErrorKind,
    ensure_stage2_pending_review_gate_open_in_transaction,
    lock_pending_review_owner_in_transaction,
};
use crate::temporary_index_commit::read_existing_index_document;
use crate::unified_index_reader::ResourceIndexReadService;
use crate::{CredentialFileLock, read_package, recover_backup};

const STAGE2_PACKAGE_CANCEL_RECONCILE_SQL: &str = "WITH aggregate AS (
     SELECT package.package_run_id,
            CASE
                WHEN package.state = 'paused'
                 AND NOT bool_or(session.state IN ('running', 'cancelling')) THEN 'paused'
                WHEN package.state = 'cancelling'
                 AND bool_or(session.state IN ('prepared', 'running', 'paused', 'cancelling'))
                    THEN 'cancelling'
                WHEN bool_or(session.state = 'cancelling') THEN 'cancelling'
                WHEN bool_or(session.state = 'running') THEN 'running'
                WHEN bool_or(session.state = 'prepared') THEN 'prepared'
                WHEN bool_or(session.state = 'paused') THEN 'paused'
                WHEN bool_or(session.state IN ('failed', 'frozen')) THEN 'failed'
                WHEN bool_or(session.state = 'cancelled') THEN 'cancelled'
                ELSE 'completed'
            END AS next_state
       FROM yichen_resource.resource_stage2_package_runs package
       JOIN yichen_resource.resource_stage2_package_items item
         ON item.package_run_id = package.package_run_id
       JOIN yichen_resource.resource_stage2_sessions session
         ON session.session_id = item.session_id
      WHERE package.package_run_id = $1 AND package.owner_id = $2
      GROUP BY package.package_run_id, package.state
 )
 UPDATE yichen_resource.resource_stage2_package_runs package
    SET state = aggregate.next_state,
        revision = package.revision + 1,
        updated_at_unix_ms = GREATEST(package.updated_at_unix_ms, $3)
   FROM aggregate
  WHERE package.package_run_id = aggregate.package_run_id
    AND package.owner_id = $2";

/// Cross-process ownership for the Stage 2 resident scheduler. An independent
/// heartbeat renews the lease while a scheduled tick may be blocked in the
/// managed-sidecar request boundary.
pub const RESOURCE_STAGE2_DURABLE_EXECUTION_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_resource.resource_stage2_sessions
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

CREATE INDEX IF NOT EXISTS resource_stage2_sessions_owner_resume_due
ON yichen_resource.resource_stage2_sessions(
    owner_id, resume_not_before_unix_ms, updated_at_unix_ms, session_id
)
WHERE state IN ('prepared', 'running', 'cancelling');
"#;

/// Package-level Stage 2 admission and the exact protected Workbench context
/// required to recover a live child after a desktop or sidecar restart. Item
/// rows are an immutable execution plan; they are never an alternate start
/// surface.
pub const RESOURCE_STAGE2_PACKAGE_EXECUTION_MIGRATION_SQL: &str = r#"
ALTER TABLE yichen_resource.resource_stage2_sessions
    ADD COLUMN IF NOT EXISTS active_workbench_context jsonb CHECK (
        active_workbench_context IS NULL OR (
            jsonb_typeof(active_workbench_context) = 'object'
            AND octet_length(active_workbench_context::text) <= 65536
        )
    );

CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage2_package_runs (
    package_run_id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    resource_id bigint NOT NULL REFERENCES yichen_resource.identities(resource_id),
    package_key text NOT NULL CHECK (length(package_key) BETWEEN 1 AND 256),
    generation bigint NOT NULL CHECK (generation > 0),
    revision bigint NOT NULL CHECK (revision > 0),
    state text NOT NULL CHECK (state IN (
        'prepared', 'running', 'paused', 'cancelling',
        'completed', 'failed', 'cancelled'
    )),
    idempotency_key text NOT NULL CHECK (length(idempotency_key) BETWEEN 1 AND 128),
    admission_fingerprint text CHECK (
        admission_fingerprint IS NULL OR (
            length(admission_fingerprint) = 64
            AND admission_fingerprint ~ '^[0-9a-f]{64}$'
        )
    ),
    frozen_route jsonb CHECK (
        frozen_route IS NULL OR (
            jsonb_typeof(frozen_route) = 'object'
            AND octet_length(frozen_route::text) <= 8192
        )
    ),
    legacy_backfill boolean NOT NULL DEFAULT false,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    UNIQUE (owner_id, idempotency_key),
    UNIQUE (owner_id, resource_id, generation)
);

ALTER TABLE yichen_resource.resource_stage2_package_runs
    ADD COLUMN IF NOT EXISTS frozen_route jsonb CHECK (
        frozen_route IS NULL OR (
            jsonb_typeof(frozen_route) = 'object'
            AND octet_length(frozen_route::text) <= 8192
        )
    ),
    ADD COLUMN IF NOT EXISTS admission_fingerprint text CHECK (
        admission_fingerprint IS NULL OR (
            length(admission_fingerprint) = 64
            AND admission_fingerprint ~ '^[0-9a-f]{64}$'
        )
    );

-- Routes were not frozen before this migration. Existing live rows cannot be
-- recovered against a mutable default without changing their execution
-- authority, so fence those sessions and their parents terminally.
UPDATE yichen_resource.resource_stage2_sessions
   SET state = 'frozen',
       revision = revision + 1,
       execution_worker_id = NULL,
       execution_token = NULL,
       execution_lease_expires_at_unix_ms = NULL,
       execution_epoch = execution_epoch + 1,
       active_workbench_context = NULL,
       updated_at_unix_ms = GREATEST(
           updated_at_unix_ms,
           (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
       )
 WHERE state IN ('prepared', 'running', 'paused', 'cancelling');

UPDATE yichen_resource.resource_stage2_package_runs
   SET state = CASE
           WHEN state IN ('prepared', 'running', 'paused', 'cancelling') THEN 'failed'
           ELSE state
       END,
       revision = CASE
           WHEN state IN ('prepared', 'running', 'paused', 'cancelling') THEN revision + 1
           ELSE revision
       END,
       legacy_backfill = true,
       updated_at_unix_ms = GREATEST(
           updated_at_unix_ms,
           (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
       )
 WHERE frozen_route IS NULL;

ALTER TABLE yichen_resource.resource_stage2_package_runs
    ADD CONSTRAINT resource_stage2_new_package_has_frozen_route CHECK (
        legacy_backfill OR frozen_route IS NOT NULL
    );

CREATE UNIQUE INDEX IF NOT EXISTS resource_stage2_one_active_package_run
ON yichen_resource.resource_stage2_package_runs(owner_id, resource_id)
WHERE NOT legacy_backfill
  AND state IN ('prepared', 'running', 'paused', 'cancelling');

CREATE INDEX IF NOT EXISTS resource_stage2_package_runs_owner_resource
ON yichen_resource.resource_stage2_package_runs(
    owner_id, resource_id, generation, package_run_id
);

CREATE TABLE IF NOT EXISTS yichen_resource.resource_stage2_package_items (
    package_run_id bigint NOT NULL
        REFERENCES yichen_resource.resource_stage2_package_runs(package_run_id) ON DELETE CASCADE,
    ordinal bigint NOT NULL CHECK (ordinal > 0),
    item_id text NOT NULL CHECK (length(item_id) BETWEEN 1 AND 128),
    session_id bigint NOT NULL UNIQUE
        REFERENCES yichen_resource.resource_stage2_sessions(session_id) ON DELETE RESTRICT,
    PRIMARY KEY (package_run_id, ordinal)
);

CREATE INDEX IF NOT EXISTS resource_stage2_package_items_item
ON yichen_resource.resource_stage2_package_items(package_run_id, item_id);

DROP INDEX IF EXISTS yichen_resource.resource_stage2_sessions_owner_resume_due;
CREATE INDEX resource_stage2_sessions_owner_resume_due
ON yichen_resource.resource_stage2_sessions(
    owner_id, resume_not_before_unix_ms, updated_at_unix_ms, session_id
)
WHERE state IN ('prepared', 'running', 'paused', 'cancelling');

-- Give historical item sessions a synthetic package parent without changing
-- their execution state. New admissions use the non-legacy uniqueness fence.
INSERT INTO yichen_resource.resource_stage2_package_runs(
    owner_id, resource_id, package_key, generation, revision, state,
    idempotency_key, legacy_backfill, created_at_unix_ms, updated_at_unix_ms
)
SELECT owner_id, resource_id, 'legacy-resource-' || resource_id::text, generation,
       GREATEST(MAX(revision), 1),
       CASE
           WHEN bool_or(state = 'cancelling') THEN 'cancelling'
           WHEN bool_or(state = 'running') THEN 'running'
           WHEN bool_or(state = 'prepared') THEN 'prepared'
           WHEN bool_or(state = 'paused') THEN 'paused'
           WHEN bool_or(state IN ('failed', 'frozen')) THEN 'failed'
           WHEN bool_or(state = 'cancelled') THEN 'cancelled'
           ELSE 'completed'
       END,
       'stage2-legacy-' || md5(owner_id || ':' || resource_id::text || ':' || generation::text),
       true, MIN(created_at_unix_ms), MAX(updated_at_unix_ms)
FROM yichen_resource.resource_stage2_sessions
GROUP BY owner_id, resource_id, generation
ON CONFLICT (owner_id, resource_id, generation) DO NOTHING;

INSERT INTO yichen_resource.resource_stage2_package_items(
    package_run_id, ordinal, item_id, session_id
)
SELECT package.package_run_id,
       row_number() OVER (
           PARTITION BY package.package_run_id
           ORDER BY session.item_id, session.session_id
       ),
       session.item_id, session.session_id
FROM yichen_resource.resource_stage2_sessions session
JOIN yichen_resource.resource_stage2_package_runs package
  ON package.owner_id = session.owner_id
 AND package.resource_id = session.resource_id
 AND package.generation = session.generation
LEFT JOIN yichen_resource.resource_stage2_package_items existing
  ON existing.session_id = session.session_id
WHERE existing.session_id IS NULL
ON CONFLICT (session_id) DO NOTHING;

CREATE OR REPLACE FUNCTION yichen_resource.sync_stage2_package_run_from_session()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    WITH parent AS (
        SELECT package.package_run_id, package.state
          FROM yichen_resource.resource_stage2_package_items item
          JOIN yichen_resource.resource_stage2_package_runs package
            ON package.package_run_id = item.package_run_id
         WHERE item.session_id = NEW.session_id
    ), aggregate AS (
        SELECT parent.package_run_id,
               CASE
                   WHEN parent.state = 'paused'
                    AND NOT bool_or(session.state IN ('running', 'cancelling')) THEN 'paused'
                   WHEN parent.state = 'cancelling'
                    AND bool_or(session.state IN ('prepared', 'running', 'paused', 'cancelling'))
                       THEN 'cancelling'
                   WHEN bool_or(session.state = 'cancelling') THEN 'cancelling'
                   WHEN bool_or(session.state = 'running') THEN 'running'
                   WHEN bool_or(session.state = 'prepared') THEN 'prepared'
                   WHEN bool_or(session.state = 'paused') THEN 'paused'
                   WHEN bool_or(session.state IN ('failed', 'frozen')) THEN 'failed'
                   WHEN bool_or(session.state = 'cancelled') THEN 'cancelled'
                   ELSE 'completed'
               END AS next_state
          FROM parent
          JOIN yichen_resource.resource_stage2_package_items item
            ON item.package_run_id = parent.package_run_id
          JOIN yichen_resource.resource_stage2_sessions session
            ON session.session_id = item.session_id
         GROUP BY parent.package_run_id, parent.state
    )
    UPDATE yichen_resource.resource_stage2_package_runs package
       SET state = aggregate.next_state,
           revision = revision + 1,
           updated_at_unix_ms = GREATEST(updated_at_unix_ms, NEW.updated_at_unix_ms)
      FROM aggregate
     WHERE package.package_run_id = aggregate.package_run_id;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS resource_stage2_sync_package_run
ON yichen_resource.resource_stage2_sessions;
CREATE TRIGGER resource_stage2_sync_package_run
AFTER UPDATE OF state, nodes ON yichen_resource.resource_stage2_sessions
FOR EACH ROW EXECUTE FUNCTION yichen_resource.sync_stage2_package_run_from_session();
"#;

pub const RESOURCE_STAGE2_EXECUTION_LEASE_MS_MAX: u64 = 5 * 60 * 1_000;

const FENCE_CLAIMED_STAGE2_RUN_CLEANUP_SQL: &str = "UPDATE yichen_resource.resource_stage2_sessions
     SET updated_at_unix_ms = updated_at_unix_ms
     WHERE session_id = $1 AND owner_id = $2
       AND execution_worker_id = $3 AND execution_token = $4
       AND execution_epoch = $5
       AND execution_lease_expires_at_unix_ms >=
           (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2ExecutionAuthority {
    pub owner_id: String,
    pub session_id: u64,
    pub worker_id: String,
    pub execution_token: String,
    pub execution_epoch: u64,
    pub lease_expires_at_unix_ms: u64,
    pub resume_attempt_count: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedStage2SessionAdmission {
    pub request: CreateStage2SessionRequest,
    pub stage1_fact_context: ResourceStage2Stage1FactContext,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage2PackageAdmission {
    pub package_key: String,
    pub resource_id: u64,
    pub expected_record_revision: u64,
    pub idempotency_key: String,
    pub frozen_route: LlmToolboxRoute,
    pub items: Vec<PreparedStage2SessionAdmission>,
    pub now_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2PackageRunRecord {
    pub package_run_id: u64,
    pub owner_id: String,
    pub resource_id: u64,
    pub package_key: String,
    pub generation: u64,
    pub revision: u64,
    pub state: ResourceStage2PackageRunState,
    pub frozen_route: Option<LlmToolboxRoute>,
    pub session_ids: Vec<u64>,
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage2PackageControl {
    Pause,
    Resume,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage2StorageErrorKind {
    InvalidInput,
    NotFound,
    SourceNotVerified,
    ReviewPending,
    RevisionConflict,
    StorageUnavailable,
    StorageIntegrity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2StorageError {
    kind: Stage2StorageErrorKind,
    code: &'static str,
    safe_detail: Option<String>,
}

impl Stage2StorageError {
    #[must_use]
    pub const fn kind(&self) -> Stage2StorageErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }

    #[must_use]
    pub fn safe_detail(&self) -> Option<&str> {
        self.safe_detail.as_deref()
    }
}

impl fmt::Display for Stage2StorageError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.code)?;
        if let Some(detail) = self.safe_detail.as_deref() {
            write!(formatter, ": {detail}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Stage2StorageError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage2AggregateKind {
    ClassificationCatalog,
    PipelineCatalog,
}

impl Stage2AggregateKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ClassificationCatalog => "classification_catalog",
            Self::PipelineCatalog => "pipeline_catalog",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage2AggregateRecord {
    pub aggregate_id: u64,
    pub owner_id: String,
    pub kind: Stage2AggregateKind,
    pub generation: u64,
    pub revision: u64,
    pub payload: Value,
    pub active_authoring_binding: Option<ResourceStage2AuthoringBinding>,
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stage2AggregatePayload {
    ClassificationCatalog(ResourceStage2ClassificationCatalogAggregate),
    PipelineCatalog(ResourceStage2PipelineCatalogAggregate),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage2LoadedAggregate {
    pub aggregate_id: u64,
    pub owner_id: String,
    pub kind: Stage2AggregateKind,
    pub generation: u64,
    pub revision: u64,
    pub payload: Stage2AggregatePayload,
    pub active_authoring_binding: Option<ResourceStage2AuthoringBinding>,
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageNeutralPublicationPairSelector {
    pub owner_id: String,
    pub record_id: String,
    pub publication_revision: u64,
    pub data_revision: u64,
    pub index_revision: u64,
    pub resource_id: u64,
    pub item_id: String,
    pub stage_id: String,
    pub schema_manifest_sha256: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreateStage2SessionRequest {
    pub source: StageNeutralPublicationPairSelector,
    pub classification_catalog_version: u64,
    pub classification_id: String,
    pub pipeline_id: String,
    pub pipeline_version: u64,
    pub output_schema_manifest_sha256: String,
    pub generation: u64,
    pub nodes: Vec<ResourceStage2NodeState>,
    pub idempotency_key: String,
    pub now_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2SessionRecord {
    pub session_id: u64,
    pub owner_id: String,
    pub resource_id: u64,
    pub item_id: String,
    pub revision: u64,
    pub state: ResourceStage2SessionState,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage2CandidateFieldWrite {
    pub field_id: String,
    pub field_contract: ResourceIndexPipelineFieldContract,
    pub status: ResourceStage2CandidateStatus,
    pub values: Vec<Value>,
    pub source_refs: Vec<String>,
    pub expected_revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2VerificationFieldWrite {
    pub field_id: String,
    pub status: ResourceStage2VerificationStatus,
    pub note: String,
    pub expected_revision: u64,
}

impl PostgresResourceIdentityStore {
    /// Fast UX probe for Stage 2 starts. The package-run transaction repeats
    /// this exact entry-scoped check while holding the same review-owner lock.
    pub fn ensure_stage2_entry_review_gate_open(
        &self,
        owner_id: &str,
        entry_ids: &[String],
        resource_ids: &[u64],
    ) -> Result<(), Stage2StorageError> {
        let resource_ids = resource_ids
            .iter()
            .copied()
            .map(to_i64)
            .collect::<Result<Vec<_>, _>>()?;
        let mut client = self
            .try_client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
            .ok_or_else(|| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        transaction
            .batch_execute("SET LOCAL statement_timeout = '3s'; SET LOCAL lock_timeout = '1s'")
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        ensure_stage2_pending_review_gate_open_in_transaction(
            &mut transaction,
            owner_id,
            entry_ids,
            &resource_ids,
        )
        .map_err(stage2_review_gate_storage_error)?;
        transaction
            .commit()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        Ok(())
    }

    /// Creates or replaces the classification and pipeline catalogs as one
    /// owner-scoped CAS. The two catalogs form one routing truth, so a seed
    /// install or built-in upgrade must never expose a half-updated pair.
    pub fn put_stage2_catalog_pair(
        &self,
        owner_id: &str,
        expected_classification_revision: u64,
        classifications: &ResourceStage2ClassificationCatalogAggregate,
        expected_pipeline_revision: u64,
        pipelines: &ResourceStage2PipelineCatalogAggregate,
        now_unix_ms: u64,
    ) -> Result<(), Stage2StorageError> {
        validate_id(owner_id)?;
        if now_unix_ms == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        validate_stage2_catalogs(classifications, pipelines)
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        let classifications_json = serde_json::to_value(classifications)
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        let pipelines_json = serde_json::to_value(pipelines)
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;

        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(2202, hashtext($1))",
                &[&owner_id],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let rows = transaction
            .query(
                "SELECT aggregate_kind, generation, revision, payload,
                        active_authoring_binding
                 FROM yichen_resource.resource_stage2_aggregates
                 WHERE owner_id = $1
                 ORDER BY aggregate_kind
                 FOR UPDATE",
                &[&owner_id],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;

        if rows.is_empty() {
            if expected_classification_revision != 0 || expected_pipeline_revision != 0 {
                return Err(error(Stage2StorageErrorKind::RevisionConflict));
            }
            let inserted = transaction
                .execute(
                    "INSERT INTO yichen_resource.resource_stage2_aggregates(
                        owner_id, aggregate_kind, generation, revision, payload,
                        updated_at_unix_ms
                     ) VALUES
                        ($1, 'classification_catalog', $2, 1, $3, $4),
                        ($1, 'pipeline_catalog', $5, 1, $6, $4)",
                    &[
                        &owner_id,
                        &to_i64(classifications.generation)?,
                        &classifications_json,
                        &to_i64(now_unix_ms)?,
                        &to_i64(pipelines.generation)?,
                        &pipelines_json,
                    ],
                )
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
            if inserted != 2 {
                return Err(error(Stage2StorageErrorKind::RevisionConflict));
            }
        } else {
            if rows.len() != 2
                || expected_classification_revision == 0
                || expected_pipeline_revision == 0
            {
                return Err(error(Stage2StorageErrorKind::RevisionConflict));
            }
            let mut current_classifications = None;
            let mut current_pipelines = None;
            for row in rows {
                let kind = parse_aggregate_kind(row.get::<_, String>(0).as_str())?;
                let revision = from_i64(row.get(2))?;
                let payload = parse_aggregate_payload(kind, row.get(3))?;
                let active_binding = row
                    .get::<_, Option<Value>>(4)
                    .map(serde_json::from_value::<ResourceStage2AuthoringBinding>)
                    .transpose()
                    .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?;
                if active_binding
                    .as_ref()
                    .is_some_and(|binding| binding.expires_at_unix_ms > now_unix_ms)
                {
                    return Err(error(Stage2StorageErrorKind::RevisionConflict));
                }
                match payload {
                    Stage2AggregatePayload::ClassificationCatalog(value)
                        if revision == expected_classification_revision =>
                    {
                        current_classifications = Some(value);
                    }
                    Stage2AggregatePayload::PipelineCatalog(value)
                        if revision == expected_pipeline_revision =>
                    {
                        current_pipelines = Some(value);
                    }
                    _ => return Err(error(Stage2StorageErrorKind::RevisionConflict)),
                }
            }
            let current_classifications = current_classifications
                .ok_or_else(|| error(Stage2StorageErrorKind::StorageIntegrity))?;
            let current_pipelines =
                current_pipelines.ok_or_else(|| error(Stage2StorageErrorKind::StorageIntegrity))?;
            validate_append_only_aggregate(
                &Stage2AggregatePayload::ClassificationCatalog(current_classifications),
                &Stage2AggregatePayload::ClassificationCatalog(classifications.clone()),
            )?;
            validate_append_only_aggregate(
                &Stage2AggregatePayload::PipelineCatalog(current_pipelines),
                &Stage2AggregatePayload::PipelineCatalog(pipelines.clone()),
            )?;

            let classifications_changed = transaction
                .execute(
                    "UPDATE yichen_resource.resource_stage2_aggregates
                     SET generation = $3, revision = revision + 1, payload = $4,
                         updated_at_unix_ms = $5
                     WHERE owner_id = $1 AND aggregate_kind = 'classification_catalog'
                       AND revision = $2",
                    &[
                        &owner_id,
                        &to_i64(expected_classification_revision)?,
                        &to_i64(classifications.generation)?,
                        &classifications_json,
                        &to_i64(now_unix_ms)?,
                    ],
                )
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
            let pipelines_changed = transaction
                .execute(
                    "UPDATE yichen_resource.resource_stage2_aggregates
                     SET generation = $3, revision = revision + 1, payload = $4,
                         updated_at_unix_ms = $5
                     WHERE owner_id = $1 AND aggregate_kind = 'pipeline_catalog'
                       AND revision = $2",
                    &[
                        &owner_id,
                        &to_i64(expected_pipeline_revision)?,
                        &to_i64(pipelines.generation)?,
                        &pipelines_json,
                        &to_i64(now_unix_ms)?,
                    ],
                )
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
            if classifications_changed != 1 || pipelines_changed != 1 {
                return Err(error(Stage2StorageErrorKind::RevisionConflict));
            }
        }
        transaction
            .commit()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        Ok(())
    }

    /// Stores either of the two configuration aggregates. `expected_revision`
    /// is zero only for creation; all later writes use one simple CAS counter.
    #[allow(clippy::too_many_arguments)]
    pub fn put_stage2_aggregate(
        &self,
        owner_id: &str,
        kind: Stage2AggregateKind,
        expected_revision: u64,
        generation: u64,
        payload: &Value,
        authoring_binding: Option<&ResourceStage2AuthoringBinding>,
        now_unix_ms: u64,
    ) -> Result<Stage2AggregateRecord, Stage2StorageError> {
        validate_id(owner_id)?;
        if generation == 0 || now_unix_ms == 0 || !payload.is_object() {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let parsed_payload = parse_aggregate_payload(kind, payload.clone())
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        if aggregate_payload_generation(&parsed_payload) != generation {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        // Catalog creation is rare. One owner-scoped advisory transaction lock
        // closes the two-empty-row initialization race without another table.
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(2202, hashtext($1))",
                &[&owner_id],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let existing_rows = transaction
            .query(
                "SELECT aggregate_id, aggregate_kind, generation, revision, payload,
                        active_authoring_binding
                 FROM yichen_resource.resource_stage2_aggregates
                 WHERE owner_id = $1
                 ORDER BY aggregate_kind
                 FOR UPDATE",
                &[&owner_id],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let mut existing_target: Option<(
            u64,
            u64,
            u64,
            Stage2AggregatePayload,
            Option<ResourceStage2AuthoringBinding>,
        )> = None;
        let mut other: Option<Stage2AggregatePayload> = None;
        for existing in existing_rows {
            let existing_kind = parse_aggregate_kind(existing.get::<_, String>(1).as_str())?;
            let existing_payload = parse_aggregate_payload(existing_kind, existing.get(4))?;
            let active_binding = existing
                .get::<_, Option<Value>>(5)
                .map(serde_json::from_value)
                .transpose()
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
            if existing_kind == kind {
                existing_target = Some((
                    from_i64(existing.get(0))?,
                    from_i64(existing.get(2))?,
                    from_i64(existing.get(3))?,
                    existing_payload,
                    active_binding,
                ));
            } else {
                other = Some(existing_payload);
            }
        }
        match (&existing_target, expected_revision) {
            (None, 0) => {}
            (Some((_, current_generation, revision, current, _)), requested)
                if *revision == requested && generation >= *current_generation =>
            {
                validate_append_only_aggregate(current, &parsed_payload)?;
            }
            _ => return Err(error(Stage2StorageErrorKind::RevisionConflict)),
        }
        if let Some(binding) = authoring_binding {
            validate_authoring_binding(binding)?;
            let Some((aggregate_id, _, revision, _, active)) = &existing_target else {
                return Err(error(Stage2StorageErrorKind::RevisionConflict));
            };
            if active.as_ref() != Some(binding)
                || binding.target_id != aggregate_id.to_string()
                || binding.expected_revision != *revision
                || binding.expires_at_unix_ms <= now_unix_ms
            {
                return Err(error(Stage2StorageErrorKind::RevisionConflict));
            }
        } else if existing_target
            .as_ref()
            .is_some_and(|(_, _, _, _, active)| {
                active
                    .as_ref()
                    .is_some_and(|binding| binding.expires_at_unix_ms > now_unix_ms)
            })
        {
            return Err(error(Stage2StorageErrorKind::RevisionConflict));
        }
        validate_cross_catalog_candidate(&parsed_payload, other.as_ref())?;

        let row = if expected_revision == 0 {
            transaction.query_opt(
                "INSERT INTO yichen_resource.resource_stage2_aggregates(
                    owner_id, aggregate_kind, generation, revision, payload, updated_at_unix_ms
                 ) VALUES ($1, $2, $3, 1, $4, $5)
                 ON CONFLICT (owner_id, aggregate_kind) DO NOTHING
                 RETURNING aggregate_id, owner_id, generation, revision, payload,
                           active_authoring_binding, updated_at_unix_ms",
                &[
                    &owner_id,
                    &kind.as_str(),
                    &to_i64(generation)?,
                    payload,
                    &to_i64(now_unix_ms)?,
                ],
            )
        } else if let Some(binding) = authoring_binding {
            let mut next_binding = binding.clone();
            next_binding.expected_revision = expected_revision
                .checked_add(1)
                .ok_or_else(|| error(Stage2StorageErrorKind::RevisionConflict))?;
            let next_binding = serde_json::to_value(next_binding)
                .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
            let current_binding = serde_json::to_value(binding)
                .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
            transaction.query_opt(
                "UPDATE yichen_resource.resource_stage2_aggregates
                 SET generation = $3, revision = revision + 1, payload = $4,
                     active_authoring_binding = $7, updated_at_unix_ms = $5
                 WHERE owner_id = $1 AND aggregate_kind = $2 AND revision = $6
                   AND active_authoring_binding = $8
                   AND (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint < $9
                 RETURNING aggregate_id, owner_id, generation, revision, payload,
                           active_authoring_binding, updated_at_unix_ms",
                &[
                    &owner_id,
                    &kind.as_str(),
                    &to_i64(generation)?,
                    payload,
                    &to_i64(now_unix_ms)?,
                    &to_i64(expected_revision)?,
                    &next_binding,
                    &current_binding,
                    &to_i64(binding.expires_at_unix_ms)?,
                ],
            )
        } else {
            transaction.query_opt(
                "UPDATE yichen_resource.resource_stage2_aggregates
                 SET generation = $3, revision = revision + 1, payload = $4,
                     updated_at_unix_ms = $5
                 WHERE owner_id = $1 AND aggregate_kind = $2 AND revision = $6
                 RETURNING aggregate_id, owner_id, generation, revision, payload,
                           active_authoring_binding, updated_at_unix_ms",
                &[
                    &owner_id,
                    &kind.as_str(),
                    &to_i64(generation)?,
                    payload,
                    &to_i64(now_unix_ms)?,
                    &to_i64(expected_revision)?,
                ],
            )
        }
        .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
        .ok_or_else(|| error(Stage2StorageErrorKind::RevisionConflict))?;
        let result = Stage2AggregateRecord {
            aggregate_id: from_i64(row.get(0))?,
            owner_id: row.get(1),
            kind,
            generation: from_i64(row.get(2))?,
            revision: from_i64(row.get(3))?,
            payload: row.get(4),
            active_authoring_binding: row
                .get::<_, Option<Value>>(5)
                .map(serde_json::from_value)
                .transpose()
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?,
            updated_at_unix_ms: from_i64(row.get(6))?,
        };
        transaction
            .commit()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        Ok(result)
    }

    pub fn load_stage2_aggregate(
        &self,
        owner_id: &str,
        kind: Stage2AggregateKind,
    ) -> Result<Option<Stage2LoadedAggregate>, Stage2StorageError> {
        validate_id(owner_id)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let row = client
            .query_opt(
                "SELECT aggregate_id, owner_id, generation, revision, payload,
                        active_authoring_binding, updated_at_unix_ms
                 FROM yichen_resource.resource_stage2_aggregates
                 WHERE owner_id = $1 AND aggregate_kind = $2",
                &[&owner_id, &kind.as_str()],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        row.as_ref()
            .map(|row| {
                let payload = parse_aggregate_payload(kind, row.get(4))?;
                Ok(Stage2LoadedAggregate {
                    aggregate_id: from_i64(row.get(0))?,
                    owner_id: row.get(1),
                    kind,
                    generation: from_i64(row.get(2))?,
                    revision: from_i64(row.get(3))?,
                    payload,
                    active_authoring_binding: row
                        .get::<_, Option<Value>>(5)
                        .map(serde_json::from_value)
                        .transpose()
                        .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?,
                    updated_at_unix_ms: from_i64(row.get(6))?,
                })
            })
            .transpose()
    }

    pub fn acquire_stage2_authoring_binding(
        &self,
        owner_id: &str,
        kind: Stage2AggregateKind,
        aggregate_id: u64,
        generation: u64,
        binding: &ResourceStage2AuthoringBinding,
        now_unix_ms: u64,
    ) -> Result<(), Stage2StorageError> {
        validate_id(owner_id)?;
        validate_authoring_binding(binding)?;
        if aggregate_id == 0
            || generation == 0
            || now_unix_ms == 0
            || binding.target_id != aggregate_id.to_string()
            || binding.expires_at_unix_ms <= now_unix_ms
        {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let binding_json = serde_json::to_value(binding)
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let changed = client
            .execute(
                "UPDATE yichen_resource.resource_stage2_aggregates
                 SET active_authoring_binding = $7, updated_at_unix_ms = $6
                 WHERE aggregate_id = $1 AND owner_id = $2 AND aggregate_kind = $3
                   AND generation = $4 AND revision = $5
                   AND (active_authoring_binding IS NULL OR
                        (active_authoring_binding->>'expires_at_unix_ms')::numeric <= $6)",
                &[
                    &to_i64(aggregate_id)?,
                    &owner_id,
                    &kind.as_str(),
                    &to_i64(generation)?,
                    &to_i64(binding.expected_revision)?,
                    &to_i64(now_unix_ms)?,
                    &binding_json,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        if changed == 1 {
            Ok(())
        } else {
            Err(error(Stage2StorageErrorKind::RevisionConflict))
        }
    }

    pub fn clear_stage2_authoring_binding(
        &self,
        owner_id: &str,
        kind: Stage2AggregateKind,
        aggregate_id: u64,
        binding: &ResourceStage2AuthoringBinding,
        now_unix_ms: u64,
    ) -> Result<(), Stage2StorageError> {
        validate_id(owner_id)?;
        validate_authoring_binding(binding)?;
        if aggregate_id == 0 || now_unix_ms == 0 || binding.target_id != aggregate_id.to_string() {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let binding_json = serde_json::to_value(binding)
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let changed = client
            .execute(
                "UPDATE yichen_resource.resource_stage2_aggregates
                 SET active_authoring_binding = NULL, updated_at_unix_ms = $6
                 WHERE aggregate_id = $1 AND owner_id = $2 AND aggregate_kind = $3
                   AND revision = $4 AND active_authoring_binding = $5",
                &[
                    &to_i64(aggregate_id)?,
                    &owner_id,
                    &kind.as_str(),
                    &to_i64(binding.expected_revision)?,
                    &binding_json,
                    &to_i64(now_unix_ms)?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        if changed == 1 {
            Ok(())
        } else {
            Err(error(Stage2StorageErrorKind::RevisionConflict))
        }
    }

    /// Creates a process session from the exact Stage 1 source and fact context
    /// already admitted by the credential-backed public gate.
    pub(crate) fn create_stage2_session(
        &self,
        request: &CreateStage2SessionRequest,
        stage1_fact_context: &ResourceStage2Stage1FactContext,
    ) -> Result<Stage2SessionRecord, Stage2StorageError> {
        validate_create_session(request)?;
        stage1_fact_context
            .validate()
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        if stage1_fact_context
            .resolved_classification
            .classification_id
            != request.classification_id
        {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let nodes = serde_json::to_value(&request.nodes)
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        let stage1_fact_context_json = serde_json::to_value(stage1_fact_context)
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(2202, hashtext($1))",
                &[&request.source.owner_id],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let mut trusted_request = request.clone();
        let generation_was_allocated = trusted_request.generation == 0;
        if generation_was_allocated {
            if let Some(existing) =
                query_conflicting_stage2_session(&mut transaction, &trusted_request)?
            {
                if !session_conflict_matches_request(
                    &existing,
                    &trusted_request,
                    &nodes,
                    &stage1_fact_context_json,
                )? {
                    return Err(error(Stage2StorageErrorKind::RevisionConflict));
                }
                let record = parse_session_row(&existing)?;
                transaction
                    .commit()
                    .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
                return Ok(record);
            }
            trusted_request.generation = allocate_stage2_force_generation(
                &mut transaction,
                &trusted_request,
                &stage1_fact_context_json,
            )?;
        }
        let request = &trusted_request;
        if let Some(existing) = query_conflicting_stage2_session(&mut transaction, request)? {
            if !session_conflict_matches_request(
                &existing,
                request,
                &nodes,
                &stage1_fact_context_json,
            )? {
                return Err(error(Stage2StorageErrorKind::RevisionConflict));
            }
            let record = parse_session_row(&existing)?;
            transaction
                .commit()
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
            return Ok(record);
        }
        if !generation_was_allocated {
            validate_stage2_generation_predecessor(
                &mut transaction,
                request,
                &stage1_fact_context_json,
            )?;
        }
        let pipelines =
            query_locked_stage2_pipeline_catalog(&mut transaction, &request.source.owner_id)?;
        validate_session_against_locked_catalog(request, stage1_fact_context, &pipelines)?;
        let inserted = transaction
            .query_opt(
                "INSERT INTO yichen_resource.resource_stage2_sessions(
                    owner_id, resource_id, item_id, source_record_id,
                    source_publication_revision, source_data_revision,
                    source_index_revision, source_stage_id,
                    source_schema_manifest_sha256, classification_catalog_version,
                    classification_id, pipeline_id, pipeline_version,
                    output_schema_manifest_sha256, generation, revision, state, nodes,
                    stage1_fact_context, idempotency_key,
                    created_at_unix_ms, updated_at_unix_ms
                 ) VALUES (
                    $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
                    $13, $14, $15, 1, 'prepared', $16, $17, $18, $19, $19
                 )
                 ON CONFLICT DO NOTHING
                 RETURNING session_id, owner_id, resource_id, item_id, revision, state",
                &[
                    &request.source.owner_id,
                    &to_i64(request.source.resource_id)?,
                    &request.source.item_id,
                    &request.source.record_id,
                    &to_i64(request.source.publication_revision)?,
                    &to_i64(request.source.data_revision)?,
                    &to_i64(request.source.index_revision)?,
                    &request.source.stage_id,
                    &request.source.schema_manifest_sha256,
                    &to_i64(request.classification_catalog_version)?,
                    &request.classification_id,
                    &request.pipeline_id,
                    &to_i64(request.pipeline_version)?,
                    &request.output_schema_manifest_sha256,
                    &to_i64(request.generation)?,
                    &nodes,
                    &stage1_fact_context_json,
                    &request.idempotency_key,
                    &to_i64(request.now_unix_ms)?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let row = match inserted {
            Some(row) => row,
            None => {
                let conflict = query_conflicting_stage2_session(&mut transaction, request)?
                    .ok_or_else(|| error(Stage2StorageErrorKind::RevisionConflict))?;
                if !session_conflict_matches_request(
                    &conflict,
                    request,
                    &nodes,
                    &stage1_fact_context_json,
                )? {
                    return Err(error(Stage2StorageErrorKind::RevisionConflict));
                }
                conflict
            }
        };
        transaction
            .commit()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        parse_session_row(&row)
    }

    /// Public Stage 2 creation gate. The current credential-backed published
    /// section is the sole Stage 1 qualification authority; local publication
    /// receipts are not part of this decision.
    pub fn prepare_stage2_session_from_published_source(
        &self,
        credential_path: &Path,
        read_request: &ResourceIndexReadRequest,
        current_manifests: &[ResourceIndexSchemaManifest],
        request: &CreateStage2SessionRequest,
    ) -> Result<PreparedStage2SessionAdmission, Stage2StorageError> {
        validate_public_create_session(request)?;
        let original = ResourceIndexReadService::read_credential(
            credential_path,
            read_request,
            current_manifests,
        )
        .map_err(|_| error(Stage2StorageErrorKind::SourceNotVerified))?;
        let eligible = select_stage1_published_source(read_request, &original, &request.source)
            .map_err(|_| error(Stage2StorageErrorKind::SourceNotVerified))?;
        let source_classification = stage2_stage1_source_classification(&eligible.section)
            .map_err(|_| error(Stage2StorageErrorKind::SourceNotVerified))?;
        let stage1_manifest =
            read_frozen_stage1_manifest_from_credential(credential_path, &request.source)?;
        if !stage1_manifest
            .classification_definitions
            .iter()
            .any(|definition| definition == &source_classification)
        {
            return Err(error(Stage2StorageErrorKind::SourceNotVerified));
        }
        let pipelines = self
            .load_stage2_aggregate(
                &request.source.owner_id,
                Stage2AggregateKind::PipelineCatalog,
            )?
            .and_then(|aggregate| match aggregate.payload {
                Stage2AggregatePayload::PipelineCatalog(pipelines) => Some(pipelines),
                Stage2AggregatePayload::ClassificationCatalog(_) => None,
            })
            .ok_or_else(|| error(Stage2StorageErrorKind::NotFound))?;
        validate_stage2_pipeline_coverage_for_stage1(
            &stage1_manifest.classification_definitions,
            &pipelines,
        )
        .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        let stage1_catalog_version_key =
            stage1_classification_catalog_version_key(&request.source.schema_manifest_sha256)
                .map_err(|_| error(Stage2StorageErrorKind::SourceNotVerified))?;
        let resolved = resolve_stage2_pipeline_for_stage1(
            &source_classification,
            stage1_catalog_version_key,
            &pipelines,
        )
        .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        if request.classification_id != source_classification.classification_id {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let stage1_fact_context =
            build_stage2_stage1_fact_context(&eligible.section, &resolved.classification)
                .map_err(fact_context_storage_error)?;
        let source = ResourceStage2Stage1SourceRef {
            record_id: request.source.record_id.clone(),
            publication_revision: request.source.publication_revision,
            data_revision: request.source.data_revision,
            index_revision: request.source.index_revision,
            stage_id: request.source.stage_id.clone(),
            schema_manifest_sha256: request.source.schema_manifest_sha256.clone(),
        };
        let prepared = prepare_stage2_session(
            "1",
            &request.source.owner_id,
            request.source.resource_id,
            &request.source.item_id,
            source,
            stage1_fact_context.clone(),
            &resolved,
        )
        .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        let trusted = CreateStage2SessionRequest {
            source: request.source.clone(),
            classification_catalog_version: prepared.classification_catalog_version,
            classification_id: prepared.classification_id,
            pipeline_id: prepared.pipeline_id,
            pipeline_version: prepared.pipeline_version,
            output_schema_manifest_sha256: prepared.output_schema_manifest_sha256,
            generation: request.generation,
            nodes: prepared.nodes,
            idempotency_key: request.idempotency_key.clone(),
            now_unix_ms: request.now_unix_ms,
        };
        let roster =
            read_stage1_direct_published_roster(credential_path, request.source.resource_id)
                .map_err(|_| error(Stage2StorageErrorKind::SourceNotVerified))?
                .ok_or_else(|| error(Stage2StorageErrorKind::SourceNotVerified))?;
        if !roster.entries().any(|entry| {
            entry.item_id == request.source.item_id
                && entry.record_id == request.source.record_id
                && entry.publication_revision == request.source.publication_revision
                && entry.data_revision == request.source.data_revision
                && entry.index_revision == request.source.index_revision
                && entry.stage_id == request.source.stage_id
                && entry.schema_manifest_sha256 == request.source.schema_manifest_sha256
        }) {
            return Err(error(Stage2StorageErrorKind::SourceNotVerified));
        }
        Ok(PreparedStage2SessionAdmission {
            request: trusted,
            stage1_fact_context,
        })
    }

    pub fn create_stage2_session_from_published_source(
        &self,
        credential_path: &Path,
        read_request: &ResourceIndexReadRequest,
        current_manifests: &[ResourceIndexSchemaManifest],
        request: &CreateStage2SessionRequest,
    ) -> Result<Stage2SessionRecord, Stage2StorageError> {
        let prepared = self.prepare_stage2_session_from_published_source(
            credential_path,
            read_request,
            current_manifests,
            request,
        )?;
        self.create_stage2_session(&prepared.request, &prepared.stage1_fact_context)
    }

    /// Atomically admits one start command. Every package and every selected
    /// item is prevalidated before this method is called; this transaction
    /// rechecks database-owned fences, allocates one monotonic generation per
    /// package, and commits either the complete plan or no rows.
    pub fn create_stage2_package_runs(
        &self,
        admissions: &[Stage2PackageAdmission],
    ) -> Result<Vec<Stage2PackageRunRecord>, Stage2StorageError> {
        let owner_id = validate_stage2_package_admissions(admissions)?;
        let mut client = self
            .try_client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
            .ok_or_else(|| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        transaction
            .batch_execute("SET LOCAL statement_timeout = '3s'; SET LOCAL lock_timeout = '1s'")
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        // Every pending-review writer takes this lock first. Taking it before
        // the Stage 2 package lock closes the admission/writer TOCTOU window
        // without introducing a lock-order inversion.
        lock_pending_review_owner_in_transaction(&mut transaction, &owner_id)
            .map_err(stage2_review_gate_storage_error)?;
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(2202, hashtext($1))",
                &[&owner_id],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;

        let replay_rows = admissions
            .iter()
            .map(|admission| {
                query_stage2_package_run_by_idempotency(
                    &mut transaction,
                    &owner_id,
                    &admission.idempotency_key,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        if replay_rows.iter().any(Option::is_some) {
            if replay_rows.iter().any(Option::is_none) {
                return Err(error(Stage2StorageErrorKind::RevisionConflict));
            }
            let records = replay_rows
                .into_iter()
                .zip(admissions)
                .map(|(row, admission)| {
                    let row = row.expect("all replay rows are present");
                    stage2_package_record_from_row(&mut transaction, &row, Some(admission))
                })
                .collect::<Result<Vec<_>, _>>()?;
            transaction
                .commit()
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
            return Ok(records);
        }

        let selected_entry_ids = admissions
            .iter()
            .map(|admission| admission.package_key.clone())
            .collect::<Vec<_>>();
        let selected_resource_ids = admissions
            .iter()
            .map(|admission| to_i64(admission.resource_id))
            .collect::<Result<Vec<_>, _>>()?;
        ensure_stage2_pending_review_gate_open_in_transaction(
            &mut transaction,
            &owner_id,
            &selected_entry_ids,
            &selected_resource_ids,
        )
        .map_err(stage2_review_gate_storage_error)?;

        let catalog_resources = transaction
            .query_opt(
                "SELECT resources
                 FROM yichen_resource.catalogs
                 WHERE owner_id = $1
                 FOR UPDATE",
                &[&owner_id],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
            .ok_or_else(|| error(Stage2StorageErrorKind::RevisionConflict))?
            .get::<_, Value>("resources");
        let catalog_resources =
            serde_json::from_value::<Vec<ResourceManagerResourceInfo>>(catalog_resources)
                .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?;
        let pipelines = query_locked_stage2_pipeline_catalog(&mut transaction, &owner_id)?;
        let mut created = Vec::with_capacity(admissions.len());
        for admission in admissions {
            let admission_fingerprint = stage2_package_admission_fingerprint(admission)?;
            let current_resource = catalog_resources
                .iter()
                .find(|resource| {
                    resource.resource_id == admission.resource_id
                        && resource.entry_id == admission.package_key
                })
                .ok_or_else(|| error(Stage2StorageErrorKind::RevisionConflict))?;
            if current_resource.record_revision != admission.expected_record_revision {
                return Err(error(Stage2StorageErrorKind::RevisionConflict));
            }
            if transaction
                .query_opt(
                    "SELECT package_run_id
                     FROM yichen_resource.resource_stage2_package_runs
                     WHERE owner_id = $1 AND resource_id = $2
                       AND state IN ('prepared', 'running', 'paused', 'cancelling')
                     FOR UPDATE",
                    &[&owner_id, &to_i64(admission.resource_id)?],
                )
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
                .is_some()
            {
                return Err(error(Stage2StorageErrorKind::RevisionConflict));
            }
            let generation = from_i64(
                transaction
                    .query_one(
                        "SELECT COALESCE(MAX(generation), 0) + 1 AS generation
                         FROM yichen_resource.resource_stage2_package_runs
                         WHERE owner_id = $1 AND resource_id = $2",
                        &[&owner_id, &to_i64(admission.resource_id)?],
                    )
                    .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
                    .get("generation"),
            )?;
            let parent = transaction
                .query_one(
                    "INSERT INTO yichen_resource.resource_stage2_package_runs(
                        owner_id, resource_id, package_key, generation, revision, state,
                        idempotency_key, admission_fingerprint, frozen_route, legacy_backfill,
                        created_at_unix_ms, updated_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, 1, 'prepared', $5, $6, $7, false, $8, $8)
                     RETURNING package_run_id, owner_id, resource_id, package_key,
                               generation, revision, state, admission_fingerprint, frozen_route,
                               updated_at_unix_ms",
                    &[
                        &owner_id,
                        &to_i64(admission.resource_id)?,
                        &admission.package_key,
                        &to_i64(generation)?,
                        &admission.idempotency_key,
                        &admission_fingerprint,
                        &serde_json::to_value(&admission.frozen_route)
                            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?,
                        &to_i64(admission.now_unix_ms)?,
                    ],
                )
                .map_err(map_stage2_insert_error)?;
            let package_run_id = from_i64(parent.get("package_run_id"))?;
            let mut session_ids = Vec::with_capacity(admission.items.len());
            for (index, item) in admission.items.iter().enumerate() {
                let mut request = item.request.clone();
                request.generation = generation;
                validate_create_session(&request)?;
                item.stage1_fact_context
                    .validate()
                    .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
                validate_session_against_locked_catalog(
                    &request,
                    &item.stage1_fact_context,
                    &pipelines,
                )?;
                let nodes = serde_json::to_value(&request.nodes)
                    .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
                let context = serde_json::to_value(&item.stage1_fact_context)
                    .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
                let session = transaction
                    .query_one(
                        "INSERT INTO yichen_resource.resource_stage2_sessions(
                            owner_id, resource_id, item_id, source_record_id,
                            source_publication_revision, source_data_revision,
                            source_index_revision, source_stage_id,
                            source_schema_manifest_sha256, classification_catalog_version,
                            classification_id, pipeline_id, pipeline_version,
                            output_schema_manifest_sha256, generation, revision, state, nodes,
                            stage1_fact_context, idempotency_key,
                            created_at_unix_ms, updated_at_unix_ms
                         ) VALUES (
                            $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
                            $13, $14, $15, 1, 'prepared', $16, $17, $18, $19, $19
                         )
                         RETURNING session_id",
                        &[
                            &owner_id,
                            &to_i64(request.source.resource_id)?,
                            &request.source.item_id,
                            &request.source.record_id,
                            &to_i64(request.source.publication_revision)?,
                            &to_i64(request.source.data_revision)?,
                            &to_i64(request.source.index_revision)?,
                            &request.source.stage_id,
                            &request.source.schema_manifest_sha256,
                            &to_i64(request.classification_catalog_version)?,
                            &request.classification_id,
                            &request.pipeline_id,
                            &to_i64(request.pipeline_version)?,
                            &request.output_schema_manifest_sha256,
                            &to_i64(generation)?,
                            &nodes,
                            &context,
                            &request.idempotency_key,
                            &to_i64(admission.now_unix_ms)?,
                        ],
                    )
                    .map_err(map_stage2_insert_error)?;
                let session_id = from_i64(session.get("session_id"))?;
                transaction
                    .execute(
                        "INSERT INTO yichen_resource.resource_stage2_package_items(
                            package_run_id, ordinal, item_id, session_id
                         ) VALUES ($1, $2, $3, $4)",
                        &[
                            &to_i64(package_run_id)?,
                            &to_i64((index as u64).saturating_add(1))?,
                            &request.source.item_id,
                            &to_i64(session_id)?,
                        ],
                    )
                    .map_err(map_stage2_insert_error)?;
                session_ids.push(session_id);
            }
            created.push(Stage2PackageRunRecord {
                package_run_id,
                owner_id: owner_id.clone(),
                resource_id: admission.resource_id,
                package_key: admission.package_key.clone(),
                generation,
                revision: from_i64(parent.get("revision"))?,
                state: parse_stage2_package_state(parent.get("state"))?,
                frozen_route: Some(admission.frozen_route.clone()),
                session_ids,
                updated_at_unix_ms: from_i64(parent.get("updated_at_unix_ms"))?,
            });
        }
        transaction
            .commit()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        Ok(created)
    }

    pub fn list_stage2_package_runs(
        &self,
        owner_id: &str,
        resource_id: u64,
    ) -> Result<Vec<Stage2PackageRunRecord>, Stage2StorageError> {
        validate_id(owner_id)?;
        if resource_id == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let rows = client
            .query(
                "SELECT package_run_id, owner_id, resource_id, package_key,
                        generation, revision, state, frozen_route, updated_at_unix_ms
                 FROM yichen_resource.resource_stage2_package_runs
                 WHERE owner_id = $1 AND resource_id = $2
                 ORDER BY generation, package_run_id",
                &[&owner_id, &to_i64(resource_id)?],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        rows.iter()
            .map(|row| stage2_package_record_from_row(&mut **client, row, None))
            .collect()
    }

    /// Returns the exact route frozen by the package admission. A missing
    /// value means the session predates package-level admission and must not
    /// be resumed against a newly selected default model.
    pub fn load_stage2_frozen_route_for_session(
        &self,
        owner_id: &str,
        session_id: u64,
    ) -> Result<Option<LlmToolboxRoute>, Stage2StorageError> {
        validate_id(owner_id)?;
        if session_id == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let row = client
            .query_opt(
                "SELECT package.frozen_route
                 FROM yichen_resource.resource_stage2_package_items item
                 JOIN yichen_resource.resource_stage2_package_runs package
                   ON package.package_run_id = item.package_run_id
                 WHERE item.session_id = $1 AND package.owner_id = $2",
                &[&to_i64(session_id)?, &owner_id],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        row.map(|row| parse_stage2_frozen_route(row.get("frozen_route")))
            .transpose()
            .map(Option::flatten)
    }

    pub fn control_stage2_package_run(
        &self,
        owner_id: &str,
        package_run_id: u64,
        expected_revision: u64,
        control: Stage2PackageControl,
        now_unix_ms: u64,
    ) -> Result<Stage2PackageRunRecord, Stage2StorageError> {
        validate_id(owner_id)?;
        if package_run_id == 0 || expected_revision == 0 || now_unix_ms == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let parent = transaction
            .query_opt(
                "SELECT package_run_id, owner_id, resource_id, package_key,
                        generation, revision, state, frozen_route, updated_at_unix_ms
                 FROM yichen_resource.resource_stage2_package_runs
                 WHERE owner_id = $1 AND package_run_id = $2
                 FOR UPDATE",
                &[&owner_id, &to_i64(package_run_id)?],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
            .ok_or_else(|| error(Stage2StorageErrorKind::NotFound))?;
        if from_i64(parent.get("revision"))? != expected_revision {
            return Err(error(Stage2StorageErrorKind::RevisionConflict));
        }
        let current = parse_stage2_package_state(parent.get("state"))?;
        let (allowed, session_from, session_to, parent_to) = match control {
            Stage2PackageControl::Pause => (
                matches!(
                    current,
                    ResourceStage2PackageRunState::Prepared
                        | ResourceStage2PackageRunState::Running
                ),
                "running",
                "paused",
                "paused",
            ),
            Stage2PackageControl::Resume => (
                current == ResourceStage2PackageRunState::Paused,
                "paused",
                "running",
                "running",
            ),
            Stage2PackageControl::Cancel => (
                matches!(
                    current,
                    ResourceStage2PackageRunState::Prepared
                        | ResourceStage2PackageRunState::Running
                        | ResourceStage2PackageRunState::Paused
                        | ResourceStage2PackageRunState::Cancelling
                ),
                "prepared|running|paused",
                "cancelling",
                "cancelling",
            ),
        };
        if !allowed {
            return Err(error(Stage2StorageErrorKind::RevisionConflict));
        }
        if control == Stage2PackageControl::Cancel {
            transaction
                .execute(
                    "UPDATE yichen_resource.resource_stage2_sessions session
                     SET state = 'cancelling', revision = revision + 1,
                         updated_at_unix_ms = GREATEST(updated_at_unix_ms, $3)
                     FROM yichen_resource.resource_stage2_package_items item
                     WHERE item.package_run_id = $1
                       AND session.session_id = item.session_id
                       AND session.owner_id = $2
                       AND session.state IN ('prepared', 'running', 'paused')",
                    &[&to_i64(package_run_id)?, &owner_id, &to_i64(now_unix_ms)?],
                )
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        } else {
            transaction
                .execute(
                    "UPDATE yichen_resource.resource_stage2_sessions session
                     SET state = $4, revision = revision + 1,
                         updated_at_unix_ms = GREATEST(updated_at_unix_ms, $5)
                     FROM yichen_resource.resource_stage2_package_items item
                     WHERE item.package_run_id = $1
                       AND session.session_id = item.session_id
                       AND session.owner_id = $2 AND session.state = $3",
                    &[
                        &to_i64(package_run_id)?,
                        &owner_id,
                        &session_from,
                        &session_to,
                        &to_i64(now_unix_ms)?,
                    ],
                )
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        }
        if control == Stage2PackageControl::Cancel {
            // Child updates fire the package trigger, but there may be no
            // child update when every session is already terminal. Re-run the
            // trigger's aggregation in this transaction so a cancelling
            // parent cannot be left behind in that case.
            transaction
                .execute(
                    STAGE2_PACKAGE_CANCEL_RECONCILE_SQL,
                    &[&to_i64(package_run_id)?, &owner_id, &to_i64(now_unix_ms)?],
                )
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        } else {
            transaction
                .execute(
                    "UPDATE yichen_resource.resource_stage2_package_runs
                     SET state = $1, revision = revision + 1,
                         updated_at_unix_ms = GREATEST(updated_at_unix_ms, $2)
                     WHERE package_run_id = $3 AND owner_id = $4",
                    &[
                        &parent_to,
                        &to_i64(now_unix_ms)?,
                        &to_i64(package_run_id)?,
                        &owner_id,
                    ],
                )
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        }
        let row = transaction
            .query_one(
                "SELECT package_run_id, owner_id, resource_id, package_key,
                        generation, revision, state, frozen_route, updated_at_unix_ms
                 FROM yichen_resource.resource_stage2_package_runs
                 WHERE package_run_id = $1 AND owner_id = $2",
                &[&to_i64(package_run_id)?, &owner_id],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let record = stage2_package_record_from_row(&mut transaction, &row, None)?;
        transaction
            .commit()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        Ok(record)
    }

    /// Updates bounded node state together with the session state under one
    /// revision CAS. ReadyForReview is intentionally excluded here because it
    /// must be paired with Information Pending by the review transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn compare_and_swap_stage2_session(
        &self,
        owner_id: &str,
        session_id: u64,
        expected_revision: u64,
        from: ResourceStage2SessionState,
        to: ResourceStage2SessionState,
        nodes: &[ResourceStage2NodeState],
        now_unix_ms: u64,
    ) -> Result<Stage2SessionRecord, Stage2StorageError> {
        validate_id(owner_id)?;
        if session_id == 0
            || expected_revision == 0
            || now_unix_ms == 0
            || nodes.len() > RESOURCE_STAGE2_MAX_NODES
            || !legal_session_transition(from, to)
        {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        validate_node_snapshots(nodes)?;
        let nodes =
            serde_json::to_value(nodes).map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let row = client
            .query_opt(
                "UPDATE yichen_resource.resource_stage2_sessions
                 SET state = $5, nodes = $6, revision = revision + 1,
                     updated_at_unix_ms = $7,
                     execution_worker_id = NULL, execution_token = NULL,
                     execution_lease_expires_at_unix_ms = NULL,
                     execution_epoch = execution_epoch + 1
                 WHERE session_id = $1 AND owner_id = $2 AND revision = $3
                   AND state = $4
                 RETURNING session_id, owner_id, resource_id, item_id, revision, state",
                &[
                    &to_i64(session_id)?,
                    &owner_id,
                    &to_i64(expected_revision)?,
                    &session_state(from),
                    &session_state(to),
                    &nodes,
                    &to_i64(now_unix_ms)?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
            .ok_or_else(|| error(Stage2StorageErrorKind::RevisionConflict))?;
        parse_session_row(&row)
    }

    pub fn compare_and_swap_claimed_stage2_session(
        &self,
        authority: &Stage2ExecutionAuthority,
        expected_revision: u64,
        from: ResourceStage2SessionState,
        to: ResourceStage2SessionState,
        nodes: &[ResourceStage2NodeState],
        now_unix_ms: u64,
    ) -> Result<Stage2SessionRecord, Stage2StorageError> {
        validate_stage2_execution_authority(authority, now_unix_ms)?;
        if expected_revision == 0
            || nodes.len() > RESOURCE_STAGE2_MAX_NODES
            || !legal_session_transition(from, to)
        {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        validate_node_snapshots(nodes)?;
        let nodes =
            serde_json::to_value(nodes).map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let row = client
            .query_opt(
                "UPDATE yichen_resource.resource_stage2_sessions
                 SET state = $5, nodes = $6, revision = revision + 1,
                     updated_at_unix_ms = $7
                 WHERE session_id = $1 AND owner_id = $2 AND revision = $3
                   AND state = $4
                   AND execution_worker_id = $8 AND execution_token = $9
                   AND execution_epoch = $10
                   AND execution_lease_expires_at_unix_ms >=
                       (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                 RETURNING session_id, owner_id, resource_id, item_id, revision, state",
                &[
                    &to_i64(authority.session_id)?,
                    &authority.owner_id,
                    &to_i64(expected_revision)?,
                    &session_state(from),
                    &session_state(to),
                    &nodes,
                    &to_i64(now_unix_ms)?,
                    &authority.worker_id,
                    &authority.execution_token,
                    &to_i64(authority.execution_epoch)?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
            .ok_or_else(|| error(Stage2StorageErrorKind::RevisionConflict))?;
        parse_session_row(&row)
    }

    /// Quarantines an automatically resumable session after a deterministic
    /// runtime or persisted-data failure. This path intentionally does not
    /// deserialize the node snapshot: malformed-but-valid JSON must not remain
    /// at the head of the owner queue forever. The state transition also fires
    /// the shared Workbench cancellation trigger in the same transaction.
    pub fn freeze_stage2_session_after_runtime_failure(
        &self,
        authority: &Stage2ExecutionAuthority,
        error_code: &str,
        now_unix_ms: u64,
    ) -> Result<bool, Stage2StorageError> {
        validate_stage2_execution_authority(authority, now_unix_ms)?;
        validate_id(error_code)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let updated = client
            .execute(
                "UPDATE yichen_resource.resource_stage2_sessions
                 SET state = 'frozen',
                     nodes = (
                         SELECT COALESCE(
                             jsonb_agg(
                                 CASE
                                     WHEN jsonb_typeof(entry.node) = 'object'
                                          AND entry.node->>'status' = 'running'
                                     THEN entry.node || jsonb_build_object(
                                         'status', 'failed',
                                         'finalized', false,
                                         'error_code', $3,
                                         'revision', CASE
                                             WHEN entry.node->>'revision' ~ '^[0-9]+$'
                                             THEN LEAST(
                                                 (entry.node->>'revision')::numeric + 1,
                                                 18446744073709551615::numeric
                                             )
                                             ELSE 1::numeric
                                         END
                                     )
                                     ELSE entry.node
                                 END
                                 ORDER BY entry.ordinal
                             ),
                             '[]'::jsonb
                         )
                         FROM jsonb_array_elements(
                             CASE
                                 WHEN jsonb_typeof(nodes) = 'array' THEN nodes
                                 ELSE '[]'::jsonb
                             END
                         )
                              WITH ORDINALITY AS entry(node, ordinal)
                     ),
                     revision = revision + 1,
                     updated_at_unix_ms = GREATEST(updated_at_unix_ms, $4),
                     execution_worker_id = NULL, execution_token = NULL,
                     execution_lease_expires_at_unix_ms = NULL,
                     execution_epoch = execution_epoch + 1
                 WHERE session_id = $1 AND owner_id = $2
                   AND state IN ('prepared', 'running', 'paused', 'cancelling')
                   AND execution_worker_id = $5 AND execution_token = $6
                   AND execution_epoch = $7
                   AND execution_lease_expires_at_unix_ms >=
                       (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint",
                &[
                    &to_i64(authority.session_id)?,
                    &authority.owner_id,
                    &error_code,
                    &to_i64(now_unix_ms)?,
                    &authority.worker_id,
                    &authority.execution_token,
                    &to_i64(authority.execution_epoch)?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        Ok(updated == 1)
    }

    pub fn claim_next_stage2_execution(
        &self,
        owner_id: &str,
        worker_id: &str,
        execution_token: &str,
        now_unix_ms: u64,
        lease_expires_at_unix_ms: u64,
    ) -> Result<Option<Stage2ExecutionAuthority>, Stage2StorageError> {
        self.claim_next_stage2_execution_scoped(
            owner_id,
            worker_id,
            execution_token,
            now_unix_ms,
            lease_expires_at_unix_ms,
            false,
            None,
        )
    }

    pub fn claim_next_cancelling_stage2_execution(
        &self,
        owner_id: &str,
        session_id: Option<u64>,
        worker_id: &str,
        execution_token: &str,
        now_unix_ms: u64,
        lease_expires_at_unix_ms: u64,
    ) -> Result<Option<Stage2ExecutionAuthority>, Stage2StorageError> {
        if session_id == Some(0) {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        self.claim_next_stage2_execution_scoped(
            owner_id,
            worker_id,
            execution_token,
            now_unix_ms,
            lease_expires_at_unix_ms,
            true,
            session_id,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn claim_next_stage2_execution_scoped(
        &self,
        owner_id: &str,
        worker_id: &str,
        execution_token: &str,
        now_unix_ms: u64,
        lease_expires_at_unix_ms: u64,
        cancellation_only: bool,
        session_id: Option<u64>,
    ) -> Result<Option<Stage2ExecutionAuthority>, Stage2StorageError> {
        validate_stage2_execution_claim(
            owner_id,
            worker_id,
            execution_token,
            now_unix_ms,
            lease_expires_at_unix_ms,
        )?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        client
            .query_opt(
                r#"WITH owner_guard AS (
                     SELECT pg_try_advisory_xact_lock(
                         hashtextextended('resource.stage2.owner:' || $1, 0)
                     ) AS acquired
                 ), db_clock AS (
                     SELECT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint AS now_unix_ms
                 ), owner_capacity AS (
                     SELECT count(*) AS active_count
                     FROM yichen_resource.resource_stage2_sessions session, db_clock
                     WHERE session.owner_id = $1
                        AND (NOT $7 OR session.state = 'cancelling')
                       AND (
                           session.state IN ('prepared', 'running', 'cancelling')
                           OR (session.state = 'paused' AND jsonb_path_exists(
                               session.nodes, '$[*] ? (@.status == "running")'
                           ))
                       )
                       AND session.execution_lease_expires_at_unix_ms > db_clock.now_unix_ms
                 ), candidate AS (
                     SELECT session.session_id
                     FROM yichen_resource.resource_stage2_sessions session,
                          owner_guard, owner_capacity,
                          db_clock
                     WHERE owner_guard.acquired AND owner_capacity.active_count < 16
                       AND session.owner_id = $1
                        AND (NOT $7 OR session.state = 'cancelling')
                        AND ($8::bigint IS NULL OR session.session_id = $8)
                       AND (
                           session.state IN ('prepared', 'running', 'cancelling')
                           OR (session.state = 'paused' AND jsonb_path_exists(
                               session.nodes, '$[*] ? (@.status == "running")'
                           ))
                       )
                       AND (
                           NOT EXISTS (
                               SELECT 1
                               FROM yichen_resource.resource_stage2_package_items item
                               WHERE item.session_id = session.session_id
                           )
                           OR EXISTS (
                               SELECT 1
                               FROM yichen_resource.resource_stage2_package_items item
                               JOIN yichen_resource.resource_stage2_package_runs package
                                 ON package.package_run_id = item.package_run_id
                               WHERE item.session_id = session.session_id
                                 AND (
                                      package.state IN ('prepared', 'running', 'cancelling')
                                      OR ($7 AND package.state = 'paused')
                                     OR (
                                         package.state = 'paused'
                                         AND session.state = 'paused'
                                         AND jsonb_path_exists(
                                             session.nodes,
                                             '$[*] ? (@.status == "running")'
                                         )
                                     )
                                 )
                           )
                       )
                       AND session.resume_not_before_unix_ms <= db_clock.now_unix_ms
                       AND (
                           session.execution_lease_expires_at_unix_ms IS NULL
                           OR session.execution_lease_expires_at_unix_ms <= db_clock.now_unix_ms
                       )
                     ORDER BY session.resume_not_before_unix_ms,
                              session.updated_at_unix_ms, session.session_id
                     FOR UPDATE SKIP LOCKED
                     LIMIT 1
                 )
                 UPDATE yichen_resource.resource_stage2_sessions session
                 SET execution_worker_id = $2, execution_token = $3,
                     execution_epoch = session.execution_epoch + 1,
                     execution_lease_expires_at_unix_ms = $5,
                     resume_attempt_count = session.resume_attempt_count + 1,
                     revision = session.revision + 1,
                     updated_at_unix_ms = GREATEST(session.updated_at_unix_ms, $4)
                 FROM candidate, db_clock
                 WHERE session.session_id = candidate.session_id
                   AND $5 > db_clock.now_unix_ms
                   AND $5 - db_clock.now_unix_ms <= $6
                 RETURNING session.session_id, session.execution_epoch,
                           session.execution_lease_expires_at_unix_ms,
                           session.resume_attempt_count"#,
                &[
                    &owner_id,
                    &worker_id,
                    &execution_token,
                    &to_i64(now_unix_ms)?,
                    &to_i64(lease_expires_at_unix_ms)?,
                    &to_i64(RESOURCE_STAGE2_EXECUTION_LEASE_MS_MAX)?,
                    &cancellation_only,
                    &session_id.map(to_i64).transpose()?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
            .as_ref()
            .map(|row| {
                stage2_execution_authority_from_row(
                    row,
                    owner_id,
                    worker_id,
                    execution_token,
                    lease_expires_at_unix_ms,
                )
            })
            .transpose()
    }

    pub fn claim_stage2_execution(
        &self,
        owner_id: &str,
        session_id: u64,
        worker_id: &str,
        execution_token: &str,
        now_unix_ms: u64,
        lease_expires_at_unix_ms: u64,
    ) -> Result<Option<Stage2ExecutionAuthority>, Stage2StorageError> {
        validate_stage2_execution_claim(
            owner_id,
            worker_id,
            execution_token,
            now_unix_ms,
            lease_expires_at_unix_ms,
        )?;
        if session_id == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        client
            .query_opt(
                r#"WITH owner_guard AS (
                     SELECT pg_try_advisory_xact_lock(
                         hashtextextended('resource.stage2.owner:' || $1, 0)
                     ) AS acquired
                 ), db_clock AS (
                     SELECT (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint AS now_unix_ms
                 ), owner_capacity AS (
                     SELECT count(*) AS active_count
                     FROM yichen_resource.resource_stage2_sessions session, db_clock
                     WHERE session.owner_id = $1
                       AND (
                           session.state IN ('prepared', 'running', 'cancelling')
                           OR (session.state = 'paused' AND jsonb_path_exists(
                               session.nodes, '$[*] ? (@.status == "running")'
                           ))
                       )
                       AND session.execution_lease_expires_at_unix_ms > db_clock.now_unix_ms
                 )
                 UPDATE yichen_resource.resource_stage2_sessions session
                 SET execution_worker_id = $3, execution_token = $4,
                     execution_epoch = session.execution_epoch + 1,
                     execution_lease_expires_at_unix_ms = $6,
                     resume_attempt_count = session.resume_attempt_count + 1,
                     revision = session.revision + 1,
                     updated_at_unix_ms = GREATEST(session.updated_at_unix_ms, $5)
                 FROM owner_guard, owner_capacity, db_clock
                 WHERE owner_guard.acquired AND owner_capacity.active_count < 16
                   AND session.owner_id = $1 AND session.session_id = $2
                   AND (
                       session.state IN ('prepared', 'running', 'cancelling')
                       OR (session.state = 'paused' AND jsonb_path_exists(
                           session.nodes, '$[*] ? (@.status == "running")'
                       ))
                   )
                   AND (
                       NOT EXISTS (
                           SELECT 1
                           FROM yichen_resource.resource_stage2_package_items item
                           WHERE item.session_id = session.session_id
                       )
                       OR EXISTS (
                           SELECT 1
                           FROM yichen_resource.resource_stage2_package_items item
                           JOIN yichen_resource.resource_stage2_package_runs package
                             ON package.package_run_id = item.package_run_id
                           WHERE item.session_id = session.session_id
                             AND (
                                 package.state IN ('prepared', 'running', 'cancelling')
                                 OR (
                                     package.state = 'paused'
                                     AND session.state = 'paused'
                                     AND jsonb_path_exists(
                                         session.nodes,
                                         '$[*] ? (@.status == "running")'
                                     )
                                 )
                             )
                       )
                   )
                   AND session.resume_not_before_unix_ms <= db_clock.now_unix_ms
                   AND (
                       session.execution_lease_expires_at_unix_ms IS NULL
                       OR session.execution_lease_expires_at_unix_ms <= db_clock.now_unix_ms
                   )
                   AND $6 > db_clock.now_unix_ms
                   AND $6 - db_clock.now_unix_ms <= $7
                 RETURNING session.session_id, session.execution_epoch,
                           session.execution_lease_expires_at_unix_ms,
                           session.resume_attempt_count"#,
                &[
                    &owner_id,
                    &to_i64(session_id)?,
                    &worker_id,
                    &execution_token,
                    &to_i64(now_unix_ms)?,
                    &to_i64(lease_expires_at_unix_ms)?,
                    &to_i64(RESOURCE_STAGE2_EXECUTION_LEASE_MS_MAX)?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
            .as_ref()
            .map(|row| {
                stage2_execution_authority_from_row(
                    row,
                    owner_id,
                    worker_id,
                    execution_token,
                    lease_expires_at_unix_ms,
                )
            })
            .transpose()
    }

    pub fn renew_stage2_execution(
        &self,
        authority: &Stage2ExecutionAuthority,
        now_unix_ms: u64,
        lease_expires_at_unix_ms: u64,
    ) -> Result<Stage2ExecutionAuthority, Stage2StorageError> {
        validate_stage2_execution_authority(authority, now_unix_ms)?;
        if lease_expires_at_unix_ms <= now_unix_ms
            || lease_expires_at_unix_ms.saturating_sub(now_unix_ms)
                > RESOURCE_STAGE2_EXECUTION_LEASE_MS_MAX
        {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let changed = client
            .execute(
                r#"UPDATE yichen_resource.resource_stage2_sessions
                 SET execution_lease_expires_at_unix_ms = $1
                 WHERE owner_id = $2 AND session_id = $3
                   AND execution_worker_id = $4 AND execution_token = $5
                   AND execution_epoch = $6
                   AND execution_lease_expires_at_unix_ms >=
                       (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                   AND $1 > (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                   AND $1 - (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint <= $7
                   AND (
                       state IN ('prepared', 'running', 'cancelling')
                       OR (state = 'paused' AND jsonb_path_exists(
                           nodes, '$[*] ? (@.status == "running")'
                       ))
                   )"#,
                &[
                    &to_i64(lease_expires_at_unix_ms)?,
                    &authority.owner_id,
                    &to_i64(authority.session_id)?,
                    &authority.worker_id,
                    &authority.execution_token,
                    &to_i64(authority.execution_epoch)?,
                    &to_i64(RESOURCE_STAGE2_EXECUTION_LEASE_MS_MAX)?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        if changed != 1 {
            return Err(error(Stage2StorageErrorKind::RevisionConflict));
        }
        let mut renewed = authority.clone();
        renewed.lease_expires_at_unix_ms = lease_expires_at_unix_ms;
        Ok(renewed)
    }

    pub fn release_stage2_execution(
        &self,
        authority: &Stage2ExecutionAuthority,
        resume_not_before_unix_ms: u64,
    ) -> Result<bool, Stage2StorageError> {
        validate_id(&authority.owner_id)?;
        validate_id(&authority.worker_id)?;
        validate_id(&authority.execution_token)?;
        if authority.session_id == 0
            || authority.execution_epoch == 0
            || resume_not_before_unix_ms == 0
        {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let changed = client
            .execute(
                "UPDATE yichen_resource.resource_stage2_sessions
                 SET execution_worker_id = NULL, execution_token = NULL,
                     execution_lease_expires_at_unix_ms = NULL,
                     resume_not_before_unix_ms = GREATEST(resume_not_before_unix_ms, $1)
                 WHERE owner_id = $2 AND session_id = $3
                   AND execution_worker_id = $4 AND execution_token = $5
                   AND execution_epoch = $6",
                &[
                    &to_i64(resume_not_before_unix_ms)?,
                    &authority.owner_id,
                    &to_i64(authority.session_id)?,
                    &authority.worker_id,
                    &authority.execution_token,
                    &to_i64(authority.execution_epoch)?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        Ok(changed == 1)
    }

    pub fn stage2_execution_authority_is_current(
        &self,
        authority: &Stage2ExecutionAuthority,
        now_unix_ms: u64,
    ) -> Result<bool, Stage2StorageError> {
        validate_stage2_execution_authority(authority, now_unix_ms)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        Ok(client
            .query_opt(
                r#"SELECT 1
                 FROM yichen_resource.resource_stage2_sessions
                 WHERE owner_id = $1 AND session_id = $2
                   AND execution_worker_id = $3 AND execution_token = $4
                   AND execution_epoch = $5
                   AND execution_lease_expires_at_unix_ms >=
                       (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                   AND (
                       state IN ('prepared', 'running', 'cancelling')
                       OR (state = 'paused' AND jsonb_path_exists(
                           nodes, '$[*] ? (@.status == "running")'
                       ))
                   )"#,
                &[
                    &authority.owner_id,
                    &to_i64(authority.session_id)?,
                    &authority.worker_id,
                    &authority.execution_token,
                    &to_i64(authority.execution_epoch)?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
            .is_some())
    }

    pub fn bind_stage2_workbench_context(
        &self,
        authority: &Stage2ExecutionAuthority,
        context: &ResourceStage2ToolTrustedContext,
        now_unix_ms: u64,
    ) -> Result<(), Stage2StorageError> {
        validate_stage2_execution_authority(authority, now_unix_ms)?;
        context
            .validate()
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        if context.owner_id != authority.owner_id
            || context.session_id.as_deref() != Some(authority.session_id.to_string().as_str())
            || context.generation.is_none()
        {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let context_json = serde_json::to_value(context)
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let row = transaction
            .query_opt(
                "SELECT generation, state, nodes, active_workbench_context
                 FROM yichen_resource.resource_stage2_sessions
                 WHERE owner_id = $1 AND session_id = $2
                   AND execution_worker_id = $3 AND execution_token = $4
                   AND execution_epoch = $5
                   AND execution_lease_expires_at_unix_ms >=
                       (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                 FOR UPDATE",
                &[
                    &authority.owner_id,
                    &to_i64(authority.session_id)?,
                    &authority.worker_id,
                    &authority.execution_token,
                    &to_i64(authority.execution_epoch)?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
            .ok_or_else(|| error(Stage2StorageErrorKind::RevisionConflict))?;
        if from_i64(row.get("generation"))? != context.generation.unwrap_or_default() {
            return Err(error(Stage2StorageErrorKind::RevisionConflict));
        }
        let nodes = serde_json::from_value::<Vec<ResourceStage2NodeState>>(row.get("nodes"))
            .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?;
        let is_active = nodes.iter().any(|node| {
            node.status == yichen_contracts::ResourceStage2NodeStatus::Running
                && node.writer_run_id.as_deref() == Some(context.run_id.as_str())
                && context.node_id.as_deref() == Some(node.node_id.as_str())
        });
        if !is_active {
            return Err(error(Stage2StorageErrorKind::RevisionConflict));
        }
        if let Some(existing) = row.get::<_, Option<Value>>("active_workbench_context") {
            let existing_context =
                serde_json::from_value::<ResourceStage2ToolTrustedContext>(existing)
                    .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?;
            let old_is_active = nodes.iter().any(|node| {
                node.status == yichen_contracts::ResourceStage2NodeStatus::Running
                    && node.writer_run_id.as_deref() == Some(existing_context.run_id.as_str())
            });
            if existing_context != *context && old_is_active {
                return Err(error(Stage2StorageErrorKind::RevisionConflict));
            }
        }
        transaction
            .execute(
                "UPDATE yichen_resource.resource_stage2_sessions
                 SET active_workbench_context = $1
                 WHERE owner_id = $2 AND session_id = $3
                   AND execution_worker_id = $4 AND execution_token = $5
                   AND execution_epoch = $6",
                &[
                    &context_json,
                    &authority.owner_id,
                    &to_i64(authority.session_id)?,
                    &authority.worker_id,
                    &authority.execution_token,
                    &to_i64(authority.execution_epoch)?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        transaction
            .commit()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))
    }

    pub fn load_stage2_workbench_context(
        &self,
        owner_id: &str,
        session_id: u64,
        run_id: &str,
    ) -> Result<Option<ResourceStage2ToolTrustedContext>, Stage2StorageError> {
        validate_id(owner_id)?;
        validate_id(run_id)?;
        if session_id == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let row = client
            .query_opt(
                "SELECT generation, nodes, active_workbench_context
                 FROM yichen_resource.resource_stage2_sessions
                 WHERE owner_id = $1 AND session_id = $2",
                &[&owner_id, &to_i64(session_id)?],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let Some(raw) = row.get::<_, Option<Value>>("active_workbench_context") else {
            return Ok(None);
        };
        let context = serde_json::from_value::<ResourceStage2ToolTrustedContext>(raw)
            .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?;
        let nodes = serde_json::from_value::<Vec<ResourceStage2NodeState>>(row.get("nodes"))
            .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?;
        let current = context.owner_id == owner_id
            && context.session_id.as_deref() == Some(session_id.to_string().as_str())
            && context.run_id == run_id
            && context.generation == Some(from_i64(row.get("generation"))?)
            && nodes.iter().any(|node| {
                node.status == yichen_contracts::ResourceStage2NodeStatus::Running
                    && node.writer_run_id.as_deref() == Some(run_id)
                    && context.node_id.as_deref() == Some(node.node_id.as_str())
            });
        if current {
            Ok(Some(context))
        } else {
            Err(error(Stage2StorageErrorKind::StorageIntegrity))
        }
    }

    pub fn clear_stage2_workbench_context(
        &self,
        owner_id: &str,
        session_id: u64,
        run_id: &str,
    ) -> Result<bool, Stage2StorageError> {
        validate_id(owner_id)?;
        validate_id(run_id)?;
        if session_id == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let changed = client
            .execute(
                "UPDATE yichen_resource.resource_stage2_sessions
                 SET active_workbench_context = NULL
                 WHERE owner_id = $1 AND session_id = $2
                   AND active_workbench_context ->> 'run_id' = $3
                   AND NOT EXISTS (
                       SELECT 1 FROM jsonb_array_elements(nodes) node
                       WHERE node ->> 'status' = 'running'
                         AND node ->> 'writer_run_id' = $3
                   )",
                &[&owner_id, &to_i64(session_id)?, &run_id],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        Ok(changed == 1)
    }

    pub fn load_stage2_session(
        &self,
        owner_id: &str,
        session_id: u64,
    ) -> Result<Option<ResourceStage2Session>, Stage2StorageError> {
        validate_id(owner_id)?;
        if session_id == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let row = client
            .query_opt(
                "SELECT resource_id, item_id, source_record_id,
                        source_publication_revision, source_data_revision,
                        source_index_revision, source_stage_id,
                        source_schema_manifest_sha256, classification_catalog_version,
                        classification_id, pipeline_id, pipeline_version,
                        output_schema_manifest_sha256, generation, revision, state, nodes,
                        stage1_fact_context
                 FROM yichen_resource.resource_stage2_sessions
                 WHERE owner_id = $1 AND session_id = $2",
                &[&owner_id, &to_i64(session_id)?],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        row.as_ref()
            .map(|row| parse_full_session(owner_id, session_id, row))
            .transpose()
    }

    /// Candidate writes never touch verification or human-draft columns.
    pub fn upsert_stage2_candidate_fields(
        &self,
        session_id: u64,
        writer_run_id: &str,
        writes: &[Stage2CandidateFieldWrite],
        now_unix_ms: u64,
    ) -> Result<(), Stage2StorageError> {
        if session_id == 0 || writes.is_empty() || now_unix_ms == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        validate_id(writer_run_id)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        for write in writes {
            validate_id(&write.field_id)?;
            write
                .field_contract
                .validate()
                .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
            if write.field_contract.field_id != write.field_id {
                return Err(error(Stage2StorageErrorKind::InvalidInput));
            }
            match write.status {
                ResourceStage2CandidateStatus::Missing => {
                    return Err(error(Stage2StorageErrorKind::InvalidInput));
                }
                ResourceStage2CandidateStatus::Present if write.values.is_empty() => {
                    return Err(error(Stage2StorageErrorKind::InvalidInput));
                }
                ResourceStage2CandidateStatus::Unknown
                | ResourceStage2CandidateStatus::NotApplicable
                    if !write.values.is_empty() =>
                {
                    return Err(error(Stage2StorageErrorKind::InvalidInput));
                }
                _ => {}
            }
            let field_contract = serde_json::to_value(&write.field_contract)
                .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
            let values = Value::Array(write.values.clone());
            let source_refs = serde_json::to_value(&write.source_refs)
                .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
            let changed = transaction
                .execute(
                    "INSERT INTO yichen_resource.resource_stage2_pending_fields(
                        session_id, field_id, field_contract, candidate_status,
                        candidate_values, candidate_source_refs, candidate_writer_run_id,
                        revision, updated_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, 1, $8)
                     ON CONFLICT (session_id, field_id) DO UPDATE SET
                        field_contract = EXCLUDED.field_contract,
                        candidate_status = EXCLUDED.candidate_status,
                        candidate_values = EXCLUDED.candidate_values,
                        candidate_source_refs = EXCLUDED.candidate_source_refs,
                        candidate_writer_run_id = EXCLUDED.candidate_writer_run_id,
                        revision = yichen_resource.resource_stage2_pending_fields.revision + 1,
                        updated_at_unix_ms = EXCLUDED.updated_at_unix_ms
                     WHERE yichen_resource.resource_stage2_pending_fields.revision = $9",
                    &[
                        &to_i64(session_id)?,
                        &write.field_id,
                        &field_contract,
                        &candidate_status(write.status),
                        &values,
                        &source_refs,
                        &writer_run_id,
                        &to_i64(now_unix_ms)?,
                        &to_i64(write.expected_revision)?,
                    ],
                )
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
            if changed != 1 {
                return Err(error(Stage2StorageErrorKind::RevisionConflict));
            }
        }
        transaction
            .commit()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))
    }

    /// Verification writes never touch candidate or human-draft columns.
    pub fn upsert_stage2_verifications(
        &self,
        session_id: u64,
        writer_run_id: &str,
        writes: &[Stage2VerificationFieldWrite],
        now_unix_ms: u64,
    ) -> Result<(), Stage2StorageError> {
        if session_id == 0 || writes.is_empty() || now_unix_ms == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        validate_id(writer_run_id)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        for write in writes {
            validate_id(&write.field_id)?;
            if write.status == ResourceStage2VerificationStatus::Pending {
                return Err(error(Stage2StorageErrorKind::InvalidInput));
            }
            let changed = transaction
                .execute(
                    "UPDATE yichen_resource.resource_stage2_pending_fields
                     SET verification_status = $4, verification_note = $5,
                         verification_writer_run_id = $6, revision = revision + 1,
                         updated_at_unix_ms = $7
                     WHERE session_id = $1 AND field_id = $2 AND revision = $3",
                    &[
                        &to_i64(session_id)?,
                        &write.field_id,
                        &to_i64(write.expected_revision)?,
                        &verification_status(write.status),
                        &write.note,
                        &writer_run_id,
                        &to_i64(now_unix_ms)?,
                    ],
                )
                .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
            if changed != 1 {
                return Err(error(Stage2StorageErrorKind::RevisionConflict));
            }
        }
        transaction
            .commit()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))
    }

    pub fn save_stage2_human_draft_field(
        &self,
        session_id: u64,
        field_id: &str,
        expected_revision: u64,
        values: Option<&[Value]>,
        reason: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<u64, Stage2StorageError> {
        validate_id(field_id)?;
        if session_id == 0 || expected_revision == 0 || now_unix_ms == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let values = values.map(|items| Value::Array(items.to_vec()));
        let reason = reason.map(str::to_owned);
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let row = client
            .query_opt(
                "UPDATE yichen_resource.resource_stage2_pending_fields
                 SET human_draft_values = $4, human_draft_reason = $5,
                     human_draft_revision = human_draft_revision + 1,
                     revision = revision + 1, updated_at_unix_ms = $6
                 WHERE session_id = $1 AND field_id = $2 AND revision = $3
                 RETURNING revision",
                &[
                    &to_i64(session_id)?,
                    &field_id,
                    &to_i64(expected_revision)?,
                    &values,
                    &reason,
                    &to_i64(now_unix_ms)?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?
            .ok_or_else(|| error(Stage2StorageErrorKind::RevisionConflict))?;
        from_i64(row.get(0))
    }

    /// Clears only values written by the named run. Rows remain so independent
    /// verification and human-review columns are never discarded.
    pub fn clear_stage2_candidate_writer(
        &self,
        session_id: u64,
        writer_run_id: &str,
        now_unix_ms: u64,
    ) -> Result<u64, Stage2StorageError> {
        validate_id(writer_run_id)?;
        if session_id == 0 || now_unix_ms == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let changed = client
            .execute(
                "UPDATE yichen_resource.resource_stage2_pending_fields
                 SET candidate_status = 'missing', candidate_values = '[]'::jsonb,
                     candidate_source_refs = '[]'::jsonb, candidate_writer_run_id = NULL,
                     revision = revision + 1, updated_at_unix_ms = $3
                 WHERE session_id = $1 AND candidate_writer_run_id = $2",
                &[&to_i64(session_id)?, &writer_run_id, &to_i64(now_unix_ms)?],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        Ok(changed)
    }

    pub fn clear_stage2_verification_writer(
        &self,
        session_id: u64,
        writer_run_id: &str,
        now_unix_ms: u64,
    ) -> Result<u64, Stage2StorageError> {
        validate_id(writer_run_id)?;
        if session_id == 0 || now_unix_ms == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let changed = client
            .execute(
                "UPDATE yichen_resource.resource_stage2_pending_fields
                 SET verification_status = 'pending', verification_note = '',
                     verification_writer_run_id = NULL, revision = revision + 1,
                     updated_at_unix_ms = $3
                 WHERE session_id = $1 AND verification_writer_run_id = $2",
                &[&to_i64(session_id)?, &writer_run_id, &to_i64(now_unix_ms)?],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        Ok(changed)
    }

    /// Clears every process-write lane owned by one exact run in one database
    /// transaction, including its narrow pending artifacts.
    pub fn clear_stage2_run_writes(
        &self,
        session_id: u64,
        writer_run_id: &str,
    ) -> Result<Stage2CleanupCounts, Stage2StorageError> {
        validate_id(writer_run_id)?;
        if session_id == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let counts =
            clear_stage2_run_writes_in_transaction(&mut transaction, session_id, writer_run_id)?;
        transaction
            .commit()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        Ok(counts)
    }

    pub fn clear_stage2_run_writes_claimed(
        &self,
        authority: &Stage2ExecutionAuthority,
        writer_run_id: &str,
        now_unix_ms: u64,
    ) -> Result<Stage2CleanupCounts, Stage2StorageError> {
        validate_stage2_execution_authority(authority, now_unix_ms)?;
        validate_id(writer_run_id)?;
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let counts = clear_stage2_run_writes_in_transaction(
            &mut transaction,
            authority.session_id,
            writer_run_id,
        )?;
        let authority_current = transaction
            .execute(
                FENCE_CLAIMED_STAGE2_RUN_CLEANUP_SQL,
                &[
                    &to_i64(authority.session_id)?,
                    &authority.owner_id,
                    &authority.worker_id,
                    &authority.execution_token,
                    &to_i64(authority.execution_epoch)?,
                ],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        if authority_current != 1 {
            return Err(error(Stage2StorageErrorKind::RevisionConflict));
        }
        transaction
            .commit()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        Ok(counts)
    }

    pub fn load_stage2_pending_fields(
        &self,
        session_id: u64,
    ) -> Result<Vec<ResourceStage2PendingField>, Stage2StorageError> {
        if session_id == 0 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        let rows = client
            .query(
                "SELECT field_id, field_contract, candidate_status, candidate_values,
                        candidate_source_refs, candidate_writer_run_id,
                        verification_status, verification_note,
                        verification_writer_run_id, human_draft_values,
                        human_draft_reason, human_draft_revision, revision
                 FROM yichen_resource.resource_stage2_pending_fields
                 WHERE session_id = $1 ORDER BY field_id",
                &[&to_i64(session_id)?],
            )
            .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
        rows.iter()
            .map(|row| parse_pending_field(session_id, row))
            .collect()
    }
}

fn clear_stage2_run_writes_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    session_id: u64,
    writer_run_id: &str,
) -> Result<Stage2CleanupCounts, Stage2StorageError> {
    let candidate_fields = transaction
        .execute(
            "UPDATE yichen_resource.resource_stage2_pending_fields
                 SET candidate_status = 'missing', candidate_values = '[]'::jsonb,
                     candidate_source_refs = '[]'::jsonb, candidate_writer_run_id = NULL,
                     revision = revision + 1,
                     updated_at_unix_ms = (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                 WHERE session_id = $1 AND candidate_writer_run_id = $2",
            &[&to_i64(session_id)?, &writer_run_id],
        )
        .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
    let verifications = transaction
        .execute(
            "UPDATE yichen_resource.resource_stage2_pending_fields
                 SET verification_status = 'pending', verification_note = '',
                     verification_writer_run_id = NULL, revision = revision + 1,
                     updated_at_unix_ms = (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                 WHERE session_id = $1 AND verification_writer_run_id = $2",
            &[&to_i64(session_id)?, &writer_run_id],
        )
        .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
    let artifacts = transaction
        .execute(
            "DELETE FROM yichen_resource.resource_stage2_pending_artifacts
                 WHERE session_id = $1 AND writer_run_id = $2",
            &[&to_i64(session_id)?, &writer_run_id],
        )
        .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
    Ok(Stage2CleanupCounts {
        candidate_fields,
        verifications,
        artifacts,
    })
}

impl Stage2RunWriteStore for PostgresResourceIdentityStore {
    fn clear_exact_run_writes(
        &mut self,
        session_id: &str,
        writer_run_id: &str,
    ) -> Result<Stage2CleanupCounts, Stage2DomainError> {
        let parsed = parse_persistent_stage2_session_id(session_id).ok_or_else(|| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::Validation,
                "persistent Stage 2 session ID must be a positive canonical decimal",
            )
        })?;
        self.clear_stage2_run_writes(parsed, writer_run_id)
            .map_err(|error| {
                let kind = match error.kind() {
                    Stage2StorageErrorKind::InvalidInput => Stage2DomainErrorKind::Validation,
                    Stage2StorageErrorKind::ReviewPending
                    | Stage2StorageErrorKind::RevisionConflict => Stage2DomainErrorKind::Conflict,
                    Stage2StorageErrorKind::NotFound => Stage2DomainErrorKind::NotFound,
                    Stage2StorageErrorKind::SourceNotVerified
                    | Stage2StorageErrorKind::StorageUnavailable => Stage2DomainErrorKind::Storage,
                    Stage2StorageErrorKind::StorageIntegrity => {
                        Stage2DomainErrorKind::StorageIntegrity
                    }
                };
                Stage2DomainError::new(kind, error.to_string())
            })
    }
}

fn validate_stage2_package_admissions(
    admissions: &[Stage2PackageAdmission],
) -> Result<String, Stage2StorageError> {
    if admissions.is_empty() || admissions.len() > 256 {
        return Err(error(Stage2StorageErrorKind::InvalidInput));
    }
    let mut owner_id = None::<String>;
    let mut resource_ids = BTreeSet::new();
    let mut package_keys = BTreeSet::new();
    let mut frozen_route = None::<LlmToolboxRoute>;
    let mut total_items = 0_usize;
    for admission in admissions {
        validate_id(&admission.package_key)?;
        validate_id(&admission.idempotency_key)?;
        admission
            .frozen_route
            .validate()
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        match frozen_route.as_ref() {
            Some(existing) if existing != &admission.frozen_route => {
                return Err(error(Stage2StorageErrorKind::InvalidInput));
            }
            Some(_) => {}
            None => frozen_route = Some(admission.frozen_route.clone()),
        }
        if admission.resource_id == 0
            || admission.expected_record_revision == 0
            || admission.now_unix_ms == 0
            || admission.items.is_empty()
            || !resource_ids.insert(admission.resource_id)
            || !package_keys.insert(admission.package_key.as_str())
        {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        total_items = total_items.saturating_add(admission.items.len());
        if total_items > 4096 {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
        let mut item_ids = BTreeSet::new();
        for item in &admission.items {
            validate_create_session(&item.request)?;
            item.stage1_fact_context
                .validate()
                .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
            if item.request.generation != 0
                || item.request.source.resource_id != admission.resource_id
                || !item_ids.insert(item.request.source.item_id.as_str())
                || item
                    .stage1_fact_context
                    .resolved_classification
                    .classification_id
                    != item.request.classification_id
            {
                return Err(error(Stage2StorageErrorKind::InvalidInput));
            }
            match owner_id.as_deref() {
                Some(existing) if existing != item.request.source.owner_id => {
                    return Err(error(Stage2StorageErrorKind::InvalidInput));
                }
                Some(_) => {}
                None => owner_id = Some(item.request.source.owner_id.clone()),
            }
        }
    }
    owner_id.ok_or_else(|| error(Stage2StorageErrorKind::InvalidInput))
}

fn hash_stage2_admission_part(hasher: &mut Sha256, value: &[u8]) {
    hasher.update((value.len() as u64).to_be_bytes());
    hasher.update(value);
}

fn stage2_package_admission_fingerprint(
    admission: &Stage2PackageAdmission,
) -> Result<String, Stage2StorageError> {
    let mut hasher = Sha256::new();
    hasher.update(b"yichen.resource-stage2.package-admission.v1\0");
    hash_stage2_admission_part(&mut hasher, admission.package_key.as_bytes());
    hasher.update(admission.resource_id.to_be_bytes());
    hasher.update(admission.expected_record_revision.to_be_bytes());
    hash_stage2_admission_part(&mut hasher, admission.frozen_route.channel_id.as_bytes());
    hash_stage2_admission_part(&mut hasher, admission.frozen_route.model_id.as_bytes());
    hash_stage2_admission_part(
        &mut hasher,
        admission.frozen_route.definition_fingerprint.as_bytes(),
    );
    hasher.update((admission.items.len() as u64).to_be_bytes());
    for item in &admission.items {
        let request = &item.request;
        for value in [
            request.source.owner_id.as_str(),
            request.source.record_id.as_str(),
            request.source.item_id.as_str(),
            request.source.stage_id.as_str(),
            request.source.schema_manifest_sha256.as_str(),
            request.classification_id.as_str(),
            request.pipeline_id.as_str(),
            request.output_schema_manifest_sha256.as_str(),
            request.idempotency_key.as_str(),
        ] {
            hash_stage2_admission_part(&mut hasher, value.as_bytes());
        }
        for value in [
            request.source.publication_revision,
            request.source.data_revision,
            request.source.index_revision,
            request.source.resource_id,
            request.classification_catalog_version,
            request.pipeline_version,
        ] {
            hasher.update(value.to_be_bytes());
        }
        let nodes = serde_json::to_vec(&request.nodes)
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        hash_stage2_admission_part(&mut hasher, &nodes);
        let fact_context = serde_json::to_vec(&item.stage1_fact_context)
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        hash_stage2_admission_part(&mut hasher, &fact_context);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn query_stage2_package_run_by_idempotency<C: postgres::GenericClient>(
    client: &mut C,
    owner_id: &str,
    idempotency_key: &str,
) -> Result<Option<postgres::Row>, Stage2StorageError> {
    client
        .query_opt(
            "SELECT package_run_id, owner_id, resource_id, package_key,
                    generation, revision, state, admission_fingerprint,
                    frozen_route, updated_at_unix_ms
             FROM yichen_resource.resource_stage2_package_runs
             WHERE owner_id = $1 AND idempotency_key = $2
             FOR UPDATE",
            &[&owner_id, &idempotency_key],
        )
        .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))
}

fn stage2_package_record_from_row<C: postgres::GenericClient>(
    client: &mut C,
    row: &postgres::Row,
    expected: Option<&Stage2PackageAdmission>,
) -> Result<Stage2PackageRunRecord, Stage2StorageError> {
    let package_run_id = from_i64(row.get("package_run_id"))?;
    let session_rows = client
        .query(
            "SELECT item_id, session_id
             FROM yichen_resource.resource_stage2_package_items
             WHERE package_run_id = $1
             ORDER BY ordinal",
            &[&to_i64(package_run_id)?],
        )
        .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
    if session_rows.is_empty() {
        return Err(error(Stage2StorageErrorKind::StorageIntegrity));
    }
    if let Some(expected) = expected {
        let observed_items = session_rows
            .iter()
            .map(|item| item.get::<_, String>("item_id"))
            .collect::<Vec<_>>();
        let expected_items = expected
            .items
            .iter()
            .map(|item| item.request.source.item_id.clone())
            .collect::<Vec<_>>();
        if row.get::<_, i64>("resource_id") != to_i64(expected.resource_id)?
            || row.get::<_, String>("package_key") != expected.package_key
            || row
                .get::<_, Option<String>>("admission_fingerprint")
                .as_deref()
                != Some(stage2_package_admission_fingerprint(expected)?.as_str())
            || parse_stage2_frozen_route(row.get("frozen_route"))?
                != Some(expected.frozen_route.clone())
            || observed_items != expected_items
        {
            return Err(error(Stage2StorageErrorKind::RevisionConflict));
        }
    }
    Ok(Stage2PackageRunRecord {
        package_run_id,
        owner_id: row.get("owner_id"),
        resource_id: from_i64(row.get("resource_id"))?,
        package_key: row.get("package_key"),
        generation: from_i64(row.get("generation"))?,
        revision: from_i64(row.get("revision"))?,
        state: parse_stage2_package_state(row.get("state"))?,
        frozen_route: parse_stage2_frozen_route(row.get("frozen_route"))?,
        session_ids: session_rows
            .iter()
            .map(|item| from_i64(item.get("session_id")))
            .collect::<Result<Vec<_>, _>>()?,
        updated_at_unix_ms: from_i64(row.get("updated_at_unix_ms"))?,
    })
}

fn parse_stage2_frozen_route(
    value: Option<serde_json::Value>,
) -> Result<Option<LlmToolboxRoute>, Stage2StorageError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let route = serde_json::from_value::<LlmToolboxRoute>(value)
        .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?;
    route
        .validate()
        .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?;
    Ok(Some(route))
}

fn parse_stage2_package_state(
    value: String,
) -> Result<ResourceStage2PackageRunState, Stage2StorageError> {
    match value.as_str() {
        "prepared" => Ok(ResourceStage2PackageRunState::Prepared),
        "running" => Ok(ResourceStage2PackageRunState::Running),
        "paused" => Ok(ResourceStage2PackageRunState::Paused),
        "cancelling" => Ok(ResourceStage2PackageRunState::Cancelling),
        "completed" => Ok(ResourceStage2PackageRunState::Completed),
        "failed" => Ok(ResourceStage2PackageRunState::Failed),
        "cancelled" => Ok(ResourceStage2PackageRunState::Cancelled),
        _ => Err(error(Stage2StorageErrorKind::StorageIntegrity)),
    }
}

fn map_stage2_insert_error(error_value: postgres::Error) -> Stage2StorageError {
    if error_value
        .code()
        .is_some_and(|code| code == &postgres::error::SqlState::UNIQUE_VIOLATION)
    {
        error(Stage2StorageErrorKind::RevisionConflict)
    } else {
        error(Stage2StorageErrorKind::StorageUnavailable)
    }
}

/// Loads the frozen Stage 1 schema manifest embedded in the exact published
/// section of the portable credential.
fn read_frozen_stage1_manifest_from_credential(
    credential_path: &Path,
    source: &StageNeutralPublicationPairSelector,
) -> Result<ResourceIndexSchemaManifest, Stage2StorageError> {
    let _lock = CredentialFileLock::acquire(credential_path)
        .map_err(|_| error(Stage2StorageErrorKind::SourceNotVerified))?;
    recover_backup(credential_path)
        .map_err(|_| error(Stage2StorageErrorKind::SourceNotVerified))?;
    let package = read_package(credential_path)
        .map_err(|_| error(Stage2StorageErrorKind::SourceNotVerified))?;
    let document = read_existing_index_document(&package)
        .map_err(|_| error(Stage2StorageErrorKind::SourceNotVerified))?
        .ok_or_else(|| error(Stage2StorageErrorKind::SourceNotVerified))?;
    document
        .published_sections
        .iter()
        .filter_map(|raw| serde_json::from_value::<ResourceIndexPublishedSection>(raw.clone()).ok())
        .find(|section| {
            section.data.key.record_id == source.record_id
                && section.data.key.stage_id == source.stage_id
                && section.data.key.schema_manifest_sha256 == source.schema_manifest_sha256
                && section.manifest.schema_manifest_sha256 == source.schema_manifest_sha256
        })
        .map(|section| section.manifest.clone())
        .ok_or_else(|| error(Stage2StorageErrorKind::SourceNotVerified))
}

fn query_locked_stage2_pipeline_catalog<C: postgres::GenericClient>(
    client: &mut C,
    owner_id: &str,
) -> Result<ResourceStage2PipelineCatalogAggregate, Stage2StorageError> {
    let rows = client
        .query(
            "SELECT aggregate_kind, payload
             FROM yichen_resource.resource_stage2_aggregates
             WHERE owner_id = $1
               AND aggregate_kind = 'pipeline_catalog'
             FOR SHARE",
            &[&owner_id],
        )
        .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
    let mut pipelines = None;
    for row in rows {
        let kind = parse_aggregate_kind(row.get::<_, String>(0).as_str())?;
        match parse_aggregate_payload(kind, row.get(1))? {
            Stage2AggregatePayload::PipelineCatalog(value) => {
                pipelines = Some(value);
            }
            Stage2AggregatePayload::ClassificationCatalog(_) => {
                return Err(error(Stage2StorageErrorKind::StorageIntegrity));
            }
        }
    }
    let pipelines = pipelines.ok_or_else(|| error(Stage2StorageErrorKind::NotFound))?;
    validate_stage2_pipeline_catalog_for_storage(&pipelines)
        .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?;
    Ok(pipelines)
}

fn query_conflicting_stage2_session<C: postgres::GenericClient>(
    client: &mut C,
    request: &CreateStage2SessionRequest,
) -> Result<Option<postgres::Row>, Stage2StorageError> {
    client
        .query_opt(
            "SELECT session_id, owner_id, resource_id, item_id, revision, state,
                    source_record_id, source_publication_revision,
                    source_data_revision, source_index_revision, source_stage_id,
                    source_schema_manifest_sha256, classification_catalog_version,
                    classification_id, pipeline_id, pipeline_version,
                    output_schema_manifest_sha256, generation, nodes, idempotency_key,
                    stage1_fact_context
             FROM yichen_resource.resource_stage2_sessions
             WHERE owner_id = $1 AND (
                 idempotency_key = $7 OR (
                     resource_id = $2 AND item_id = $3 AND source_record_id = $4
                     AND source_publication_revision = $5 AND generation = $6
                 )
             )
             ORDER BY (idempotency_key = $7) DESC, session_id
             LIMIT 1
             FOR UPDATE",
            &[
                &request.source.owner_id,
                &to_i64(request.source.resource_id)?,
                &request.source.item_id,
                &request.source.record_id,
                &to_i64(request.source.publication_revision)?,
                &to_i64(request.generation)?,
                &request.idempotency_key,
            ],
        )
        .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))
}

fn allocate_stage2_force_generation<C: postgres::GenericClient>(
    client: &mut C,
    request: &CreateStage2SessionRequest,
    stage1_fact_context: &Value,
) -> Result<u64, Stage2StorageError> {
    let latest = client
        .query_opt(
            "SELECT generation, state, classification_catalog_version,
                    classification_id, pipeline_id, pipeline_version,
                    output_schema_manifest_sha256, stage1_fact_context
             FROM yichen_resource.resource_stage2_sessions
             WHERE owner_id = $1 AND resource_id = $2 AND item_id = $3
               AND source_record_id = $4 AND source_publication_revision = $5
             ORDER BY generation DESC
             LIMIT 1
             FOR UPDATE",
            &[
                &request.source.owner_id,
                &to_i64(request.source.resource_id)?,
                &request.source.item_id,
                &request.source.record_id,
                &to_i64(request.source.publication_revision)?,
            ],
        )
        .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
    let Some(latest) = latest else {
        return Ok(1);
    };
    if latest.get::<_, String>(1) != "frozen"
        || from_i64(latest.get(2))? != request.classification_catalog_version
        || latest.get::<_, String>(3) != request.classification_id
        || latest.get::<_, String>(4) != request.pipeline_id
        || from_i64(latest.get(5))? != request.pipeline_version
        || latest.get::<_, String>(6) != request.output_schema_manifest_sha256
        || latest.get::<_, Option<Value>>(7).as_ref() != Some(stage1_fact_context)
    {
        return Err(error(Stage2StorageErrorKind::RevisionConflict));
    }
    from_nonnegative_i64(latest.get(0))?
        .checked_add(1)
        .ok_or_else(|| error(Stage2StorageErrorKind::RevisionConflict))
}

fn validate_stage2_generation_predecessor<C: postgres::GenericClient>(
    client: &mut C,
    request: &CreateStage2SessionRequest,
    stage1_fact_context: &Value,
) -> Result<(), Stage2StorageError> {
    let latest = client
        .query_opt(
            "SELECT generation, state, classification_catalog_version,
                    classification_id, pipeline_id, pipeline_version,
                    output_schema_manifest_sha256, stage1_fact_context
             FROM yichen_resource.resource_stage2_sessions
             WHERE owner_id = $1 AND resource_id = $2 AND item_id = $3
               AND source_record_id = $4 AND source_publication_revision = $5
             ORDER BY generation DESC
             LIMIT 1
             FOR UPDATE",
            &[
                &request.source.owner_id,
                &to_i64(request.source.resource_id)?,
                &request.source.item_id,
                &request.source.record_id,
                &to_i64(request.source.publication_revision)?,
            ],
        )
        .map_err(|_| error(Stage2StorageErrorKind::StorageUnavailable))?;
    let Some(latest) = latest else {
        return if request.generation == 1 {
            Ok(())
        } else {
            Err(error(Stage2StorageErrorKind::RevisionConflict))
        };
    };
    let latest_generation = from_nonnegative_i64(latest.get(0))?;
    if request.generation != latest_generation.saturating_add(1)
        || latest.get::<_, String>(1) != "frozen"
        || from_i64(latest.get(2))? != request.classification_catalog_version
        || latest.get::<_, String>(3) != request.classification_id
        || latest.get::<_, String>(4) != request.pipeline_id
        || from_i64(latest.get(5))? != request.pipeline_version
        || latest.get::<_, String>(6) != request.output_schema_manifest_sha256
        || latest.get::<_, Option<Value>>(7).as_ref() != Some(stage1_fact_context)
    {
        return Err(error(Stage2StorageErrorKind::RevisionConflict));
    }
    Ok(())
}

fn validate_session_against_locked_catalog(
    request: &CreateStage2SessionRequest,
    stage1_fact_context: &ResourceStage2Stage1FactContext,
    pipelines: &ResourceStage2PipelineCatalogAggregate,
) -> Result<(), Stage2StorageError> {
    let frozen_classification = ResourceIndexClassificationDefinition {
        classification_id: stage1_fact_context
            .resolved_classification
            .classification_id
            .clone(),
        display_name: stage1_fact_context
            .resolved_classification
            .display_name
            .clone(),
        explanation: stage1_fact_context
            .resolved_classification
            .explanation
            .clone(),
    };
    let stage1_catalog_version_key =
        stage1_classification_catalog_version_key(&request.source.schema_manifest_sha256)
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
    let resolved = resolve_stage2_pipeline_for_stage1(
        &frozen_classification,
        stage1_catalog_version_key,
        pipelines,
    )
    .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
    let mut prepared = prepare_stage2_session(
        "1",
        &request.source.owner_id,
        request.source.resource_id,
        &request.source.item_id,
        ResourceStage2Stage1SourceRef {
            record_id: request.source.record_id.clone(),
            publication_revision: request.source.publication_revision,
            data_revision: request.source.data_revision,
            index_revision: request.source.index_revision,
            stage_id: request.source.stage_id.clone(),
            schema_manifest_sha256: request.source.schema_manifest_sha256.clone(),
        },
        stage1_fact_context.clone(),
        &resolved,
    )
    .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
    // `prepare_stage2_session` creates the first generation by design. The
    // storage request is authoritative for an explicit force rebuild, so the
    // locked snapshot comparison must retain that requested generation.
    prepared.generation = request.generation;
    if request.classification_catalog_version != prepared.classification_catalog_version
        || request.classification_id != prepared.classification_id
        || request.pipeline_id != prepared.pipeline_id
        || request.pipeline_version != prepared.pipeline_version
        || request.output_schema_manifest_sha256 != prepared.output_schema_manifest_sha256
        || request.generation != prepared.generation
        || request.nodes != prepared.nodes
    {
        return Err(error(Stage2StorageErrorKind::RevisionConflict));
    }
    Ok(())
}

fn parse_session_row(row: &postgres::Row) -> Result<Stage2SessionRecord, Stage2StorageError> {
    Ok(Stage2SessionRecord {
        session_id: from_i64(row.get(0))?,
        owner_id: row.get(1),
        resource_id: from_i64(row.get(2))?,
        item_id: row.get(3),
        revision: from_i64(row.get(4))?,
        state: parse_session_state(row.get::<_, String>(5).as_str())?,
    })
}

fn session_conflict_matches_request(
    row: &postgres::Row,
    request: &CreateStage2SessionRequest,
    nodes: &Value,
    stage1_fact_context: &Value,
) -> Result<bool, Stage2StorageError> {
    Ok(from_i64(row.get(2))? == request.source.resource_id
        && row.get::<_, String>(3).as_str() == request.source.item_id.as_str()
        && row.get::<_, String>(6).as_str() == request.source.record_id.as_str()
        && from_i64(row.get(7))? == request.source.publication_revision
        && from_i64(row.get(8))? == request.source.data_revision
        && from_i64(row.get(9))? == request.source.index_revision
        && row.get::<_, String>(10).as_str() == request.source.stage_id.as_str()
        && row.get::<_, String>(11).as_str() == request.source.schema_manifest_sha256.as_str()
        && from_i64(row.get(12))? == request.classification_catalog_version
        && row.get::<_, String>(13).as_str() == request.classification_id.as_str()
        && row.get::<_, String>(14).as_str() == request.pipeline_id.as_str()
        && from_i64(row.get(15))? == request.pipeline_version
        && row.get::<_, String>(16).as_str() == request.output_schema_manifest_sha256.as_str()
        && (request.generation == 0 || from_i64(row.get(17))? == request.generation)
        && row.get::<_, Value>(18) == *nodes
        && row.get::<_, String>(19) == request.idempotency_key
        && row.get::<_, Value>(20) == *stage1_fact_context)
}

pub(crate) fn parse_full_session(
    owner_id: &str,
    session_id: u64,
    row: &postgres::Row,
) -> Result<ResourceStage2Session, Stage2StorageError> {
    let session = ResourceStage2Session {
        session_id: session_id.to_string(),
        owner_id: owner_id.to_owned(),
        resource_id: from_i64(row.get(0))?,
        item_id: row.get(1),
        source: ResourceStage2Stage1SourceRef {
            record_id: row.get(2),
            publication_revision: from_i64(row.get(3))?,
            data_revision: from_i64(row.get(4))?,
            index_revision: from_i64(row.get(5))?,
            stage_id: row.get(6),
            schema_manifest_sha256: row.get(7),
        },
        source_schema_manifest_sha256: row.get(7),
        stage1_fact_context: serde_json::from_value(
            row.get::<_, Option<Value>>(17)
                .ok_or_else(|| error(Stage2StorageErrorKind::StorageIntegrity))?,
        )
        .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?,
        classification_catalog_version: from_i64(row.get(8))?,
        classification_id: row.get(9),
        pipeline_id: row.get(10),
        pipeline_version: from_i64(row.get(11))?,
        output_schema_manifest_sha256: row.get(12),
        generation: from_i64(row.get(13))?,
        revision: from_i64(row.get(14))?,
        state: parse_session_state(row.get::<_, String>(15).as_str())?,
        nodes: serde_json::from_value(row.get(16))
            .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?,
    };
    session
        .validate()
        .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?;
    Ok(session)
}

fn parse_aggregate_payload(
    kind: Stage2AggregateKind,
    payload: Value,
) -> Result<Stage2AggregatePayload, Stage2StorageError> {
    let parsed = match kind {
        Stage2AggregateKind::ClassificationCatalog => {
            serde_json::from_value(payload).map(Stage2AggregatePayload::ClassificationCatalog)
        }
        Stage2AggregateKind::PipelineCatalog => {
            serde_json::from_value(payload).map(Stage2AggregatePayload::PipelineCatalog)
        }
    }
    .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?;
    match &parsed {
        Stage2AggregatePayload::ClassificationCatalog(value) => value.validate(),
        Stage2AggregatePayload::PipelineCatalog(value) => value.validate(),
    }
    .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?;
    Ok(parsed)
}

fn parse_aggregate_kind(value: &str) -> Result<Stage2AggregateKind, Stage2StorageError> {
    match value {
        "classification_catalog" => Ok(Stage2AggregateKind::ClassificationCatalog),
        "pipeline_catalog" => Ok(Stage2AggregateKind::PipelineCatalog),
        _ => Err(error(Stage2StorageErrorKind::StorageIntegrity)),
    }
}

const fn aggregate_payload_generation(payload: &Stage2AggregatePayload) -> u64 {
    match payload {
        Stage2AggregatePayload::ClassificationCatalog(value) => value.generation,
        Stage2AggregatePayload::PipelineCatalog(value) => value.generation,
    }
}

fn validate_append_only_aggregate(
    current: &Stage2AggregatePayload,
    replacement: &Stage2AggregatePayload,
) -> Result<(), Stage2StorageError> {
    match (current, replacement) {
        (
            Stage2AggregatePayload::ClassificationCatalog(current),
            Stage2AggregatePayload::ClassificationCatalog(replacement),
        ) => {
            if current.catalog_id != replacement.catalog_id
                || replacement.versions.len() < current.versions.len()
                || replacement.versions[..current.versions.len()] != current.versions
            {
                return Err(error(Stage2StorageErrorKind::InvalidInput));
            }
        }
        (
            Stage2AggregatePayload::PipelineCatalog(current),
            Stage2AggregatePayload::PipelineCatalog(replacement),
        ) => {
            if current.catalog_id != replacement.catalog_id {
                return Err(error(Stage2StorageErrorKind::InvalidInput));
            }
            for current_pipeline in &current.pipelines {
                let Some(replacement_pipeline) = replacement
                    .pipelines
                    .iter()
                    .find(|candidate| candidate.pipeline_id == current_pipeline.pipeline_id)
                else {
                    return Err(error(Stage2StorageErrorKind::InvalidInput));
                };
                if replacement_pipeline.versions.len() < current_pipeline.versions.len()
                    || replacement_pipeline.versions[..current_pipeline.versions.len()]
                        != current_pipeline.versions
                {
                    return Err(error(Stage2StorageErrorKind::InvalidInput));
                }
            }
        }
        _ => return Err(error(Stage2StorageErrorKind::InvalidInput)),
    }
    Ok(())
}

fn validate_cross_catalog_candidate(
    replacement: &Stage2AggregatePayload,
    other: Option<&Stage2AggregatePayload>,
) -> Result<(), Stage2StorageError> {
    match replacement {
        Stage2AggregatePayload::ClassificationCatalog(classifications) => {
            validate_stage2_classification_catalog_for_storage(classifications)
        }
        Stage2AggregatePayload::PipelineCatalog(pipelines) => {
            // Production Stage 2 owns only this processing catalog. A legacy
            // classification row, if present, must never block pipeline seed,
            // migration or publish.
            return validate_stage2_pipeline_catalog_for_storage(pipelines)
                .map_err(|_| error(Stage2StorageErrorKind::InvalidInput));
        }
    }
    .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
    let Some(other) = other else {
        return Ok(());
    };
    let (classifications, pipelines) = match (replacement, other) {
        (
            Stage2AggregatePayload::ClassificationCatalog(classifications),
            Stage2AggregatePayload::PipelineCatalog(pipelines),
        )
        | (
            Stage2AggregatePayload::PipelineCatalog(pipelines),
            Stage2AggregatePayload::ClassificationCatalog(classifications),
        ) => (classifications, pipelines),
        _ => return Err(error(Stage2StorageErrorKind::StorageIntegrity)),
    };
    validate_stage2_catalogs(classifications, pipelines)
        .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))
}

fn parse_pending_field(
    session_id: u64,
    row: &postgres::Row,
) -> Result<ResourceStage2PendingField, Stage2StorageError> {
    let values: Value = row.get(3);
    let human_values: Option<Value> = row.get(9);
    let field = ResourceStage2PendingField {
        session_id: session_id.to_string(),
        field_id: row.get(0),
        field_contract: serde_json::from_value(row.get(1))
            .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?,
        candidate_status: parse_candidate_status(row.get::<_, String>(2).as_str())?,
        candidate_values: values
            .as_array()
            .cloned()
            .ok_or_else(|| error(Stage2StorageErrorKind::StorageIntegrity))?,
        candidate_source_refs: serde_json::from_value(row.get(4))
            .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?,
        candidate_writer_run_id: row.get(5),
        verification_status: parse_verification_status(row.get::<_, String>(6).as_str())?,
        verification_note: row.get(7),
        verification_writer_run_id: row.get(8),
        human_draft_values: match human_values {
            Some(value) => Some(
                value
                    .as_array()
                    .cloned()
                    .ok_or_else(|| error(Stage2StorageErrorKind::StorageIntegrity))?,
            ),
            None => None,
        },
        human_draft_reason: row.get(10),
        human_draft_revision: from_nonnegative_i64(row.get(11))?,
        revision: from_i64(row.get(12))?,
    };
    field
        .validate()
        .map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))?;
    Ok(field)
}

fn validate_create_session(request: &CreateStage2SessionRequest) -> Result<(), Stage2StorageError> {
    validate_pair_selector(&request.source)?;
    validate_id(&request.classification_id)?;
    validate_id(&request.pipeline_id)?;
    validate_id(&request.idempotency_key)?;
    validate_node_snapshots(&request.nodes)?;
    if request.classification_catalog_version == 0
        || request.pipeline_version == 0
        || request.now_unix_ms == 0
        || request.source.stage_id != RESOURCE_STAGE1_PUBLICATION_STAGE_ID
        || !is_sha256(&request.output_schema_manifest_sha256)
    {
        return Err(error(Stage2StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_public_create_session(
    request: &CreateStage2SessionRequest,
) -> Result<(), Stage2StorageError> {
    validate_pair_selector(&request.source)?;
    validate_id(&request.classification_id)?;
    validate_id(&request.idempotency_key)?;
    if request.now_unix_ms == 0 || request.source.stage_id != RESOURCE_STAGE1_PUBLICATION_STAGE_ID {
        return Err(error(Stage2StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_pair_selector(
    selector: &StageNeutralPublicationPairSelector,
) -> Result<(), Stage2StorageError> {
    validate_id(&selector.owner_id)?;
    validate_id(&selector.record_id)?;
    validate_id(&selector.item_id)?;
    validate_id(&selector.stage_id)?;
    if selector.publication_revision == 0
        || selector.data_revision == 0
        || selector.index_revision == 0
        || selector.resource_id == 0
        || !is_sha256(&selector.schema_manifest_sha256)
    {
        return Err(error(Stage2StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_id(value: &str) -> Result<(), Stage2StorageError> {
    if value.is_empty()
        || value.len() > 128
        || !value.is_ascii()
        || value.chars().any(char::is_whitespace)
    {
        return Err(error(Stage2StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_stage2_execution_claim(
    owner_id: &str,
    worker_id: &str,
    execution_token: &str,
    now_unix_ms: u64,
    lease_expires_at_unix_ms: u64,
) -> Result<(), Stage2StorageError> {
    validate_id(owner_id)?;
    validate_id(worker_id)?;
    validate_id(execution_token)?;
    if now_unix_ms == 0
        || lease_expires_at_unix_ms <= now_unix_ms
        || lease_expires_at_unix_ms.saturating_sub(now_unix_ms)
            > RESOURCE_STAGE2_EXECUTION_LEASE_MS_MAX
    {
        return Err(error(Stage2StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_stage2_execution_authority(
    authority: &Stage2ExecutionAuthority,
    now_unix_ms: u64,
) -> Result<(), Stage2StorageError> {
    validate_id(&authority.owner_id)?;
    validate_id(&authority.worker_id)?;
    validate_id(&authority.execution_token)?;
    if authority.session_id == 0 || authority.execution_epoch == 0 || now_unix_ms == 0 {
        return Err(error(Stage2StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn stage2_execution_authority_from_row(
    row: &postgres::Row,
    owner_id: &str,
    worker_id: &str,
    execution_token: &str,
    expected_lease_expires_at_unix_ms: u64,
) -> Result<Stage2ExecutionAuthority, Stage2StorageError> {
    let authority = Stage2ExecutionAuthority {
        owner_id: owner_id.to_owned(),
        session_id: from_i64(row.get("session_id"))?,
        worker_id: worker_id.to_owned(),
        execution_token: execution_token.to_owned(),
        execution_epoch: from_i64(row.get("execution_epoch"))?,
        lease_expires_at_unix_ms: from_i64(row.get("execution_lease_expires_at_unix_ms"))?,
        resume_attempt_count: from_i64(row.get("resume_attempt_count"))?,
    };
    if authority.lease_expires_at_unix_ms != expected_lease_expires_at_unix_ms {
        return Err(error(Stage2StorageErrorKind::StorageIntegrity));
    }
    Ok(authority)
}

fn validate_authoring_binding(
    binding: &ResourceStage2AuthoringBinding,
) -> Result<(), Stage2StorageError> {
    validate_id(&binding.binding_id)?;
    validate_id(&binding.run_id)?;
    validate_id(&binding.target_id)?;
    if binding.expected_revision == 0 || binding.expires_at_unix_ms == 0 {
        return Err(error(Stage2StorageErrorKind::InvalidInput));
    }
    Ok(())
}

fn parse_persistent_stage2_session_id(value: &str) -> Option<u64> {
    let parsed = value.parse::<u64>().ok()?;
    (parsed > 0 && parsed.to_string() == value).then_some(parsed)
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn to_i64(value: u64) -> Result<i64, Stage2StorageError> {
    i64::try_from(value).map_err(|_| error(Stage2StorageErrorKind::InvalidInput))
}

fn from_i64(value: i64) -> Result<u64, Stage2StorageError> {
    u64::try_from(value)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| error(Stage2StorageErrorKind::StorageIntegrity))
}

fn from_nonnegative_i64(value: i64) -> Result<u64, Stage2StorageError> {
    u64::try_from(value).map_err(|_| error(Stage2StorageErrorKind::StorageIntegrity))
}

const fn candidate_status(status: ResourceStage2CandidateStatus) -> &'static str {
    match status {
        ResourceStage2CandidateStatus::Missing => "missing",
        ResourceStage2CandidateStatus::Present => "present",
        ResourceStage2CandidateStatus::Unknown => "unknown",
        ResourceStage2CandidateStatus::NotApplicable => "not_applicable",
    }
}

fn parse_candidate_status(
    value: &str,
) -> Result<ResourceStage2CandidateStatus, Stage2StorageError> {
    match value {
        "missing" => Ok(ResourceStage2CandidateStatus::Missing),
        "present" => Ok(ResourceStage2CandidateStatus::Present),
        "unknown" => Ok(ResourceStage2CandidateStatus::Unknown),
        "not_applicable" => Ok(ResourceStage2CandidateStatus::NotApplicable),
        _ => Err(error(Stage2StorageErrorKind::StorageIntegrity)),
    }
}

const fn verification_status(status: ResourceStage2VerificationStatus) -> &'static str {
    match status {
        ResourceStage2VerificationStatus::Pending => "pending",
        ResourceStage2VerificationStatus::Passed => "passed",
        ResourceStage2VerificationStatus::NeedsModification => "needs_modification",
        ResourceStage2VerificationStatus::AllowedUnknown => "allowed_unknown",
    }
}

fn parse_verification_status(
    value: &str,
) -> Result<ResourceStage2VerificationStatus, Stage2StorageError> {
    match value {
        "pending" => Ok(ResourceStage2VerificationStatus::Pending),
        "passed" => Ok(ResourceStage2VerificationStatus::Passed),
        "needs_modification" => Ok(ResourceStage2VerificationStatus::NeedsModification),
        "allowed_unknown" => Ok(ResourceStage2VerificationStatus::AllowedUnknown),
        _ => Err(error(Stage2StorageErrorKind::StorageIntegrity)),
    }
}

fn parse_session_state(value: &str) -> Result<ResourceStage2SessionState, Stage2StorageError> {
    match value {
        "prepared" => Ok(ResourceStage2SessionState::Prepared),
        "running" => Ok(ResourceStage2SessionState::Running),
        "paused" => Ok(ResourceStage2SessionState::Paused),
        "cancelling" => Ok(ResourceStage2SessionState::Cancelling),
        "ready_for_review" => Ok(ResourceStage2SessionState::ReadyForReview),
        "failed" => Ok(ResourceStage2SessionState::Failed),
        "cancelled" => Ok(ResourceStage2SessionState::Cancelled),
        "frozen" => Ok(ResourceStage2SessionState::Frozen),
        _ => Err(error(Stage2StorageErrorKind::StorageIntegrity)),
    }
}

const fn session_state(state: ResourceStage2SessionState) -> &'static str {
    match state {
        ResourceStage2SessionState::Prepared => "prepared",
        ResourceStage2SessionState::Running => "running",
        ResourceStage2SessionState::Paused => "paused",
        ResourceStage2SessionState::Cancelling => "cancelling",
        ResourceStage2SessionState::ReadyForReview => "ready_for_review",
        ResourceStage2SessionState::Failed => "failed",
        ResourceStage2SessionState::Cancelled => "cancelled",
        ResourceStage2SessionState::Frozen => "frozen",
    }
}

const fn legal_session_transition(
    from: ResourceStage2SessionState,
    to: ResourceStage2SessionState,
) -> bool {
    matches!(
        (from, to),
        (
            ResourceStage2SessionState::Prepared,
            ResourceStage2SessionState::Running
        ) | (
            ResourceStage2SessionState::Prepared,
            ResourceStage2SessionState::Cancelling
        ) | (
            ResourceStage2SessionState::Prepared,
            ResourceStage2SessionState::Frozen
        ) | (
            ResourceStage2SessionState::Running,
            ResourceStage2SessionState::Running
        ) | (
            ResourceStage2SessionState::Running,
            ResourceStage2SessionState::Paused
        ) | (
            ResourceStage2SessionState::Running,
            ResourceStage2SessionState::Cancelling
        ) | (
            ResourceStage2SessionState::Running,
            ResourceStage2SessionState::Failed
        ) | (
            ResourceStage2SessionState::Running,
            ResourceStage2SessionState::Frozen
        ) | (
            ResourceStage2SessionState::Paused,
            ResourceStage2SessionState::Running
        ) | (
            ResourceStage2SessionState::Paused,
            ResourceStage2SessionState::Paused
        ) | (
            ResourceStage2SessionState::Paused,
            ResourceStage2SessionState::Cancelling
        ) | (
            ResourceStage2SessionState::Paused,
            ResourceStage2SessionState::Failed
        ) | (
            ResourceStage2SessionState::Paused,
            ResourceStage2SessionState::Frozen
        ) | (
            ResourceStage2SessionState::Cancelling,
            ResourceStage2SessionState::Cancelling
        ) | (
            ResourceStage2SessionState::Cancelling,
            ResourceStage2SessionState::Cancelled
        ) | (
            ResourceStage2SessionState::Cancelling,
            ResourceStage2SessionState::Failed
        ) | (
            ResourceStage2SessionState::Cancelling,
            ResourceStage2SessionState::Frozen
        ) | (
            ResourceStage2SessionState::Failed,
            ResourceStage2SessionState::Running
        ) | (
            ResourceStage2SessionState::Failed,
            ResourceStage2SessionState::Frozen
        )
    )
}

fn validate_node_snapshots(nodes: &[ResourceStage2NodeState]) -> Result<(), Stage2StorageError> {
    if nodes.is_empty() || nodes.len() > RESOURCE_STAGE2_MAX_NODES {
        return Err(error(Stage2StorageErrorKind::InvalidInput));
    }
    let mut node_ids = BTreeSet::new();
    for node in nodes {
        node.validate()
            .map_err(|_| error(Stage2StorageErrorKind::InvalidInput))?;
        if !node_ids.insert(node.node_id.as_str()) {
            return Err(error(Stage2StorageErrorKind::InvalidInput));
        }
    }
    Ok(())
}

const fn error(kind: Stage2StorageErrorKind) -> Stage2StorageError {
    let code = match kind {
        Stage2StorageErrorKind::InvalidInput => "resource.stage2.storage.invalid_input",
        Stage2StorageErrorKind::NotFound => "resource.stage2.storage.not_found",
        Stage2StorageErrorKind::SourceNotVerified => "resource.stage2.source_not_verified",
        Stage2StorageErrorKind::ReviewPending => "resource.manager_review_pending",
        Stage2StorageErrorKind::RevisionConflict => "resource.stage2.storage.revision_conflict",
        Stage2StorageErrorKind::StorageUnavailable => {
            "resource.stage2.storage.dependency_unavailable"
        }
        Stage2StorageErrorKind::StorageIntegrity => "resource.stage2.storage.integrity_failure",
    };
    Stage2StorageError {
        kind,
        code,
        safe_detail: None,
    }
}

fn stage2_review_gate_storage_error(source: ResourceIdentityError) -> Stage2StorageError {
    match source.kind() {
        ResourceIdentityErrorKind::ReviewPending => error(Stage2StorageErrorKind::ReviewPending),
        ResourceIdentityErrorKind::InvalidRecord => error(Stage2StorageErrorKind::InvalidInput),
        ResourceIdentityErrorKind::StorageUnavailable => {
            error(Stage2StorageErrorKind::StorageUnavailable)
        }
        _ => error(Stage2StorageErrorKind::StorageIntegrity),
    }
}

fn fact_context_storage_error(error: Stage2ReadAdapterError) -> Stage2StorageError {
    Stage2StorageError {
        kind: Stage2StorageErrorKind::SourceNotVerified,
        code: error.code(),
        safe_detail: error.safe_detail().map(str::to_owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage2::seed_stage2_catalogs;

    #[test]
    fn retired_execution_workers_claim_only_explicit_stage2_cancellations() {
        let source = include_str!("stage2_storage.rs");
        let cancellation_claim = source
            .split_once("pub fn claim_next_cancelling_stage2_execution")
            .unwrap()
            .1
            .split_once("pub fn claim_stage2_execution")
            .unwrap()
            .0;
        let (capacity, candidate) = cancellation_claim.split_once("), candidate AS (").unwrap();
        assert!(capacity.contains("true,\n            session_id,"));
        assert!(capacity.contains("AND (NOT $7 OR session.state = 'cancelling')"));
        assert!(candidate.contains("AND (NOT $7 OR session.state = 'cancelling')"));
        assert!(candidate.contains("AND ($8::bigint IS NULL OR session.session_id = $8)"));
        assert!(candidate.contains("OR ($7 AND package.state = 'paused')"));
    }

    #[test]
    fn review_gate_is_scoped_to_selected_packages_and_rejects_mixed_selections() {
        let storage_source = include_str!("storage.rs");
        let gate_source = storage_source
            .split("fn ensure_selected_pending_review_gate_open_in_transaction")
            .nth(1)
            .expect("entry review gate")
            .split("fn ensure_batch_pending_review_gate_open_in_transaction")
            .next()
            .expect("bounded entry review gate");
        assert!(gate_source.contains("q.entry_id = ANY($2)"));
        assert!(gate_source.contains("package.package_key = ANY($2)"));
        assert!(gate_source.contains("session.resource_id = ANY($3)"));
        assert!(gate_source.contains("review.state IN ('pending', 'publishing')"));

        let blocks = |selected: &[&str], pending: &[&str]| {
            pending
                .iter()
                .any(|pending_entry| selected.contains(pending_entry))
        };
        assert!(!blocks(&["package-b"], &["package-a"]));
        assert!(blocks(&["package-a"], &["package-a"]));
        assert!(blocks(&["package-a", "package-b"], &["package-b"]));
    }

    #[test]
    fn package_admission_and_pending_writer_share_review_owner_lock_order() {
        let admission_source = include_str!("stage2_storage.rs")
            .split("pub fn create_stage2_package_runs")
            .nth(1)
            .expect("package admission")
            .split("pub fn list_stage2_package_runs")
            .next()
            .expect("bounded package admission");
        let owner_lock = admission_source
            .find("lock_pending_review_owner_in_transaction")
            .expect("review owner lock");
        let package_lock = admission_source
            .find("pg_advisory_xact_lock(2202")
            .expect("package lock");
        let gate = admission_source
            .find("ensure_stage2_pending_review_gate_open_in_transaction")
            .expect("authoritative entry gate");
        let first_catalog_lock = admission_source
            .find("FROM yichen_resource.catalogs")
            .expect("catalog lock");
        assert!(owner_lock < package_lock);
        assert!(package_lock < gate);
        assert!(gate < first_catalog_lock);

        let writer_source = include_str!("stage2_review.rs")
            .split("fn mark_stage2_ready_for_review_with_authority")
            .nth(1)
            .expect("pending writer")
            .split("pub fn save_stage2_review_draft")
            .next()
            .expect("bounded pending writer");
        let writer_lock = writer_source
            .find("lock_stage2_review_owner_in_transaction")
            .expect("writer owner lock");
        let first_session_read = writer_source
            .find("load_session_in_transaction")
            .expect("writer session read");
        let pending_insert = writer_source
            .find("INSERT INTO yichen_resource.resource_stage2_reviews")
            .expect("typed pending insert");
        assert!(writer_lock < first_session_read);
        assert!(writer_lock < pending_insert);
    }

    #[test]
    fn review_pending_has_the_stable_resource_manager_error_code() {
        let pending = error(Stage2StorageErrorKind::ReviewPending);
        assert_eq!(pending.code(), "resource.manager_review_pending");
    }

    #[test]
    fn durable_execution_migration_owns_cross_process_fences_and_due_ordering() {
        for required in [
            "execution_worker_id",
            "execution_token",
            "execution_epoch",
            "execution_lease_expires_at_unix_ms",
            "resume_not_before_unix_ms",
            "resume_attempt_count",
            "resource_stage2_sessions_owner_resume_due",
        ] {
            assert!(
                RESOURCE_STAGE2_DURABLE_EXECUTION_MIGRATION_SQL.contains(required),
                "missing Stage 2 durable scheduler field: {required}"
            );
        }
    }

    #[test]
    fn runtime_failure_isolation_includes_a_paused_active_writer() {
        let method = include_str!("stage2_storage.rs")
            .split("pub fn freeze_stage2_session_after_runtime_failure")
            .nth(1)
            .expect("runtime failure isolation method")
            .split("pub fn claim_next_stage2_execution")
            .next()
            .expect("bounded runtime failure isolation method");
        assert!(method.contains("state IN ('prepared', 'running', 'paused', 'cancelling')"));
        assert!(method.contains("Ok(updated == 1)"));
    }

    #[test]
    fn package_migration_freezes_the_exact_route_and_terminalizes_route_less_work() {
        for required in [
            "frozen_route jsonb",
            "resource_stage2_new_package_has_frozen_route",
            "WHERE frozen_route IS NULL",
            "SET state = 'frozen'",
            "THEN 'failed'",
            "legacy_backfill = true",
            "WHERE NOT legacy_backfill",
        ] {
            assert!(
                RESOURCE_STAGE2_PACKAGE_EXECUTION_MIGRATION_SQL.contains(required),
                "missing Stage 2 frozen-route migration fence: {required}"
            );
        }
        assert!(
            RESOURCE_STAGE2_PACKAGE_EXECUTION_MIGRATION_SQL
                .contains("legacy_backfill OR frozen_route IS NOT NULL"),
            "new package rows must never be admitted without an exact route"
        );
    }

    #[test]
    fn package_cancel_reconciliation_preserves_trigger_priority() {
        let priority = [
            "WHEN package.state = 'paused'",
            "WHEN package.state = 'cancelling'",
            "WHEN bool_or(session.state = 'cancelling')",
            "WHEN bool_or(session.state = 'running')",
            "WHEN bool_or(session.state = 'prepared')",
            "WHEN bool_or(session.state = 'paused')",
            "WHEN bool_or(session.state IN ('failed', 'frozen'))",
            "WHEN bool_or(session.state = 'cancelled')",
            "ELSE 'completed'",
        ];
        let mut offset = 0;
        for clause in priority {
            let position = STAGE2_PACKAGE_CANCEL_RECONCILE_SQL[offset..]
                .find(clause)
                .unwrap_or_else(|| panic!("missing package cancel aggregation clause: {clause}"));
            offset += position + clause.len();
        }
        for clause in [
            "WHEN parent.state = 'paused'",
            "WHEN parent.state = 'cancelling'",
            "WHEN bool_or(session.state = 'cancelling')",
            "WHEN bool_or(session.state = 'running')",
            "WHEN bool_or(session.state = 'prepared')",
            "WHEN bool_or(session.state = 'paused')",
            "WHEN bool_or(session.state IN ('failed', 'frozen'))",
            "WHEN bool_or(session.state = 'cancelled')",
            "ELSE 'completed'",
        ] {
            assert!(
                RESOURCE_STAGE2_PACKAGE_EXECUTION_MIGRATION_SQL.contains(clause),
                "package trigger aggregation changed unexpectedly: {clause}"
            );
        }
        assert!(
            STAGE2_PACKAGE_CANCEL_RECONCILE_SQL
                .contains("UPDATE yichen_resource.resource_stage2_package_runs package")
        );
        assert!(STAGE2_PACKAGE_CANCEL_RECONCILE_SQL.contains("FROM aggregate"));
        assert!(
            !STAGE2_PACKAGE_CANCEL_RECONCILE_SQL.contains("SET state = 'cancelling'"),
            "cancel must derive the parent state from child sessions"
        );
    }

    #[test]
    fn execution_claim_validation_requires_a_bounded_live_lease() {
        validate_stage2_execution_claim("owner-1", "worker-1", "token-1", 1_000, 121_000)
            .expect("bounded live claim");
        assert_eq!(
            validate_stage2_execution_claim(
                "owner-1",
                "worker-1",
                "token-1",
                1_000,
                1_000 + RESOURCE_STAGE2_EXECUTION_LEASE_MS_MAX + 1,
            )
            .expect_err("unbounded lease")
            .kind(),
            Stage2StorageErrorKind::InvalidInput
        );
    }

    #[test]
    fn stage2_temporary_probe_has_been_removed() {
        let source = include_str!("stage2_storage.rs");
        assert!(!source.contains(concat!("stage2_", "probe")));
        assert!(!source.contains(concat!(r"\yichen\", "build")));
        assert!(!source.contains(concat!("yichen-stage2-", "probe.log")));
    }

    #[test]
    fn published_source_admission_does_not_query_local_publication_receipts() {
        let gate = include_str!("stage2_storage.rs")
            .split("pub fn prepare_stage2_session_from_published_source")
            .nth(1)
            .expect("published-source admission")
            .split("pub fn create_stage2_session_from_published_source")
            .next()
            .expect("published-source admission boundary");

        assert!(gate.contains("select_stage1_published_source"));
        assert!(gate.contains("read_stage1_direct_published_roster"));
        assert!(!gate.contains("resource_index_publication_pairs"));
        assert!(!gate.contains("publication_pair"));
    }

    #[test]
    fn ordinary_numeric_ids_are_valid() {
        assert!(validate_id("1234").is_ok());
        assert!(validate_id("pipeline-2").is_ok());
    }

    #[test]
    fn status_parsers_reject_unknown_database_values() {
        assert_eq!(
            parse_session_state("obsolete")
                .expect_err("must reject")
                .kind(),
            Stage2StorageErrorKind::StorageIntegrity
        );
    }

    #[test]
    fn ready_for_review_cannot_bypass_atomic_review_transition() {
        assert!(!legal_session_transition(
            ResourceStage2SessionState::Running,
            ResourceStage2SessionState::ReadyForReview,
        ));
        assert!(legal_session_transition(
            ResourceStage2SessionState::Failed,
            ResourceStage2SessionState::Frozen,
        ));
        assert!(!legal_session_transition(
            ResourceStage2SessionState::ReadyForReview,
            ResourceStage2SessionState::Frozen,
        ));
    }

    #[test]
    fn session_cas_supports_runtime_progress_retry_and_restart_freeze() {
        for (from, to) in [
            (
                ResourceStage2SessionState::Running,
                ResourceStage2SessionState::Running,
            ),
            (
                ResourceStage2SessionState::Paused,
                ResourceStage2SessionState::Paused,
            ),
            (
                ResourceStage2SessionState::Cancelling,
                ResourceStage2SessionState::Cancelling,
            ),
            (
                ResourceStage2SessionState::Failed,
                ResourceStage2SessionState::Running,
            ),
            (
                ResourceStage2SessionState::Prepared,
                ResourceStage2SessionState::Frozen,
            ),
            (
                ResourceStage2SessionState::Running,
                ResourceStage2SessionState::Frozen,
            ),
            (
                ResourceStage2SessionState::Paused,
                ResourceStage2SessionState::Frozen,
            ),
            (
                ResourceStage2SessionState::Cancelling,
                ResourceStage2SessionState::Frozen,
            ),
            (
                ResourceStage2SessionState::Failed,
                ResourceStage2SessionState::Frozen,
            ),
        ] {
            assert!(
                legal_session_transition(from, to),
                "missing {from:?} -> {to:?}"
            );
        }
    }

    #[test]
    fn persistent_session_ids_are_canonical_positive_decimals() {
        assert_eq!(parse_persistent_stage2_session_id("1"), Some(1));
        for value in ["", "0", "01", "+1", "-1", "session-1"] {
            assert_eq!(parse_persistent_stage2_session_id(value), None);
        }
    }

    #[test]
    fn session_creation_must_match_the_locked_catalog_snapshot() {
        let (classifications, pipelines) = seed_stage2_catalogs(1).expect("seed catalogs");
        let definition = &classifications.versions[0].definitions[0];
        let schema_manifest_sha256 = "a".repeat(64);
        let resolved = resolve_stage2_pipeline_for_stage1(
            definition,
            stage1_classification_catalog_version_key(&schema_manifest_sha256)
                .expect("Stage 1 classification version key"),
            &pipelines,
        )
        .expect("resolve pipeline");
        let selector = StageNeutralPublicationPairSelector {
            owner_id: "owner-1".to_owned(),
            record_id: "record-1".to_owned(),
            publication_revision: 1,
            data_revision: 1,
            index_revision: 1,
            resource_id: 1,
            item_id: "item-1".to_owned(),
            stage_id: RESOURCE_STAGE1_PUBLICATION_STAGE_ID.to_owned(),
            schema_manifest_sha256,
        };
        let fact_context = crate::stage2::test_stage2_fact_context(&resolved);
        let prepared = prepare_stage2_session(
            "1",
            &selector.owner_id,
            selector.resource_id,
            &selector.item_id,
            ResourceStage2Stage1SourceRef {
                record_id: selector.record_id.clone(),
                publication_revision: selector.publication_revision,
                data_revision: selector.data_revision,
                index_revision: selector.index_revision,
                stage_id: selector.stage_id.clone(),
                schema_manifest_sha256: selector.schema_manifest_sha256.clone(),
            },
            fact_context.clone(),
            &resolved,
        )
        .expect("prepare session");
        let mut request = CreateStage2SessionRequest {
            source: selector,
            classification_catalog_version: prepared.classification_catalog_version,
            classification_id: prepared.classification_id,
            pipeline_id: prepared.pipeline_id,
            pipeline_version: prepared.pipeline_version,
            output_schema_manifest_sha256: prepared.output_schema_manifest_sha256,
            generation: prepared.generation,
            nodes: prepared.nodes,
            idempotency_key: "request-1".to_owned(),
            now_unix_ms: 1,
        };
        validate_session_against_locked_catalog(&request, &fact_context, &pipelines)
            .expect("matching session freeze");

        let admission = Stage2PackageAdmission {
            package_key: "entry-1".to_owned(),
            resource_id: 1,
            expected_record_revision: 3,
            idempotency_key: "package-request-1".to_owned(),
            frozen_route: LlmToolboxRoute {
                channel_id: "channel-1".to_owned(),
                model_id: "model-1".to_owned(),
                definition_fingerprint: "b".repeat(64),
            },
            items: vec![PreparedStage2SessionAdmission {
                request: request.clone(),
                stage1_fact_context: fact_context.clone(),
            }],
            now_unix_ms: 1,
        };
        let fingerprint =
            stage2_package_admission_fingerprint(&admission).expect("admission fingerprint");
        let mut changed_revision = admission.clone();
        changed_revision.expected_record_revision += 1;
        assert_ne!(
            stage2_package_admission_fingerprint(&changed_revision).expect("revision fingerprint"),
            fingerprint
        );
        let mut changed_source = admission;
        changed_source.items[0].request.source.publication_revision += 1;
        assert_ne!(
            stage2_package_admission_fingerprint(&changed_source).expect("source fingerprint"),
            fingerprint
        );

        request.generation = 3;
        validate_session_against_locked_catalog(&request, &fact_context, &pipelines)
            .expect("force generation must preserve the requested generation");

        request.pipeline_version += 1;
        assert_eq!(
            validate_session_against_locked_catalog(&request, &fact_context, &pipelines)
                .expect_err("stale session freeze")
                .kind(),
            Stage2StorageErrorKind::RevisionConflict
        );
    }

    #[test]
    fn postgres_store_implements_atomic_run_cleanup_port() {
        fn assert_store<T: Stage2RunWriteStore>() {}
        assert_store::<PostgresResourceIdentityStore>();
    }

    #[test]
    fn aggregate_replacement_preserves_published_history_and_cross_catalog_routes() {
        let (classifications, pipelines) = seed_stage2_catalogs(1).expect("seed catalogs");
        let current_classifications =
            Stage2AggregatePayload::ClassificationCatalog(classifications.clone());
        let current_pipelines = Stage2AggregatePayload::PipelineCatalog(pipelines.clone());
        assert!(
            validate_append_only_aggregate(&current_classifications, &current_classifications,)
                .is_ok()
        );
        assert!(
            validate_cross_catalog_candidate(&current_pipelines, Some(&current_classifications),)
                .is_ok()
        );

        let mut missing_history = classifications.clone();
        missing_history.versions.clear();
        assert!(
            validate_append_only_aggregate(
                &current_classifications,
                &Stage2AggregatePayload::ClassificationCatalog(missing_history),
            )
            .is_err()
        );

        let mut legacy_unknown_classification = pipelines;
        legacy_unknown_classification.bindings[0].classification_id =
            "classification.missing".to_owned();
        assert!(
            validate_cross_catalog_candidate(
                &Stage2AggregatePayload::PipelineCatalog(legacy_unknown_classification),
                Some(&current_classifications),
            )
            .is_ok()
        );

        let (_, mut invalid_first_pipeline) = seed_stage2_catalogs(1).expect("seed catalogs");
        let bound_pipeline_id = invalid_first_pipeline.bindings[0].pipeline_id.clone();
        let bound_version = invalid_first_pipeline.bindings[0].pipeline_version;
        invalid_first_pipeline
            .pipelines
            .iter_mut()
            .find(|entry| entry.pipeline_id == bound_pipeline_id)
            .and_then(|entry| {
                entry
                    .versions
                    .iter_mut()
                    .find(|version| version.version == bound_version)
            })
            .expect("bound version")
            .terminal_node_id = "missing-terminal".to_owned();
        assert!(
            validate_cross_catalog_candidate(
                &Stage2AggregatePayload::PipelineCatalog(invalid_first_pipeline),
                None,
            )
            .is_err()
        );
    }
}
