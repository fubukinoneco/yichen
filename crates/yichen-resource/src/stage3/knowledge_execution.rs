use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use postgres::{Client, Row};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LlmToolboxRoute, RESOURCE_MANAGER_INDEX_ACTIVITY_MAX_TERMINAL_BATCHES,
    RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS, RESOURCE_MANAGER_INDEX_MAX_PROGRESS_STEPS,
    ResourceIndexBatchEngineSelector, ResourceIndexExecutionRouteState,
    ResourceIndexStageExecutionMode, ResourceManagerIndexBatchActivity,
    ResourceManagerIndexBatchActivitySummary, ResourceManagerIndexBatchProgress,
    ResourceManagerIndexControlAction, ResourceManagerIndexControlDisposition,
    ResourceManagerIndexControlRequest, ResourceManagerIndexControlResult,
    ResourceManagerIndexControlSnapshot, ResourceManagerIndexControlState,
    ResourceManagerIndexFrozenRouteActivity, ResourceManagerIndexRouteSelectionKind,
    ResourceManagerIndexRunProgress, ResourceManagerIndexRunStatus,
    ResourceStage3KnowledgeBatchSelection, ResourceStage3KnowledgeBatchStartResult,
    ResourceStage3KnowledgeBatchTargetIdentity, ResourceStage3KnowledgeTargetDisposition,
    ResourceStage3SliceClassificationBindingRecord,
};

use super::knowledge_index::Stage3KnowledgePackageTarget;
use crate::PostgresResourceIdentityStore;
use crate::workbench_cancel_outbox::{
    WorkbenchCancelEnqueueRequest, WorkbenchCancelTargetKind,
    enqueue_workbench_cancel_in_transaction,
};

const DATABASE_ROUTE_PENDING_CHANNEL_ID: &str = "yichen.database.pending";
const DATABASE_ROUTE_PENDING_MODEL_ID: &str = "awaiting-default-route";
const DATABASE_ROUTE_PENDING_FINGERPRINT: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";
const DATABASE_INDEX_RETRY_BASE_DELAY_MS: u64 = 1_000;
/// Admission only reads or creates ledger rows.  It must yield quickly when a
/// schema or uniqueness lock is already owned rather than retaining a UI
/// request behind a worker or migration.
const DATABASE_INDEX_ADMISSION_TIMEOUTS_SQL: &str = "SET LOCAL statement_timeout = '3s'; \
    SET LOCAL lock_timeout = '250ms'; \
    SET LOCAL idle_in_transaction_session_timeout = '4s';";
pub const RESOURCE_DATABASE_INDEX_ADMISSION_BUSY_CODE: &str =
    "resource.database_index.admission_busy";

pub const RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_resource.stage3_knowledge_batches (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 512),
    workspace_id text NOT NULL CHECK (length(workspace_id) BETWEEN 1 AND 512),
    batch_id text NOT NULL CHECK (length(batch_id) BETWEEN 1 AND 128),
    command_id text NOT NULL CHECK (length(command_id) BETWEEN 1 AND 128),
    request_sha256 text NOT NULL CHECK (length(request_sha256) = 64),
    result_payload jsonb NOT NULL CHECK (jsonb_typeof(result_payload) = 'object'),
    reindex boolean NOT NULL,
    channel_id text NOT NULL CHECK (length(channel_id) BETWEEN 1 AND 128),
    model_id text NOT NULL CHECK (length(model_id) BETWEEN 1 AND 128),
    definition_fingerprint text NOT NULL CHECK (length(definition_fingerprint) = 64),
    status text NOT NULL CHECK (status IN ('queued','running','waiting','completed','failed','cancelled')),
    control_state text NOT NULL CHECK (control_state IN
        ('active','pause_requested','paused','cancel_requested','cancelled','committing')),
    control_revision bigint NOT NULL CHECK (control_revision > 0),
    last_feedback_code text,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    PRIMARY KEY (owner_id, batch_id),
    UNIQUE (owner_id, command_id)
);

-- Upgrade compatibility: historical development ledgers are kept readable,
-- but only newly admitted batches with a complete immutable route are claimable.
ALTER TABLE yichen_resource.stage3_knowledge_batches
    ADD COLUMN IF NOT EXISTS reindex boolean NOT NULL DEFAULT false;
ALTER TABLE yichen_resource.stage3_knowledge_batches
    ADD COLUMN IF NOT EXISTS channel_id text;
ALTER TABLE yichen_resource.stage3_knowledge_batches
    ADD COLUMN IF NOT EXISTS model_id text;
ALTER TABLE yichen_resource.stage3_knowledge_batches
    ADD COLUMN IF NOT EXISTS definition_fingerprint text;

CREATE INDEX IF NOT EXISTS stage3_knowledge_batches_owner_status
ON yichen_resource.stage3_knowledge_batches(owner_id,status,updated_at_unix_ms,batch_id);

CREATE TABLE IF NOT EXISTS yichen_resource.stage3_knowledge_package_tasks (
    owner_id text NOT NULL,
    workspace_id text NOT NULL CHECK (length(workspace_id) BETWEEN 1 AND 512),
    batch_id text NOT NULL,
    task_id text NOT NULL CHECK (length(task_id) BETWEEN 1 AND 160),
    package_ordinal integer NOT NULL CHECK (package_ordinal >= 0),
    package_key text NOT NULL CHECK (length(package_key) BETWEEN 1 AND 512),
    selection_payload jsonb NOT NULL CHECK (jsonb_typeof(selection_payload) = 'object'),
    source_fence_sha256 text NOT NULL CHECK (length(source_fence_sha256) = 64),
    generation bigint NOT NULL CHECK (generation > 0),
    state text NOT NULL CHECK (state IN ('queued','running','paused','completed','failed','cancelled')),
    worker_id text,
    runtime_session_id text,
    lease_token text,
    lease_expires_at_unix_ms bigint,
    total_target_count bigint NOT NULL CHECK (total_target_count >= 0),
    completed_target_count bigint NOT NULL CHECK (completed_target_count >= 0),
    failed_target_count bigint NOT NULL CHECK (failed_target_count >= 0),
    cancelled_target_count bigint NOT NULL CHECK (cancelled_target_count >= 0),
    error_code text,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    PRIMARY KEY (owner_id, task_id),
    UNIQUE (owner_id, batch_id, package_ordinal),
    UNIQUE (owner_id, batch_id, package_key),
    FOREIGN KEY (owner_id,batch_id)
        REFERENCES yichen_resource.stage3_knowledge_batches(owner_id,batch_id) ON DELETE CASCADE,
    CHECK ((worker_id IS NULL) = (runtime_session_id IS NULL)),
    CHECK ((worker_id IS NULL) = (lease_token IS NULL)),
    CHECK ((worker_id IS NULL) = (lease_expires_at_unix_ms IS NULL))
);

CREATE INDEX IF NOT EXISTS stage3_knowledge_package_tasks_claim
ON yichen_resource.stage3_knowledge_package_tasks(owner_id,state,lease_expires_at_unix_ms,updated_at_unix_ms);

CREATE UNIQUE INDEX IF NOT EXISTS stage3_knowledge_one_active_package_generation
ON yichen_resource.stage3_knowledge_package_tasks(owner_id,workspace_id,package_key)
WHERE state IN ('queued','running','paused');

CREATE TABLE IF NOT EXISTS yichen_resource.stage3_knowledge_targets (
    owner_id text NOT NULL,
    task_id text NOT NULL,
    target_ordinal integer NOT NULL CHECK (target_ordinal >= 0),
    source_key text NOT NULL CHECK (length(source_key) BETWEEN 1 AND 512),
    source_revision text NOT NULL CHECK (length(source_revision) BETWEEN 1 AND 512),
    identity_payload jsonb NOT NULL CHECK (jsonb_typeof(identity_payload) = 'object'),
    file_name text NOT NULL CHECK (length(file_name) BETWEEN 1 AND 1024),
    classification_id text NOT NULL CHECK (length(classification_id) BETWEEN 1 AND 512),
    indexed_at_unix_ms bigint NOT NULL CHECK (indexed_at_unix_ms > 0),
    state text NOT NULL CHECK (state IN ('queued','running','completed','failed','cancelled')),
    attempt_count integer NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    next_retry_at_unix_ms bigint CHECK (
        next_retry_at_unix_ms IS NULL OR next_retry_at_unix_ms > 0
    ),
    source_sha256 text,
    cleaned_copy_ref text,
    knowledge_version bigint,
    error_code text,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    PRIMARY KEY (owner_id,task_id,target_ordinal),
    UNIQUE (owner_id,task_id,source_key),
    FOREIGN KEY (owner_id,task_id)
        REFERENCES yichen_resource.stage3_knowledge_package_tasks(owner_id,task_id) ON DELETE CASCADE
);

-- Historical development ledgers did not freeze the user's selected database
-- slice classification. Keep their terminal audit rows readable, but never
-- resume an active task with a classification chosen at execution time.
ALTER TABLE yichen_resource.stage3_knowledge_targets
    ADD COLUMN IF NOT EXISTS classification_id text;
ALTER TABLE yichen_resource.stage3_knowledge_targets
    ADD COLUMN IF NOT EXISTS attempt_count integer NOT NULL DEFAULT 0;
ALTER TABLE yichen_resource.stage3_knowledge_targets
    ADD COLUMN IF NOT EXISTS next_retry_at_unix_ms bigint;

CREATE INDEX IF NOT EXISTS stage3_knowledge_targets_retry
ON yichen_resource.stage3_knowledge_targets(
    owner_id,state,next_retry_at_unix_ms,task_id,target_ordinal
);

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname='stage3_knowledge_target_attempt_count_valid'
          AND conrelid='yichen_resource.stage3_knowledge_targets'::regclass
    ) THEN
        ALTER TABLE yichen_resource.stage3_knowledge_targets
        ADD CONSTRAINT stage3_knowledge_target_attempt_count_valid CHECK (attempt_count >= 0);
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname='stage3_knowledge_target_next_retry_valid'
          AND conrelid='yichen_resource.stage3_knowledge_targets'::regclass
    ) THEN
        ALTER TABLE yichen_resource.stage3_knowledge_targets
        ADD CONSTRAINT stage3_knowledge_target_next_retry_valid CHECK (
            next_retry_at_unix_ms IS NULL OR next_retry_at_unix_ms > 0
        );
    END IF;
END;
$$;

WITH affected AS (
    SELECT DISTINCT owner_id,task_id
    FROM yichen_resource.stage3_knowledge_targets
    WHERE classification_id IS NULL
)
UPDATE yichen_resource.stage3_knowledge_targets x
SET state='failed',error_code='resource.database_index.slice_classification_missing',
    updated_at_unix_ms=GREATEST(x.updated_at_unix_ms,1)
FROM affected a
WHERE x.owner_id=a.owner_id AND x.task_id=a.task_id
  AND x.state IN ('queued','running');

UPDATE yichen_resource.stage3_knowledge_package_tasks t
SET state='failed',worker_id=NULL,runtime_session_id=NULL,lease_token=NULL,
    lease_expires_at_unix_ms=NULL,
    error_code='resource.database_index.slice_classification_missing',
    completed_target_count=(
        SELECT count(*) FROM yichen_resource.stage3_knowledge_targets x
        WHERE x.owner_id=t.owner_id AND x.task_id=t.task_id AND x.state='completed'
    ),
    failed_target_count=(
        SELECT count(*) FROM yichen_resource.stage3_knowledge_targets x
        WHERE x.owner_id=t.owner_id AND x.task_id=t.task_id AND x.state='failed'
    ),
    cancelled_target_count=(
        SELECT count(*) FROM yichen_resource.stage3_knowledge_targets x
        WHERE x.owner_id=t.owner_id AND x.task_id=t.task_id AND x.state='cancelled'
    ),
    updated_at_unix_ms=GREATEST(t.updated_at_unix_ms,1)
WHERE t.state IN ('queued','running','paused')
  AND EXISTS (
      SELECT 1 FROM yichen_resource.stage3_knowledge_targets x
      WHERE x.owner_id=t.owner_id AND x.task_id=t.task_id
        AND x.classification_id IS NULL
  );

UPDATE yichen_resource.stage3_knowledge_batches b
SET status='failed',control_state='cancelled',control_revision=control_revision+1,
    last_feedback_code='resource.database_index.slice_classification_missing',
    updated_at_unix_ms=GREATEST(b.updated_at_unix_ms,1)
WHERE b.status IN ('queued','running','waiting')
  AND EXISTS (
      SELECT 1 FROM yichen_resource.stage3_knowledge_package_tasks t
      WHERE t.owner_id=b.owner_id AND t.batch_id=b.batch_id
        AND t.error_code='resource.database_index.slice_classification_missing'
  );

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname='stage3_knowledge_active_target_classification_valid'
          AND conrelid='yichen_resource.stage3_knowledge_targets'::regclass
    ) THEN
        ALTER TABLE yichen_resource.stage3_knowledge_targets
        ADD CONSTRAINT stage3_knowledge_active_target_classification_valid CHECK (
            state IN ('completed','failed','cancelled')
            OR (
                classification_id IS NOT NULL
                AND length(classification_id) BETWEEN 1 AND 512
                AND classification_id !~ '[[:cntrl:]]'
            )
        );
    END IF;
END;
$$;

CREATE TABLE IF NOT EXISTS yichen_resource.stage3_knowledge_workbench_bindings (
    owner_id text NOT NULL,
    task_id text NOT NULL,
    target_ordinal integer NOT NULL,
    generation bigint NOT NULL CHECK (generation > 0),
    lane_key text NOT NULL CHECK (length(lane_key) BETWEEN 1 AND 160),
    public_run_id text NOT NULL CHECK (length(public_run_id) BETWEEN 1 AND 160),
    request_sha256 text NOT NULL CHECK (length(request_sha256) = 64),
    state text NOT NULL CHECK (state IN ('prepared','submitted','succeeded','failed','cancel_requested','cancelled')),
    final_output text,
    error_code text,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    PRIMARY KEY (owner_id,task_id,target_ordinal,generation,lane_key),
    UNIQUE (owner_id,public_run_id),
    FOREIGN KEY (owner_id,task_id,target_ordinal)
        REFERENCES yichen_resource.stage3_knowledge_targets(owner_id,task_id,target_ordinal) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS stage3_knowledge_workbench_bindings_active
ON yichen_resource.stage3_knowledge_workbench_bindings(owner_id,state,updated_at_unix_ms);

-- Early development ledgers did not freeze a route. They cannot be resumed
-- without model drift, so quarantine them and durably cancel any dispatched run.
SELECT yichen_resource.enqueue_resource_workbench_cancel(
    wb.owner_id,
    'run',
    wb.public_run_id,
    'resource.stage3.knowledge_route_missing',
    GREATEST(b.updated_at_unix_ms, 1)
)
FROM yichen_resource.stage3_knowledge_workbench_bindings wb
JOIN yichen_resource.stage3_knowledge_package_tasks t
  ON t.owner_id=wb.owner_id AND t.task_id=wb.task_id
JOIN yichen_resource.stage3_knowledge_batches b
  ON b.owner_id=t.owner_id AND b.batch_id=t.batch_id
WHERE (
      b.channel_id IS NULL OR b.channel_id !~ '^[!-~]{1,128}$'
   OR b.model_id IS NULL OR b.model_id !~ '^[!-~]{1,128}$'
   OR b.definition_fingerprint IS NULL
   OR b.definition_fingerprint !~ '^[0-9a-f]{64}$'
)
  AND b.status IN ('queued','running','waiting')
  AND wb.state IN ('prepared','submitted','cancel_requested');

UPDATE yichen_resource.stage3_knowledge_workbench_bindings wb
SET state='cancelled',error_code='resource.stage3.knowledge_route_missing',
    updated_at_unix_ms=GREATEST(wb.updated_at_unix_ms,b.updated_at_unix_ms)
FROM yichen_resource.stage3_knowledge_package_tasks t,
     yichen_resource.stage3_knowledge_batches b
WHERE t.owner_id=wb.owner_id AND t.task_id=wb.task_id
  AND b.owner_id=t.owner_id AND b.batch_id=t.batch_id
  AND (
       b.channel_id IS NULL OR b.channel_id !~ '^[!-~]{1,128}$'
    OR b.model_id IS NULL OR b.model_id !~ '^[!-~]{1,128}$'
    OR b.definition_fingerprint IS NULL
    OR b.definition_fingerprint !~ '^[0-9a-f]{64}$'
  )
  AND b.status IN ('queued','running','waiting')
  AND wb.state IN ('prepared','submitted','cancel_requested');

UPDATE yichen_resource.stage3_knowledge_targets x
SET state='failed',error_code='resource.stage3.knowledge_route_missing',
    updated_at_unix_ms=GREATEST(x.updated_at_unix_ms,b.updated_at_unix_ms)
FROM yichen_resource.stage3_knowledge_package_tasks t,
     yichen_resource.stage3_knowledge_batches b
WHERE t.owner_id=x.owner_id AND t.task_id=x.task_id
  AND b.owner_id=t.owner_id AND b.batch_id=t.batch_id
  AND (
       b.channel_id IS NULL OR b.channel_id !~ '^[!-~]{1,128}$'
    OR b.model_id IS NULL OR b.model_id !~ '^[!-~]{1,128}$'
    OR b.definition_fingerprint IS NULL
    OR b.definition_fingerprint !~ '^[0-9a-f]{64}$'
  )
  AND b.status IN ('queued','running','waiting')
  AND x.state IN ('queued','running');

UPDATE yichen_resource.stage3_knowledge_package_tasks t
SET state='failed',worker_id=NULL,runtime_session_id=NULL,lease_token=NULL,
    lease_expires_at_unix_ms=NULL,error_code='resource.stage3.knowledge_route_missing',
    completed_target_count=(
        SELECT count(*) FROM yichen_resource.stage3_knowledge_targets x
        WHERE x.owner_id=t.owner_id AND x.task_id=t.task_id AND x.state='completed'
    ),
    failed_target_count=(
        SELECT count(*) FROM yichen_resource.stage3_knowledge_targets x
        WHERE x.owner_id=t.owner_id AND x.task_id=t.task_id AND x.state='failed'
    ),
    cancelled_target_count=(
        SELECT count(*) FROM yichen_resource.stage3_knowledge_targets x
        WHERE x.owner_id=t.owner_id AND x.task_id=t.task_id AND x.state='cancelled'
    ),
    updated_at_unix_ms=GREATEST(t.updated_at_unix_ms,b.updated_at_unix_ms)
FROM yichen_resource.stage3_knowledge_batches b
WHERE b.owner_id=t.owner_id AND b.batch_id=t.batch_id
  AND (
       b.channel_id IS NULL OR b.channel_id !~ '^[!-~]{1,128}$'
    OR b.model_id IS NULL OR b.model_id !~ '^[!-~]{1,128}$'
    OR b.definition_fingerprint IS NULL
    OR b.definition_fingerprint !~ '^[0-9a-f]{64}$'
  )
  AND b.status IN ('queued','running','waiting')
  AND t.state IN ('queued','running','paused');

UPDATE yichen_resource.stage3_knowledge_batches
SET status='failed',control_state='cancelled',control_revision=control_revision+1,
    last_feedback_code='resource.stage3.knowledge_route_missing'
WHERE (
      channel_id IS NULL OR channel_id !~ '^[!-~]{1,128}$'
   OR model_id IS NULL OR model_id !~ '^[!-~]{1,128}$'
   OR definition_fingerprint IS NULL
   OR definition_fingerprint !~ '^[0-9a-f]{64}$'
)
  AND status IN ('queued','running','waiting');

-- Historical terminal rows may retain a missing route for audit reads. Any
-- active row, including a row accidentally reactivated later, must carry the
-- same exact-route shape accepted by the contract.
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname='stage3_knowledge_active_route_valid'
          AND conrelid='yichen_resource.stage3_knowledge_batches'::regclass
    ) THEN
        ALTER TABLE yichen_resource.stage3_knowledge_batches
        ADD CONSTRAINT stage3_knowledge_active_route_valid CHECK (
            status IN ('completed','failed','cancelled')
            OR (
                channel_id ~ '^[!-~]{1,128}$'
                AND model_id ~ '^[!-~]{1,128}$'
                AND definition_fingerprint ~ '^[0-9a-f]{64}$'
            )
        );
    END IF;
END;
$$;
"#;

pub const RESOURCE_STAGE3_SLICE_CLASSIFICATION_BINDING_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_resource.stage3_slice_classification_bindings (
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 512),
    entry_id text NOT NULL CHECK (length(entry_id) BETWEEN 1 AND 512),
    item_id text NOT NULL CHECK (length(item_id) BETWEEN 1 AND 512),
    classification_id text NOT NULL CHECK (length(classification_id) BETWEEN 1 AND 512),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms > 0),
    PRIMARY KEY (owner_id, entry_id, item_id)
);

CREATE INDEX IF NOT EXISTS stage3_slice_classification_bindings_entry
ON yichen_resource.stage3_slice_classification_bindings(owner_id, entry_id, item_id);
"#;

const TASK_LEASE_MILLIS: u64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3KnowledgeExecutionErrorKind {
    InvalidInput,
    Conflict,
    NotFound,
    StorageUnavailable,
    Integrity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage3KnowledgeExecutionError {
    kind: Stage3KnowledgeExecutionErrorKind,
    code: &'static str,
}

impl Stage3KnowledgeExecutionError {
    #[must_use]
    pub const fn kind(&self) -> Stage3KnowledgeExecutionErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }
}

impl fmt::Display for Stage3KnowledgeExecutionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Database-index execution error: {}", self.code)
    }
}

impl std::error::Error for Stage3KnowledgeExecutionError {}

fn execution_error(
    kind: Stage3KnowledgeExecutionErrorKind,
    code: &'static str,
) -> Stage3KnowledgeExecutionError {
    Stage3KnowledgeExecutionError { kind, code }
}

fn unavailable() -> Stage3KnowledgeExecutionError {
    execution_error(
        Stage3KnowledgeExecutionErrorKind::StorageUnavailable,
        "resource.stage3.knowledge_storage_unavailable",
    )
}

fn admission_busy() -> Stage3KnowledgeExecutionError {
    execution_error(
        Stage3KnowledgeExecutionErrorKind::Conflict,
        RESOURCE_DATABASE_INDEX_ADMISSION_BUSY_CODE,
    )
}

fn integrity() -> Stage3KnowledgeExecutionError {
    execution_error(
        Stage3KnowledgeExecutionErrorKind::Integrity,
        "resource.stage3.knowledge_execution_integrity",
    )
}

/// Acquires an admission guard without ever turning a start click into a
/// database lock wait. The guard is transaction-scoped, so a later error rolls
/// it back together with all partial admission writes.
fn acquire_stage3_knowledge_admission_lock(
    transaction: &mut postgres::Transaction<'_>,
    lock_key: &str,
) -> Result<(), Stage3KnowledgeExecutionError> {
    let acquired: bool = transaction
        .query_one(
            "SELECT pg_try_advisory_xact_lock(hashtextextended($1, 0))",
            &[&lock_key],
        )
        .map_err(admission_storage_error)?
        .get(0);
    require_stage3_knowledge_admission_lock(acquired)
}

fn require_stage3_knowledge_admission_lock(
    acquired: bool,
) -> Result<(), Stage3KnowledgeExecutionError> {
    if acquired {
        Ok(())
    } else {
        Err(admission_busy())
    }
}

fn admission_storage_error(error: postgres::Error) -> Stage3KnowledgeExecutionError {
    if error.code().is_some_and(|code| {
        code == &postgres::error::SqlState::LOCK_NOT_AVAILABLE
            || code == &postgres::error::SqlState::QUERY_CANCELED
    }) {
        admission_busy()
    } else {
        unavailable()
    }
}

fn parse_stage3_slice_classification_binding(
    row: &postgres::Row,
) -> Result<ResourceStage3SliceClassificationBindingRecord, Stage3KnowledgeExecutionError> {
    Ok(ResourceStage3SliceClassificationBindingRecord {
        owner_id: row.get("owner_id"),
        entry_id: row.get("entry_id"),
        item_id: row.get("item_id"),
        classification_id: row.get("classification_id"),
        updated_at_unix_ms: u64::try_from(row.get::<_, i64>("updated_at_unix_ms"))
            .map_err(|_| unavailable())?,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3KnowledgeAdmissionDisposition {
    Created,
    Replayed,
}

#[derive(Debug, Clone)]
pub struct Stage3KnowledgeAdmission {
    pub disposition: Stage3KnowledgeAdmissionDisposition,
    pub result: ResourceStage3KnowledgeBatchStartResult,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stage3KnowledgeTaskClaim {
    pub batch_id: String,
    pub task_id: String,
    pub package_ordinal: u32,
    pub selection: ResourceStage3KnowledgeBatchSelection,
    pub source_fence_sha256: String,
    pub resolved_route: LlmToolboxRoute,
    pub generation: u64,
    pub lease_token: String,
    pub target: Stage3KnowledgeTargetClaim,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Stage3KnowledgeTargetClaim {
    pub target_ordinal: u32,
    pub source_key: String,
    pub source_revision: String,
    pub identity: ResourceStage3KnowledgeBatchTargetIdentity,
    pub file_name: String,
    pub classification_id: String,
    pub indexed_at_unix_ms: u64,
    pub attempt_count: u32,
}

pub enum Stage3KnowledgeCancelEvidence<'a> {
    Unpublished,
    Published {
        source_sha256: &'a str,
        cleaned_copy_ref: &'a str,
        knowledge_version: u64,
    },
    PublicationUnconfirmed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3KnowledgeRetryDisposition {
    Scheduled { next_retry_at_unix_ms: u64 },
    Exhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3KnowledgeControlGate {
    Continue,
    Pause,
    Cancel,
    AuthorityLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage3KnowledgeBindingState {
    Prepared,
    Submitted,
    Succeeded,
    Failed,
    CancelRequested,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct Stage3KnowledgeWorkbenchBinding {
    pub public_run_id: String,
    pub request_sha256: String,
    pub state: Stage3KnowledgeBindingState,
    pub final_output: Option<String>,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Stage3KnowledgeActiveWorkbenchBinding {
    pub lane_key: String,
    pub public_run_id: String,
    pub state: Stage3KnowledgeBindingState,
    pub updated_at_unix_ms: u64,
}

impl PostgresResourceIdentityStore {
    pub fn list_stage3_slice_classification_bindings(
        &self,
        owner_id: &str,
    ) -> Result<Vec<ResourceStage3SliceClassificationBindingRecord>, Stage3KnowledgeExecutionError>
    {
        if owner_id.trim().is_empty() || owner_id.len() > 512 {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::InvalidInput,
                "resource.stage3.knowledge_slice_binding_invalid",
            ));
        }
        let rows = self
            .client()
            .map_err(|_| unavailable())?
            .query(
                "SELECT owner_id, entry_id, item_id, classification_id, updated_at_unix_ms
                 FROM yichen_resource.stage3_slice_classification_bindings
                 WHERE owner_id = $1
                 ORDER BY entry_id, item_id",
                &[&owner_id],
            )
            .map_err(|_| unavailable())?;
        rows.iter()
            .map(parse_stage3_slice_classification_binding)
            .collect()
    }

    /// Reads the manually selected database-slice bindings only when the
    /// shared store connection is immediately available. This is a start-gate
    /// read, so contention must be reported rather than waited out.
    pub fn list_stage3_slice_classification_bindings_for_admission(
        &self,
        owner_id: &str,
    ) -> Result<Vec<ResourceStage3SliceClassificationBindingRecord>, Stage3KnowledgeExecutionError>
    {
        if owner_id.trim().is_empty() || owner_id.len() > 512 {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::InvalidInput,
                "resource.stage3.knowledge_slice_binding_invalid",
            ));
        }
        let Some(mut client) = self.try_client().map_err(|_| unavailable())? else {
            return Err(admission_busy());
        };
        let rows = client
            .query(
                "SELECT owner_id, entry_id, item_id, classification_id, updated_at_unix_ms
                 FROM yichen_resource.stage3_slice_classification_bindings
                 WHERE owner_id = $1
                 ORDER BY entry_id, item_id",
                &[&owner_id],
            )
            .map_err(|_| unavailable())?;
        rows.iter()
            .map(parse_stage3_slice_classification_binding)
            .collect()
    }

    pub fn set_stage3_slice_classification_binding(
        &self,
        owner_id: &str,
        entry_id: &str,
        item_id: &str,
        classification_id: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<Vec<ResourceStage3SliceClassificationBindingRecord>, Stage3KnowledgeExecutionError>
    {
        for value in [owner_id, entry_id, item_id] {
            if value.trim().is_empty() || value.len() > 512 {
                return Err(execution_error(
                    Stage3KnowledgeExecutionErrorKind::InvalidInput,
                    "resource.stage3.knowledge_slice_binding_invalid",
                ));
            }
        }
        if let Some(classification_id) = classification_id {
            if classification_id.trim().is_empty() || classification_id.len() > 512 {
                return Err(execution_error(
                    Stage3KnowledgeExecutionErrorKind::InvalidInput,
                    "resource.stage3.knowledge_slice_binding_invalid",
                ));
            }
        }
        if now_unix_ms == 0 {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::InvalidInput,
                "resource.stage3.knowledge_slice_binding_invalid",
            ));
        }
        let mut client = self.client().map_err(|_| unavailable())?;
        if let Some(classification_id) = classification_id {
            client
                .execute(
                    "INSERT INTO yichen_resource.stage3_slice_classification_bindings(
                        owner_id, entry_id, item_id, classification_id, updated_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, $5)
                     ON CONFLICT (owner_id, entry_id, item_id) DO UPDATE
                     SET classification_id = EXCLUDED.classification_id,
                         updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                    &[
                        &owner_id,
                        &entry_id,
                        &item_id,
                        &classification_id,
                        &(now_unix_ms as i64),
                    ],
                )
                .map_err(admission_storage_error)?;
        } else {
            client
                .execute(
                    "DELETE FROM yichen_resource.stage3_slice_classification_bindings
                     WHERE owner_id = $1 AND entry_id = $2 AND item_id = $3",
                    &[&owner_id, &entry_id, &item_id],
                )
                .map_err(|_| unavailable())?;
        }
        drop(client);
        self.list_stage3_slice_classification_bindings(owner_id)
    }

    pub fn load_stage3_knowledge_admission(
        &self,
        owner_id: &str,
        command_id: &str,
        request_sha256: &str,
    ) -> Result<Option<Stage3KnowledgeAdmission>, Stage3KnowledgeExecutionError> {
        let Some(mut client) = self.try_client().map_err(|_| unavailable())? else {
            return Err(admission_busy());
        };
        let row = client
            .query_opt(
                "SELECT request_sha256,result_payload
                 FROM yichen_resource.stage3_knowledge_batches
                 WHERE owner_id=$1 AND command_id=$2",
                &[&owner_id, &command_id],
            )
            .map_err(|_| unavailable())?;
        let Some(row) = row else {
            return Ok(None);
        };
        if row.get::<_, String>("request_sha256") != request_sha256 {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::Conflict,
                "resource.stage3.knowledge_command_conflict",
            ));
        }
        let result: ResourceStage3KnowledgeBatchStartResult =
            serde_json::from_value(row.get("result_payload")).map_err(|_| integrity())?;
        result.validate().map_err(|_| integrity())?;
        Ok(Some(Stage3KnowledgeAdmission {
            disposition: Stage3KnowledgeAdmissionDisposition::Replayed,
            result,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn admit_stage3_knowledge_batch(
        &self,
        owner_id: &str,
        workspace_id: &str,
        command_id: &str,
        request_sha256: &str,
        result: &ResourceStage3KnowledgeBatchStartResult,
        frozen_classifications: &BTreeMap<(String, String), String>,
        now_unix_ms: u64,
    ) -> Result<Stage3KnowledgeAdmission, Stage3KnowledgeExecutionError> {
        result.validate().map_err(|_| {
            execution_error(
                Stage3KnowledgeExecutionErrorKind::InvalidInput,
                "resource.stage3.knowledge_result_invalid",
            )
        })?;
        let now = positive_db(now_unix_ms)?;
        let payload = serde_json::to_value(result).map_err(|_| integrity())?;
        let Some(mut client) = self.try_client().map_err(|_| unavailable())? else {
            return Err(admission_busy());
        };
        let mut transaction = client.transaction().map_err(|_| unavailable())?;
        transaction
            .batch_execute(DATABASE_INDEX_ADMISSION_TIMEOUTS_SQL)
            .map_err(admission_storage_error)?;
        let command_lock_key = format!("stage3-command:{owner_id}:{command_id}");
        acquire_stage3_knowledge_admission_lock(&mut transaction, &command_lock_key)?;
        if let Some(row) = transaction
            .query_opt(
                "SELECT request_sha256,result_payload
                 FROM yichen_resource.stage3_knowledge_batches
                 WHERE owner_id=$1 AND command_id=$2 FOR UPDATE NOWAIT",
                &[&owner_id, &command_id],
            )
            .map_err(admission_storage_error)?
        {
            if row.get::<_, String>("request_sha256") != request_sha256 {
                return Err(execution_error(
                    Stage3KnowledgeExecutionErrorKind::Conflict,
                    "resource.stage3.knowledge_command_conflict",
                ));
            }
            let result: ResourceStage3KnowledgeBatchStartResult =
                serde_json::from_value(row.get("result_payload")).map_err(|_| integrity())?;
            result.validate().map_err(|_| integrity())?;
            transaction.commit().map_err(admission_storage_error)?;
            return Ok(Stage3KnowledgeAdmission {
                disposition: Stage3KnowledgeAdmissionDisposition::Replayed,
                result,
            });
        }

        let mut package_keys = result
            .packages
            .iter()
            .filter(|package| package.queued_count > 0)
            .map(|package| package_key(&package.selection))
            .collect::<Vec<_>>();
        package_keys.sort_unstable();
        if package_keys.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::InvalidInput,
                "resource.stage3.knowledge_duplicate_package",
            ));
        }
        for package_key in &package_keys {
            let package_lock_key =
                format!("stage3-package:{owner_id}:{workspace_id}:{package_key}");
            acquire_stage3_knowledge_admission_lock(&mut transaction, &package_lock_key)?;
            if transaction
                .query_opt(
                    "SELECT 1
                     FROM yichen_resource.stage3_knowledge_package_tasks
                     WHERE owner_id=$1 AND workspace_id=$2 AND package_key=$3
                       AND state IN ('queued','running','paused')
                     LIMIT 1",
                    &[&owner_id, &workspace_id, &package_key],
                )
                .map_err(admission_storage_error)?
                .is_some()
            {
                return Err(execution_error(
                    Stage3KnowledgeExecutionErrorKind::Conflict,
                    "resource.stage3.knowledge_package_active",
                ));
            }
        }

        let active_tasks = result
            .packages
            .iter()
            .filter(|package| package.queued_count > 0)
            .count();
        let status = if active_tasks == 0 {
            "completed"
        } else {
            "queued"
        };
        transaction
            .execute(
                "INSERT INTO yichen_resource.stage3_knowledge_batches
                 (owner_id,workspace_id,batch_id,command_id,request_sha256,result_payload,reindex,
                  channel_id,model_id,definition_fingerprint,status,control_state,control_revision,
                  created_at_unix_ms,updated_at_unix_ms)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,'active',1,$12,$12)",
                &[
                    &owner_id,
                    &workspace_id,
                    &result.batch_id,
                    &command_id,
                    &request_sha256,
                    &payload,
                    &result.reindex,
                    &DATABASE_ROUTE_PENDING_CHANNEL_ID,
                    &DATABASE_ROUTE_PENDING_MODEL_ID,
                    &DATABASE_ROUTE_PENDING_FINGERPRINT,
                    &status,
                    &now,
                ],
            )
            .map_err(admission_storage_error)?;

        let mut consumed_classifications = BTreeSet::new();
        for (package_ordinal, package) in result.packages.iter().enumerate() {
            let ordinal = i32::try_from(package_ordinal).map_err(|_| integrity())?;
            let task_id = format!("stage3-knowledge:{}:{ordinal}", result.batch_id);
            let package_key = package_key(&package.selection);
            let selection = serde_json::to_value(&package.selection).map_err(|_| integrity())?;
            let source_fence = package_source_fence(package)?;
            let total = positive_or_zero_db(package.queued_count)?;
            let state = if package.queued_count == 0 {
                "completed"
            } else {
                "queued"
            };
            transaction
                .execute(
                    "INSERT INTO yichen_resource.stage3_knowledge_package_tasks
                     (owner_id,workspace_id,batch_id,task_id,package_ordinal,package_key,selection_payload,
                      source_fence_sha256,generation,state,total_target_count,
                      completed_target_count,failed_target_count,cancelled_target_count,
                      created_at_unix_ms,updated_at_unix_ms)
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,1,$9,$10,0,0,0,$11,$11)",
                    &[
                        &owner_id,
                        &workspace_id,
                        &result.batch_id,
                        &task_id,
                        &ordinal,
                        &package_key,
                        &selection,
                        &source_fence,
                        &state,
                        &total,
                        &now,
                    ],
                )
                .map_err(admission_storage_error)?;
            let mut target_ordinal = 0_i32;
            for target in package.targets.iter().filter(|target| {
                target.disposition == ResourceStage3KnowledgeTargetDisposition::Queued
            }) {
                let ResourceStage3KnowledgeBatchSelection::Local { entry_id, .. } =
                    &package.selection
                else {
                    return Err(execution_error(
                        Stage3KnowledgeExecutionErrorKind::InvalidInput,
                        "resource.database_index.unsupported_item",
                    ));
                };
                let ResourceStage3KnowledgeBatchTargetIdentity::Local {
                    item_id: Some(item_id),
                } = &target.identity
                else {
                    return Err(execution_error(
                        Stage3KnowledgeExecutionErrorKind::InvalidInput,
                        "resource.database_index.items_missing",
                    ));
                };
                let classification_key = (entry_id.clone(), item_id.clone());
                let classification_id = frozen_classifications
                    .get(&classification_key)
                    .filter(|value| {
                        !value.trim().is_empty()
                            && value.len() <= 512
                            && !value.chars().any(char::is_control)
                    })
                    .ok_or_else(|| {
                        execution_error(
                            Stage3KnowledgeExecutionErrorKind::InvalidInput,
                            "resource.database_index.slice_classification_missing",
                        )
                    })?;
                consumed_classifications.insert(classification_key);
                let identity = serde_json::to_value(&target.identity).map_err(|_| integrity())?;
                transaction
                    .execute(
                        "INSERT INTO yichen_resource.stage3_knowledge_targets
                         (owner_id,task_id,target_ordinal,source_key,source_revision,identity_payload,
                          file_name,classification_id,indexed_at_unix_ms,state,
                          created_at_unix_ms,updated_at_unix_ms)
                         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,'queued',$9,$9)",
                        &[
                            &owner_id,
                            &task_id,
                            &target_ordinal,
                            &target.source_key,
                            &target.source_revision,
                            &identity,
                            &target.file_name,
                            &classification_id,
                            &now,
                        ],
                    )
                    .map_err(admission_storage_error)?;
                target_ordinal = target_ordinal.checked_add(1).ok_or_else(integrity)?;
            }
            if i64::from(target_ordinal) != total {
                return Err(integrity());
            }
        }
        if consumed_classifications.len() != frozen_classifications.len() {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::InvalidInput,
                "resource.database_index.slice_classification_invalid",
            ));
        }
        transaction.commit().map_err(admission_storage_error)?;
        Ok(Stage3KnowledgeAdmission {
            disposition: Stage3KnowledgeAdmissionDisposition::Created,
            result: result.clone(),
        })
    }

    /// Freezes the current default Workbench route after admission. Route
    /// discovery is deliberately an execution concern, not part of the fast
    /// credential gate used by the start command.
    pub fn bind_pending_stage3_knowledge_routes(
        &self,
        owner_id: &str,
        workspace_id: &str,
        resolved_route: &LlmToolboxRoute,
        now_unix_ms: u64,
    ) -> Result<u64, Stage3KnowledgeExecutionError> {
        if resolved_route.validate().is_err() {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::InvalidInput,
                "resource.database_index.route_invalid",
            ));
        }
        let now = positive_db(now_unix_ms)?;
        self.client()
            .map_err(|_| unavailable())?
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_batches
                 SET channel_id=$3,model_id=$4,definition_fingerprint=$5,
                     updated_at_unix_ms=GREATEST(updated_at_unix_ms,$6)
                 WHERE owner_id=$1 AND workspace_id=$2
                   AND status IN ('queued','waiting')
                   AND control_state='active'
                   AND channel_id=$7 AND model_id=$8 AND definition_fingerprint=$9",
                &[
                    &owner_id,
                    &workspace_id,
                    &resolved_route.channel_id,
                    &resolved_route.model_id,
                    &resolved_route.definition_fingerprint,
                    &now,
                    &DATABASE_ROUTE_PENDING_CHANNEL_ID,
                    &DATABASE_ROUTE_PENDING_MODEL_ID,
                    &DATABASE_ROUTE_PENDING_FINGERPRINT,
                ],
            )
            .map_err(|_| unavailable())
    }

    pub fn has_pending_stage3_knowledge_route(
        &self,
        owner_id: &str,
        workspace_id: &str,
    ) -> Result<bool, Stage3KnowledgeExecutionError> {
        self.client()
            .map_err(|_| unavailable())?
            .query_opt(
                "SELECT 1 FROM yichen_resource.stage3_knowledge_batches
                 WHERE owner_id=$1 AND workspace_id=$2
                   AND status IN ('queued','waiting')
                   AND control_state='active'
                   AND channel_id=$3 AND model_id=$4 AND definition_fingerprint=$5
                 LIMIT 1",
                &[
                    &owner_id,
                    &workspace_id,
                    &DATABASE_ROUTE_PENDING_CHANNEL_ID,
                    &DATABASE_ROUTE_PENDING_MODEL_ID,
                    &DATABASE_ROUTE_PENDING_FINGERPRINT,
                ],
            )
            .map(|row| row.is_some())
            .map_err(|_| unavailable())
    }

    /// Terminates only not-yet-claimed batches whose deferred route cannot be
    /// resolved. This keeps runtime/provider failure out of the button gate
    /// while ensuring the durable task never waits forever without feedback.
    pub fn fail_pending_stage3_knowledge_routes(
        &self,
        owner_id: &str,
        workspace_id: &str,
        error_code: &str,
        now_unix_ms: u64,
    ) -> Result<u64, Stage3KnowledgeExecutionError> {
        let now = positive_db(now_unix_ms)?;
        let mut client = self.client().map_err(|_| unavailable())?;
        let mut transaction = client.transaction().map_err(|_| unavailable())?;
        transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_targets x
                 SET state='failed',error_code=$6,updated_at_unix_ms=$7
                 FROM yichen_resource.stage3_knowledge_package_tasks t,
                      yichen_resource.stage3_knowledge_batches b
                 WHERE t.owner_id=x.owner_id AND t.task_id=x.task_id
                   AND b.owner_id=t.owner_id AND b.batch_id=t.batch_id
                   AND b.owner_id=$1 AND b.workspace_id=$2
                   AND b.status IN ('queued','waiting') AND b.control_state='active'
                   AND b.channel_id=$3 AND b.model_id=$4 AND b.definition_fingerprint=$5
                   AND x.state='queued'",
                &[
                    &owner_id,
                    &workspace_id,
                    &DATABASE_ROUTE_PENDING_CHANNEL_ID,
                    &DATABASE_ROUTE_PENDING_MODEL_ID,
                    &DATABASE_ROUTE_PENDING_FINGERPRINT,
                    &error_code,
                    &now,
                ],
            )
            .map_err(|_| unavailable())?;
        transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_package_tasks t
                 SET state='failed',failed_target_count=total_target_count,
                     error_code=$6,updated_at_unix_ms=$7
                 FROM yichen_resource.stage3_knowledge_batches b
                 WHERE b.owner_id=t.owner_id AND b.batch_id=t.batch_id
                   AND b.owner_id=$1 AND b.workspace_id=$2
                   AND b.status IN ('queued','waiting') AND b.control_state='active'
                   AND b.channel_id=$3 AND b.model_id=$4 AND b.definition_fingerprint=$5
                   AND t.state='queued'",
                &[
                    &owner_id,
                    &workspace_id,
                    &DATABASE_ROUTE_PENDING_CHANNEL_ID,
                    &DATABASE_ROUTE_PENDING_MODEL_ID,
                    &DATABASE_ROUTE_PENDING_FINGERPRINT,
                    &error_code,
                    &now,
                ],
            )
            .map_err(|_| unavailable())?;
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_batches
                 SET status='failed',last_feedback_code=$6,
                     updated_at_unix_ms=$7
                 WHERE owner_id=$1 AND workspace_id=$2
                   AND status IN ('queued','waiting') AND control_state='active'
                   AND channel_id=$3 AND model_id=$4 AND definition_fingerprint=$5",
                &[
                    &owner_id,
                    &workspace_id,
                    &DATABASE_ROUTE_PENDING_CHANNEL_ID,
                    &DATABASE_ROUTE_PENDING_MODEL_ID,
                    &DATABASE_ROUTE_PENDING_FINGERPRINT,
                    &error_code,
                    &now,
                ],
            )
            .map_err(|_| unavailable())?;
        transaction.commit().map_err(|_| unavailable())?;
        Ok(changed)
    }

    pub fn claim_stage3_knowledge_task(
        &self,
        owner_id: &str,
        workspace_id: &str,
        worker_id: &str,
        runtime_session_id: &str,
        lease_token: &str,
        now_unix_ms: u64,
    ) -> Result<Option<Stage3KnowledgeTaskClaim>, Stage3KnowledgeExecutionError> {
        self.claim_stage3_knowledge_task_scoped(
            owner_id, workspace_id, worker_id, runtime_session_id, lease_token, now_unix_ms, false,
        )
    }

    pub fn claim_cancelling_stage3_knowledge_task(
        &self,
        owner_id: &str,
        workspace_id: &str,
        worker_id: &str,
        runtime_session_id: &str,
        lease_token: &str,
        now_unix_ms: u64,
    ) -> Result<Option<Stage3KnowledgeTaskClaim>, Stage3KnowledgeExecutionError> {
        self.claim_stage3_knowledge_task_scoped(
            owner_id, workspace_id, worker_id, runtime_session_id, lease_token, now_unix_ms, true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn claim_stage3_knowledge_task_scoped(
        &self,
        owner_id: &str,
        workspace_id: &str,
        worker_id: &str,
        runtime_session_id: &str,
        lease_token: &str,
        now_unix_ms: u64,
        cancellation_only: bool,
    ) -> Result<Option<Stage3KnowledgeTaskClaim>, Stage3KnowledgeExecutionError> {
        let now = positive_db(now_unix_ms)?;
        let lease_expires = positive_db(now_unix_ms.saturating_add(TASK_LEASE_MILLIS))?;
        let mut client = self.client().map_err(|_| unavailable())?;
        let mut transaction = client.transaction().map_err(|_| unavailable())?;
        let row = transaction
            .query_opt(
                "SELECT t.task_id,t.batch_id,t.package_ordinal,t.selection_payload,
                        t.source_fence_sha256,t.generation,b.control_state,
                        b.channel_id,b.model_id,b.definition_fingerprint
                 FROM yichen_resource.stage3_knowledge_package_tasks t
                 JOIN yichen_resource.stage3_knowledge_batches b
                   ON b.owner_id=t.owner_id AND b.batch_id=t.batch_id
                 WHERE t.owner_id=$1 AND b.workspace_id=$2
                   AND (
                        (NOT $8 AND b.control_state='active' AND t.state IN ('queued','running')
                        AND EXISTS (
                            SELECT 1
                            FROM yichen_resource.stage3_knowledge_targets x
                            WHERE x.owner_id=t.owner_id AND x.task_id=t.task_id
                              AND x.state IN ('queued','running')
                              AND (
                                  x.state='running'
                                  OR (
                                      x.attempt_count < $7
                                      AND (x.next_retry_at_unix_ms IS NULL
                                           OR x.next_retry_at_unix_ms <= $3)
                                  )
                              )
                        ))
                       OR (b.control_state='cancel_requested' AND t.state IN ('queued','running','paused')
                           AND EXISTS (
                               SELECT 1
                               FROM yichen_resource.stage3_knowledge_targets x
                               WHERE x.owner_id=t.owner_id AND x.task_id=t.task_id
                                 AND x.state IN ('queued','running')
                                 AND (x.next_retry_at_unix_ms IS NULL
                                      OR x.next_retry_at_unix_ms <= $3)
                           ))
                   )
                   AND b.channel_id IS NOT NULL AND b.model_id IS NOT NULL
                   AND b.definition_fingerprint IS NOT NULL
                   AND NOT (b.channel_id=$4 AND b.model_id=$5 AND b.definition_fingerprint=$6)
                   AND (t.lease_expires_at_unix_ms IS NULL OR t.lease_expires_at_unix_ms < $3)
                 ORDER BY t.created_at_unix_ms,t.package_ordinal
                 FOR UPDATE OF t SKIP LOCKED LIMIT 1",
                &[
                    &owner_id,
                    &workspace_id,
                    &now,
                    &DATABASE_ROUTE_PENDING_CHANNEL_ID,
                    &DATABASE_ROUTE_PENDING_MODEL_ID,
                    &DATABASE_ROUTE_PENDING_FINGERPRINT,
                    &(RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS as i32),
                    &cancellation_only,
                ],
            )
            .map_err(|_| unavailable())?;
        let Some(row) = row else {
            transaction.commit().map_err(|_| unavailable())?;
            return Ok(None);
        };
        let task_id: String = row.get("task_id");
        let generation: i64 = row.get("generation");
        let control_state: String = row.get("control_state");
        let target = transaction
            .query_opt(
                "SELECT target_ordinal,source_key,source_revision,identity_payload,file_name,
                        classification_id,indexed_at_unix_ms,attempt_count
                 FROM yichen_resource.stage3_knowledge_targets
                 WHERE owner_id=$1 AND task_id=$2 AND state IN ('queued','running')
                   AND (
                       ($3='cancel_requested'
                        AND (next_retry_at_unix_ms IS NULL OR next_retry_at_unix_ms <= $4))
                       OR ($3<>'cancel_requested' AND (
                           state='running'
                           OR (
                               attempt_count < $5
                               AND (next_retry_at_unix_ms IS NULL OR next_retry_at_unix_ms <= $4)
                           )
                       ))
                   )
                 ORDER BY CASE WHEN $3='cancel_requested' AND attempt_count > 0 THEN 0 ELSE 1 END,
                          target_ordinal FOR UPDATE SKIP LOCKED LIMIT 1",
                &[
                    &owner_id,
                    &task_id,
                    &control_state,
                    &now,
                    &(RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS as i32),
                ],
            )
            .map_err(|_| unavailable())?
            .ok_or_else(integrity)?;
        transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_package_tasks
                 SET state='running',worker_id=$3,runtime_session_id=$4,lease_token=$5,
                     lease_expires_at_unix_ms=$6,updated_at_unix_ms=$7
                 WHERE owner_id=$1 AND task_id=$2",
                &[
                    &owner_id,
                    &task_id,
                    &worker_id,
                    &runtime_session_id,
                    &lease_token,
                    &lease_expires,
                    &now,
                ],
            )
            .map_err(|_| unavailable())?;
        let target_ordinal: i32 = target.get("target_ordinal");
        let attempt_count = if control_state == "cancel_requested" {
            // Cancellation retries use the same durable target attempt/deadline
            // ledger as ordinary retries. Clearing the deadline here makes the
            // next failure schedule a fresh, visible backoff.
            let attempt_row = transaction
                .query_one(
                    "UPDATE yichen_resource.stage3_knowledge_targets
                     SET state='running',next_retry_at_unix_ms=NULL,updated_at_unix_ms=$4
                     WHERE owner_id=$1 AND task_id=$2 AND target_ordinal=$3
                     RETURNING attempt_count",
                    &[&owner_id, &task_id, &target_ordinal, &now],
                )
                .map_err(|_| unavailable())?;
            nonnegative_u32(attempt_row.get("attempt_count"))?
        } else {
            let attempt_row = transaction
                .query_one(
                    "UPDATE yichen_resource.stage3_knowledge_targets
                     SET state='running',
                         attempt_count=attempt_count+CASE WHEN state='queued' THEN 1 ELSE 0 END,
                         next_retry_at_unix_ms=NULL,updated_at_unix_ms=$4
                     WHERE owner_id=$1 AND task_id=$2 AND target_ordinal=$3
                     RETURNING attempt_count",
                    &[&owner_id, &task_id, &target_ordinal, &now],
                )
                .map_err(|_| unavailable())?;
            nonnegative_u32(attempt_row.get("attempt_count"))?
        };
        transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_batches
                 SET status='running',updated_at_unix_ms=$3
                 WHERE owner_id=$1 AND batch_id=$2 AND status IN ('queued','waiting','running')",
                &[&owner_id, &row.get::<_, String>("batch_id"), &now],
            )
            .map_err(|_| unavailable())?;
        let resolved_route = LlmToolboxRoute {
            channel_id: row.get("channel_id"),
            model_id: row.get("model_id"),
            definition_fingerprint: row.get("definition_fingerprint"),
        };
        if resolved_route.validate().is_err() {
            return Err(integrity());
        }
        let claim = Stage3KnowledgeTaskClaim {
            batch_id: row.get("batch_id"),
            task_id,
            package_ordinal: nonnegative_u32(row.get("package_ordinal"))?,
            selection: serde_json::from_value(row.get("selection_payload"))
                .map_err(|_| integrity())?,
            source_fence_sha256: row.get("source_fence_sha256"),
            resolved_route,
            generation: positive_u64(generation)?,
            lease_token: lease_token.to_owned(),
            target: Stage3KnowledgeTargetClaim {
                target_ordinal: nonnegative_u32(target_ordinal)?,
                source_key: target.get("source_key"),
                source_revision: target.get("source_revision"),
                identity: serde_json::from_value(target.get("identity_payload"))
                    .map_err(|_| integrity())?,
                file_name: target.get("file_name"),
                classification_id: target.get("classification_id"),
                indexed_at_unix_ms: positive_u64(target.get("indexed_at_unix_ms"))?,
                attempt_count,
            },
        };
        transaction.commit().map_err(|_| unavailable())?;
        Ok(Some(claim))
    }

    pub fn stage3_knowledge_control_gate(
        &self,
        owner_id: &str,
        claim: &Stage3KnowledgeTaskClaim,
        now_unix_ms: u64,
    ) -> Result<Stage3KnowledgeControlGate, Stage3KnowledgeExecutionError> {
        let now = positive_db(now_unix_ms)?;
        let lease_expires = positive_db(now_unix_ms.saturating_add(TASK_LEASE_MILLIS))?;
        // Lease/control heartbeats use the dedicated PostgreSQL connection so
        // a long catalog/material operation on the main store client cannot
        // delay cancellation observation or let the worker lease expire.
        let row = self
            .heartbeat_client()
            .map_err(|_| unavailable())?
            .query_opt(
                "UPDATE yichen_resource.stage3_knowledge_package_tasks t
                 SET lease_expires_at_unix_ms=$6,updated_at_unix_ms=$5
                 FROM yichen_resource.stage3_knowledge_batches b
                 WHERE t.owner_id=$1 AND t.task_id=$2 AND t.generation=$3 AND t.lease_token=$4
                   AND t.state='running'
                   AND b.owner_id=t.owner_id AND b.batch_id=t.batch_id
                 RETURNING b.control_state",
                &[
                    &owner_id,
                    &claim.task_id,
                    &positive_db(claim.generation)?,
                    &claim.lease_token,
                    &now,
                    &lease_expires,
                ],
            )
            .map_err(|_| unavailable())?;
        let Some(row) = row else {
            return Ok(Stage3KnowledgeControlGate::AuthorityLost);
        };
        Ok(match row.get::<_, String>("control_state").as_str() {
            "active" | "committing" => Stage3KnowledgeControlGate::Continue,
            "pause_requested" | "paused" => Stage3KnowledgeControlGate::Pause,
            "cancel_requested" | "cancelled" => Stage3KnowledgeControlGate::Cancel,
            _ => return Err(integrity()),
        })
    }

    pub fn release_stage3_knowledge_claim_for_pause(
        &self,
        owner_id: &str,
        claim: &Stage3KnowledgeTaskClaim,
        now_unix_ms: u64,
    ) -> Result<(), Stage3KnowledgeExecutionError> {
        self.release_claim(owner_id, claim, "paused", now_unix_ms)?;
        self.reconcile_stage3_knowledge_batch(owner_id, &claim.batch_id, now_unix_ms)
    }

    pub fn release_stage3_knowledge_claim_for_retry(
        &self,
        owner_id: &str,
        claim: &Stage3KnowledgeTaskClaim,
        error_code: &str,
        now_unix_ms: u64,
    ) -> Result<Stage3KnowledgeRetryDisposition, Stage3KnowledgeExecutionError> {
        if claim.target.attempt_count >= RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS {
            self.fail_stage3_knowledge_target(owner_id, claim, error_code, now_unix_ms)?;
            return Ok(Stage3KnowledgeRetryDisposition::Exhausted);
        }
        let next_retry_at_unix_ms =
            database_index_next_retry_at_unix_ms(now_unix_ms, claim.target.attempt_count)?;
        let now = positive_db(now_unix_ms)?;
        let next_retry = positive_db(next_retry_at_unix_ms)?;
        let ordinal = i32::try_from(claim.target.target_ordinal).map_err(|_| integrity())?;
        let mut client = self.client().map_err(|_| unavailable())?;
        let mut transaction = client.transaction().map_err(|_| unavailable())?;
        assert_claim_authority(&mut transaction, owner_id, claim)?;
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_targets
                 SET state='queued',error_code=$4,next_retry_at_unix_ms=$5,
                     updated_at_unix_ms=$6
                 WHERE owner_id=$1 AND task_id=$2 AND target_ordinal=$3 AND state='running'",
                &[
                    &owner_id,
                    &claim.task_id,
                    &ordinal,
                    &error_code,
                    &next_retry,
                    &now,
                ],
            )
            .map_err(|_| unavailable())?;
        if changed != 1 {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::Conflict,
                "resource.stage3.knowledge_target_authority_lost",
            ));
        }
        transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_package_tasks
                 SET state='queued',worker_id=NULL,runtime_session_id=NULL,lease_token=NULL,
                     lease_expires_at_unix_ms=NULL,error_code=$3,updated_at_unix_ms=$4
                 WHERE owner_id=$1 AND task_id=$2",
                &[&owner_id, &claim.task_id, &error_code, &now],
            )
            .map_err(|_| unavailable())?;
        transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_batches
                 SET status='waiting',last_feedback_code=$3,updated_at_unix_ms=$4
                 WHERE owner_id=$1 AND batch_id=$2",
                &[&owner_id, &claim.batch_id, &error_code, &now],
            )
            .map_err(|_| unavailable())?;
        transaction.commit().map_err(|_| unavailable())?;
        Ok(Stage3KnowledgeRetryDisposition::Scheduled {
            next_retry_at_unix_ms,
        })
    }

    /// Repairs the narrow terminal projection gap left when a target/task
    /// commit succeeded but the following batch reconciliation did not. A
    /// scheduler calls this only after no task was claimable; the bounded scan
    /// therefore converges durable state without another execution attempt.
    pub fn reconcile_terminal_stage3_knowledge_batches(
        &self,
        owner_id: &str,
        workspace_id: &str,
        now_unix_ms: u64,
    ) -> Result<u64, Stage3KnowledgeExecutionError> {
        self.reconcile_terminal_stage3_knowledge_batches_scoped(owner_id, workspace_id, now_unix_ms, false)
    }

    pub fn reconcile_terminal_stage3_knowledge_cancellations(
        &self,
        owner_id: &str,
        workspace_id: &str,
        now_unix_ms: u64,
    ) -> Result<u64, Stage3KnowledgeExecutionError> {
        self.reconcile_terminal_stage3_knowledge_batches_scoped(owner_id, workspace_id, now_unix_ms, true)
    }

    fn reconcile_terminal_stage3_knowledge_batches_scoped(
        &self,
        owner_id: &str,
        workspace_id: &str,
        now_unix_ms: u64,
        cancellation_only: bool,
    ) -> Result<u64, Stage3KnowledgeExecutionError> {
        let now = positive_db(now_unix_ms)?;
        let mut client = self.client().map_err(|_| unavailable())?;
        let rows = client
            .query(
                "SELECT b.batch_id
                 FROM yichen_resource.stage3_knowledge_batches b
                 WHERE b.owner_id=$1 AND b.workspace_id=$2
                   AND b.status IN ('queued','running','waiting')
                   AND (NOT $3 OR b.control_state='cancel_requested')
                   AND NOT EXISTS (
                       SELECT 1
                       FROM yichen_resource.stage3_knowledge_package_tasks t
                       WHERE t.owner_id=b.owner_id AND t.batch_id=b.batch_id
                         AND t.state IN ('queued','running','paused')
                   )
                 ORDER BY b.created_at_unix_ms,b.batch_id
                 LIMIT 32",
                 &[&owner_id, &workspace_id, &cancellation_only],
            )
            .map_err(|_| unavailable())?;
        let reconciled = u64::try_from(rows.len()).map_err(|_| integrity())?;
        for row in rows {
            let batch_id: String = row.get("batch_id");
            reconcile_stage3_knowledge_batch_with_client(
                &mut client,
                owner_id,
                &batch_id,
                now as u64,
            )?;
        }
        Ok(reconciled)
    }

    /// Returns the earliest durable retry wake for an otherwise claimable
    /// database target. A pump uses this only after a claim returned `None`,
    /// so delayed work survives process restarts without busy re-execution.
    pub fn next_stage3_knowledge_retry_at_unix_ms(
        &self,
        owner_id: &str,
        workspace_id: &str,
        now_unix_ms: u64,
    ) -> Result<Option<u64>, Stage3KnowledgeExecutionError> {
        let now = positive_db(now_unix_ms)?;
        self.client()
            .map_err(|_| unavailable())?
            .query_one(
                "SELECT min(x.next_retry_at_unix_ms) AS next_retry_at_unix_ms
                 FROM yichen_resource.stage3_knowledge_targets x
                 JOIN yichen_resource.stage3_knowledge_package_tasks t
                   ON t.owner_id=x.owner_id AND t.task_id=x.task_id
                 JOIN yichen_resource.stage3_knowledge_batches b
                   ON b.owner_id=t.owner_id AND b.batch_id=t.batch_id
                 WHERE x.owner_id=$1 AND b.workspace_id=$2
                   AND (
                       (b.control_state='active' AND b.status IN ('queued','running','waiting'))
                       OR (b.control_state='cancel_requested' AND t.state IN ('queued','running','paused'))
                   )
                   AND t.state IN ('queued','running','paused') AND x.state='queued'
                   AND (b.control_state='cancel_requested' OR x.attempt_count < $4)
                   AND x.next_retry_at_unix_ms > $3
                   AND NOT (b.channel_id=$5 AND b.model_id=$6
                            AND b.definition_fingerprint=$7)",
                &[
                    &owner_id,
                    &workspace_id,
                    &now,
                    &(RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS as i32),
                    &DATABASE_ROUTE_PENDING_CHANNEL_ID,
                    &DATABASE_ROUTE_PENDING_MODEL_ID,
                    &DATABASE_ROUTE_PENDING_FINGERPRINT,
                ],
            )
            .map_err(|_| unavailable())?
            .get::<_, Option<i64>>("next_retry_at_unix_ms")
            .map(positive_u64)
            .transpose()
    }

    pub fn release_stage3_knowledge_claim_for_cancel_retry(
        &self,
        owner_id: &str,
        claim: &Stage3KnowledgeTaskClaim,
        error_code: &str,
        now_unix_ms: u64,
    ) -> Result<(), Stage3KnowledgeExecutionError> {
        // A bounded local publication read can fail without proving that there
        // was no effect. Exhaustion is recorded as unconfirmed, not cancelled.
        if claim.target.attempt_count.saturating_add(1) >= RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS {
            return self.cancel_stage3_knowledge_claim(
                owner_id,
                claim,
                Stage3KnowledgeCancelEvidence::PublicationUnconfirmed,
                now_unix_ms,
            );
        }

        let next_retry_at_unix_ms =
            database_index_next_retry_at_unix_ms(now_unix_ms, claim.target.attempt_count.max(1))?;
        let now = positive_db(now_unix_ms)?;
        let next_retry = positive_db(next_retry_at_unix_ms)?;
        let ordinal = i32::try_from(claim.target.target_ordinal).map_err(|_| integrity())?;
        let mut client = self.client().map_err(|_| unavailable())?;
        let mut transaction = client.transaction().map_err(|_| unavailable())?;
        assert_claim_authority(&mut transaction, owner_id, claim)?;
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_targets
                 SET state='queued',attempt_count=attempt_count+1,error_code=$4,
                     next_retry_at_unix_ms=$5,updated_at_unix_ms=$6
                 WHERE owner_id=$1 AND task_id=$2 AND target_ordinal=$3 AND state='running'",
                &[
                    &owner_id,
                    &claim.task_id,
                    &ordinal,
                    &error_code,
                    &next_retry,
                    &now,
                ],
            )
            .map_err(|_| unavailable())?;
        if changed != 1 {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::Conflict,
                "resource.stage3.knowledge_target_authority_lost",
            ));
        }
        transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_package_tasks
                 SET worker_id=NULL,runtime_session_id=NULL,lease_token=NULL,
                     lease_expires_at_unix_ms=NULL,error_code=$3,updated_at_unix_ms=$4
                 WHERE owner_id=$1 AND task_id=$2 AND state='running'",
                &[&owner_id, &claim.task_id, &error_code, &now],
            )
            .map_err(|_| unavailable())?;
        transaction.commit().map_err(|_| unavailable())
    }

    pub fn cancel_stage3_knowledge_claim(
        &self,
        owner_id: &str,
        claim: &Stage3KnowledgeTaskClaim,
        evidence: Stage3KnowledgeCancelEvidence<'_>,
        now_unix_ms: u64,
    ) -> Result<(), Stage3KnowledgeExecutionError> {
        let now = positive_db(now_unix_ms)?;
        let ordinal = i32::try_from(claim.target.target_ordinal).map_err(|_| integrity())?;
        let (state, source_sha256, cleaned_copy_ref, version, error_code) = match evidence {
            Stage3KnowledgeCancelEvidence::Unpublished => (
                "cancelled", None, None, None, Some("resource.stage3.knowledge_cancelled"),
            ),
            Stage3KnowledgeCancelEvidence::Published { source_sha256, cleaned_copy_ref, knowledge_version } => (
                "completed", Some(source_sha256), Some(cleaned_copy_ref),
                Some(positive_db(knowledge_version)?), None,
            ),
            Stage3KnowledgeCancelEvidence::PublicationUnconfirmed => (
                "failed", None, None, None, Some("resource.stage3.knowledge_publication_unconfirmed"),
            ),
        };
        let mut client = self.client().map_err(|_| unavailable())?;
        let mut transaction = client.transaction().map_err(|_| unavailable())?;
        assert_claim_authority(&mut transaction, owner_id, claim)?;
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_targets
                 SET state=$4,source_sha256=$5,cleaned_copy_ref=$6,knowledge_version=$7,
                     error_code=$8,next_retry_at_unix_ms=NULL,updated_at_unix_ms=$9
                 WHERE owner_id=$1 AND task_id=$2 AND target_ordinal=$3 AND state='running'",
                &[&owner_id, &claim.task_id, &ordinal, &state, &source_sha256,
                  &cleaned_copy_ref, &version, &error_code, &now],
            )
            .map_err(|_| unavailable())?;
        if changed != 1 {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::Conflict,
                "resource.stage3.knowledge_target_authority_lost",
            ));
        }
        // Untouched siblings cannot have published. Keep every attempted sibling
        // claimable for its own read-only reconciliation, including retries.
        transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_targets
                 SET state='cancelled',error_code='resource.stage3.knowledge_cancelled',
                     next_retry_at_unix_ms=NULL,updated_at_unix_ms=$3
                 WHERE owner_id=$1 AND task_id=$2 AND state='queued' AND attempt_count=0",
                &[&owner_id, &claim.task_id, &now],
            )
            .map_err(|_| unavailable())?;
        transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_workbench_bindings
                 SET state='cancelled',error_code='resource.stage3.knowledge_cancelled',
                     updated_at_unix_ms=$3
                 WHERE owner_id=$1 AND task_id=$2
                   AND state IN ('prepared','submitted','cancel_requested')",
                &[&owner_id, &claim.task_id, &now],
            )
            .map_err(|_| unavailable())?;
        let counts = transaction
            .query_one(
                "SELECT
                    count(*) FILTER (WHERE state IN ('queued','running')) AS pending,
                    count(*) FILTER (WHERE state='completed') AS completed,
                    count(*) FILTER (WHERE state='failed') AS failed,
                    count(*) FILTER (WHERE state='cancelled') AS cancelled
                 FROM yichen_resource.stage3_knowledge_targets
                 WHERE owner_id=$1 AND task_id=$2",
                &[&owner_id, &claim.task_id],
            )
            .map_err(|_| unavailable())?;
        let pending: i64 = counts.get("pending");
        let completed: i64 = counts.get("completed");
        let failed: i64 = counts.get("failed");
        let cancelled: i64 = counts.get("cancelled");
        let next_state = if pending > 0 {
            "running"
        } else if cancelled > 0 {
            "cancelled"
        } else if failed > 0 {
            "failed"
        } else {
            "completed"
        };
        transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_package_tasks
                 SET state=$7,completed_target_count=$3,failed_target_count=$4,
                     cancelled_target_count=$5,
                     worker_id=NULL,runtime_session_id=NULL,lease_token=NULL,
                     lease_expires_at_unix_ms=NULL,error_code=$8,
                     updated_at_unix_ms=$6
                 WHERE owner_id=$1 AND task_id=$2",
                &[
                    &owner_id,
                    &claim.task_id,
                    &completed,
                    &failed,
                    &cancelled,
                    &now,
                    &next_state,
                    &error_code.or((cancelled > 0).then_some("resource.stage3.knowledge_cancelled")),
                ],
            )
            .map_err(|_| unavailable())?;
        transaction.commit().map_err(|_| unavailable())?;
        // `reconcile_stage3_knowledge_batch` acquires the same non-reentrant
        // store mutex. Release the committed connection guard first so a
        // terminal cancellation cannot deadlock the worker and every reader.
        drop(client);
        self.reconcile_stage3_knowledge_batch(owner_id, &claim.batch_id, now_unix_ms)
    }

    pub fn complete_stage3_knowledge_target(
        &self,
        owner_id: &str,
        claim: &Stage3KnowledgeTaskClaim,
        source_sha256: &str,
        cleaned_copy_ref: &str,
        knowledge_version: u64,
        now_unix_ms: u64,
    ) -> Result<(), Stage3KnowledgeExecutionError> {
        self.finish_target(
            owner_id,
            claim,
            "completed",
            Some(source_sha256),
            Some(cleaned_copy_ref),
            Some(knowledge_version),
            None,
            now_unix_ms,
        )
    }

    pub fn fail_stage3_knowledge_target(
        &self,
        owner_id: &str,
        claim: &Stage3KnowledgeTaskClaim,
        error_code: &str,
        now_unix_ms: u64,
    ) -> Result<(), Stage3KnowledgeExecutionError> {
        self.finish_target(
            owner_id,
            claim,
            "failed",
            None,
            None,
            None,
            Some(error_code),
            now_unix_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_target(
        &self,
        owner_id: &str,
        claim: &Stage3KnowledgeTaskClaim,
        terminal_state: &str,
        source_sha256: Option<&str>,
        cleaned_copy_ref: Option<&str>,
        knowledge_version: Option<u64>,
        error_code: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<(), Stage3KnowledgeExecutionError> {
        let now = positive_db(now_unix_ms)?;
        let version = knowledge_version.map(positive_db).transpose()?;
        let ordinal = i32::try_from(claim.target.target_ordinal).map_err(|_| integrity())?;
        let mut client = self.client().map_err(|_| unavailable())?;
        let mut transaction = client.transaction().map_err(|_| unavailable())?;
        assert_claim_authority(&mut transaction, owner_id, claim)?;
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_targets
                 SET state=$4,source_sha256=$5,cleaned_copy_ref=$6,knowledge_version=$7,
                     error_code=$8,updated_at_unix_ms=$9
                 WHERE owner_id=$1 AND task_id=$2 AND target_ordinal=$3 AND state='running'",
                &[
                    &owner_id,
                    &claim.task_id,
                    &ordinal,
                    &terminal_state,
                    &source_sha256,
                    &cleaned_copy_ref,
                    &version,
                    &error_code,
                    &now,
                ],
            )
            .map_err(|_| unavailable())?;
        if changed != 1 {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::Conflict,
                "resource.stage3.knowledge_target_authority_lost",
            ));
        }
        let counts = transaction
            .query_one(
                "SELECT
                    count(*) FILTER (WHERE state='queued') AS queued,
                    count(*) FILTER (WHERE state='running') AS running,
                    count(*) FILTER (WHERE state='completed') AS completed,
                    count(*) FILTER (WHERE state='failed') AS failed,
                    count(*) FILTER (WHERE state='cancelled') AS cancelled
                 FROM yichen_resource.stage3_knowledge_targets
                 WHERE owner_id=$1 AND task_id=$2",
                &[&owner_id, &claim.task_id],
            )
            .map_err(|_| unavailable())?;
        let queued: i64 = counts.get("queued");
        let running: i64 = counts.get("running");
        let completed: i64 = counts.get("completed");
        let failed: i64 = counts.get("failed");
        let cancelled: i64 = counts.get("cancelled");
        let next_state = if queued + running > 0 {
            "queued"
        } else if failed > 0 {
            "failed"
        } else if cancelled > 0 {
            "cancelled"
        } else {
            "completed"
        };
        transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_package_tasks
                 SET state=$3,completed_target_count=$4,failed_target_count=$5,
                     cancelled_target_count=$6,worker_id=NULL,runtime_session_id=NULL,
                     lease_token=NULL,lease_expires_at_unix_ms=NULL,error_code=$7,
                     updated_at_unix_ms=$8
                 WHERE owner_id=$1 AND task_id=$2",
                &[
                    &owner_id,
                    &claim.task_id,
                    &next_state,
                    &completed,
                    &failed,
                    &cancelled,
                    &error_code,
                    &now,
                ],
            )
            .map_err(|_| unavailable())?;
        transaction.commit().map_err(|_| unavailable())?;
        // Reconciliation uses a fresh transaction through `self.client()`.
        // Keeping this guard alive would self-deadlock the Stage 3 pump.
        drop(client);
        self.reconcile_stage3_knowledge_batch(owner_id, &claim.batch_id, now_unix_ms)
    }

    pub fn ensure_stage3_knowledge_binding(
        &self,
        owner_id: &str,
        claim: &Stage3KnowledgeTaskClaim,
        lane_key: &str,
        public_run_id: &str,
        request_sha256: &str,
        now_unix_ms: u64,
    ) -> Result<Stage3KnowledgeWorkbenchBinding, Stage3KnowledgeExecutionError> {
        let now = positive_db(now_unix_ms)?;
        let ordinal = i32::try_from(claim.target.target_ordinal).map_err(|_| integrity())?;
        let generation = positive_db(claim.generation)?;
        let mut client = self.client().map_err(|_| unavailable())?;
        let mut transaction = client.transaction().map_err(|_| unavailable())?;
        // Control owns the batch row before it touches bindings/tasks. Keep the
        // worker on the same batch -> task -> binding lock order so a cancel
        // and a late binding creation are serialized rather than crossing.
        let batch_control =
            lock_stage3_knowledge_batch_control(&mut transaction, owner_id, &claim.batch_id)?;
        let cancellation_won = matches!(
            batch_control,
            ResourceManagerIndexControlState::CancelRequested
                | ResourceManagerIndexControlState::Cancelled
        );
        if cancellation_won {
            // A local claim may already have been terminalized by the owner
            // pump. Its immutable batch/generation identity is still enough
            // to persist the exact-run cancellation tombstone.
            assert_claim_identity(&mut transaction, owner_id, claim)?;
        } else {
            assert_claim_authority(&mut transaction, owner_id, claim)?;
        }
        let initial_state = if cancellation_won {
            binding_state_token(Stage3KnowledgeBindingState::CancelRequested)
        } else {
            binding_state_token(Stage3KnowledgeBindingState::Prepared)
        };
        transaction
            .execute(
                "INSERT INTO yichen_resource.stage3_knowledge_workbench_bindings
                 (owner_id,task_id,target_ordinal,generation,lane_key,public_run_id,
                  request_sha256,state,created_at_unix_ms,updated_at_unix_ms)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$9)
                 ON CONFLICT (owner_id,task_id,target_ordinal,generation,lane_key) DO NOTHING",
                &[
                    &owner_id,
                    &claim.task_id,
                    &ordinal,
                    &generation,
                    &lane_key,
                    &public_run_id,
                    &request_sha256,
                    &initial_state,
                    &now,
                ],
            )
            .map_err(|_| unavailable())?;
        let row = transaction
            .query_one(
                "SELECT public_run_id,request_sha256,state,final_output,error_code
                 FROM yichen_resource.stage3_knowledge_workbench_bindings
                 WHERE owner_id=$1 AND task_id=$2 AND target_ordinal=$3
                   AND generation=$4 AND lane_key=$5 FOR UPDATE",
                &[&owner_id, &claim.task_id, &ordinal, &generation, &lane_key],
            )
            .map_err(|_| unavailable())?;
        if row.get::<_, String>("request_sha256") != request_sha256 {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::Conflict,
                "resource.stage3.knowledge_binding_conflict",
            ));
        }
        let mut binding = parse_binding(&row)?;
        if cancellation_won {
            enqueue_workbench_cancel_in_transaction(
                &mut transaction,
                &WorkbenchCancelEnqueueRequest {
                    owner_id: owner_id.to_owned(),
                    target_kind: WorkbenchCancelTargetKind::Run,
                    target_id: binding.public_run_id.clone(),
                    reason_code: "resource.stage3.knowledge_cancelled".to_owned(),
                    now_unix_ms,
                },
            )
            .map_err(|_| unavailable())?;
            if matches!(
                binding.state,
                Stage3KnowledgeBindingState::Prepared
                    | Stage3KnowledgeBindingState::Submitted
                    | Stage3KnowledgeBindingState::CancelRequested
            ) {
                let row = transaction
                    .query_one(
                        "UPDATE yichen_resource.stage3_knowledge_workbench_bindings
                         SET state='cancel_requested',
                             error_code='resource.stage3.knowledge_cancelled',
                             updated_at_unix_ms=$6
                         WHERE owner_id=$1 AND task_id=$2 AND target_ordinal=$3
                           AND generation=$4 AND lane_key=$5
                         RETURNING public_run_id,request_sha256,state,final_output,error_code",
                        &[
                            &owner_id,
                            &claim.task_id,
                            &ordinal,
                            &generation,
                            &lane_key,
                            &now,
                        ],
                    )
                    .map_err(|_| unavailable())?;
                binding = parse_binding(&row)?;
            }
        }
        transaction.commit().map_err(|_| unavailable())?;
        Ok(binding)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn transition_stage3_knowledge_binding(
        &self,
        owner_id: &str,
        claim: &Stage3KnowledgeTaskClaim,
        lane_key: &str,
        from: &[Stage3KnowledgeBindingState],
        to: Stage3KnowledgeBindingState,
        final_output: Option<&str>,
        error_code: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<Stage3KnowledgeWorkbenchBinding, Stage3KnowledgeExecutionError> {
        let now = positive_db(now_unix_ms)?;
        let ordinal = i32::try_from(claim.target.target_ordinal).map_err(|_| integrity())?;
        let generation = positive_db(claim.generation)?;
        let from = from
            .iter()
            .map(|state| binding_state_token(*state))
            .collect::<Vec<_>>();
        let mut client = self.client().map_err(|_| unavailable())?;
        let mut transaction = client.transaction().map_err(|_| unavailable())?;
        let batch_control =
            lock_stage3_knowledge_batch_control(&mut transaction, owner_id, &claim.batch_id)?;
        let cancellation_won = matches!(
            batch_control,
            ResourceManagerIndexControlState::CancelRequested
                | ResourceManagerIndexControlState::Cancelled
        );
        if cancellation_won {
            assert_claim_identity(&mut transaction, owner_id, claim)?;
        } else {
            assert_claim_authority(&mut transaction, owner_id, claim)?;
        }
        if cancellation_won && to != Stage3KnowledgeBindingState::Cancelled {
            let row = transaction
                .query_opt(
                    "UPDATE yichen_resource.stage3_knowledge_workbench_bindings
                     SET state='cancel_requested',
                         error_code='resource.stage3.knowledge_cancelled',
                         updated_at_unix_ms=$6
                     WHERE owner_id=$1 AND task_id=$2 AND target_ordinal=$3
                       AND generation=$4 AND lane_key=$5
                       AND state IN ('prepared','submitted','cancel_requested')
                     RETURNING public_run_id,request_sha256,state,final_output,error_code",
                    &[
                        &owner_id,
                        &claim.task_id,
                        &ordinal,
                        &generation,
                        &lane_key,
                        &now,
                    ],
                )
                .map_err(|_| unavailable())?
                .ok_or_else(|| {
                    execution_error(
                        Stage3KnowledgeExecutionErrorKind::Conflict,
                        "resource.stage3.knowledge_binding_authority_lost",
                    )
                })?;
            let binding = parse_binding(&row)?;
            enqueue_workbench_cancel_in_transaction(
                &mut transaction,
                &WorkbenchCancelEnqueueRequest {
                    owner_id: owner_id.to_owned(),
                    target_kind: WorkbenchCancelTargetKind::Run,
                    target_id: binding.public_run_id.clone(),
                    reason_code: "resource.stage3.knowledge_cancelled".to_owned(),
                    now_unix_ms,
                },
            )
            .map_err(|_| unavailable())?;
            transaction.commit().map_err(|_| unavailable())?;
            return Ok(binding);
        }
        let changed = transaction
            .query_opt(
                "UPDATE yichen_resource.stage3_knowledge_workbench_bindings
                 SET state=$6,final_output=$7,error_code=$8,updated_at_unix_ms=$9
                 WHERE owner_id=$1 AND task_id=$2 AND target_ordinal=$3
                   AND generation=$4 AND lane_key=$5 AND state=ANY($10)
                 RETURNING public_run_id,request_sha256,state,final_output,error_code",
                &[
                    &owner_id,
                    &claim.task_id,
                    &ordinal,
                    &generation,
                    &lane_key,
                    &binding_state_token(to),
                    &final_output,
                    &error_code,
                    &now,
                    &from,
                ],
            )
            .map_err(|_| unavailable())?;
        let binding = changed
            .as_ref()
            .map(parse_binding)
            .transpose()?
            .ok_or_else(|| {
                execution_error(
                    Stage3KnowledgeExecutionErrorKind::Conflict,
                    "resource.stage3.knowledge_binding_authority_lost",
                )
            })?;
        transaction.commit().map_err(|_| unavailable())?;
        Ok(binding)
    }

    pub fn active_stage3_knowledge_claim_bindings(
        &self,
        owner_id: &str,
        claim: &Stage3KnowledgeTaskClaim,
    ) -> Result<Vec<Stage3KnowledgeActiveWorkbenchBinding>, Stage3KnowledgeExecutionError> {
        let target_ordinal = i32::try_from(claim.target.target_ordinal).map_err(|_| integrity())?;
        self.client()
            .map_err(|_| unavailable())?
            .query(
                "SELECT wb.lane_key,wb.public_run_id,wb.state,wb.updated_at_unix_ms
                 FROM yichen_resource.stage3_knowledge_workbench_bindings wb
                 WHERE wb.owner_id=$1 AND wb.task_id=$2 AND wb.target_ordinal=$3
                   AND wb.generation=$4
                   AND wb.state IN ('prepared','submitted','cancel_requested')
                 ORDER BY wb.lane_key",
                &[
                    &owner_id,
                    &claim.task_id,
                    &target_ordinal,
                    &positive_db(claim.generation)?,
                ],
            )
            .map_err(|_| unavailable())?
            .into_iter()
            .map(|row| {
                Ok(Stage3KnowledgeActiveWorkbenchBinding {
                    lane_key: row.get("lane_key"),
                    public_run_id: row.get("public_run_id"),
                    state: parse_binding_state(&row.get::<_, String>("state"))?,
                    updated_at_unix_ms: positive_u64(row.get("updated_at_unix_ms"))?,
                })
            })
            .collect()
    }

    pub fn stage3_knowledge_batch_exists(
        &self,
        owner_id: &str,
        batch_id: &str,
    ) -> Result<bool, Stage3KnowledgeExecutionError> {
        self.client()
            .map_err(|_| unavailable())?
            .query_opt(
                "SELECT 1 FROM yichen_resource.stage3_knowledge_batches
                 WHERE owner_id=$1 AND batch_id=$2",
                &[&owner_id, &batch_id],
            )
            .map(|row| row.is_some())
            .map_err(|_| unavailable())
    }

    pub fn stage3_knowledge_batch_workspace_id(
        &self,
        owner_id: &str,
        batch_id: &str,
    ) -> Result<String, Stage3KnowledgeExecutionError> {
        self.client()
            .map_err(|_| unavailable())?
            .query_opt(
                "SELECT workspace_id FROM yichen_resource.stage3_knowledge_batches
                 WHERE owner_id=$1 AND batch_id=$2",
                &[&owner_id, &batch_id],
            )
            .map_err(|_| unavailable())?
            .map(|row| row.get("workspace_id"))
            .ok_or_else(|| {
                execution_error(
                    Stage3KnowledgeExecutionErrorKind::NotFound,
                    "resource.stage3.knowledge_batch_not_found",
                )
            })
    }

    /// Resolves a database-index batch without waiting behind the shared
    /// worker connection. This is the unified control router's admission read:
    /// `None` means the batch belongs to an earlier index stage, while a busy
    /// client or PostgreSQL lock is surfaced as the retryable admission code.
    pub fn try_stage3_knowledge_batch_workspace_id(
        &self,
        owner_id: &str,
        batch_id: &str,
    ) -> Result<Option<String>, Stage3KnowledgeExecutionError> {
        let Some(mut client) = self.try_client().map_err(|_| unavailable())? else {
            return Err(admission_busy());
        };
        let mut transaction = client.transaction().map_err(admission_storage_error)?;
        transaction
            .batch_execute(DATABASE_INDEX_ADMISSION_TIMEOUTS_SQL)
            .map_err(admission_storage_error)?;
        let workspace_id = transaction
            .query_opt(
                "SELECT workspace_id FROM yichen_resource.stage3_knowledge_batches
                 WHERE owner_id=$1 AND batch_id=$2",
                &[&owner_id, &batch_id],
            )
            .map_err(admission_storage_error)?
            .map(|row| row.get("workspace_id"));
        transaction.commit().map_err(admission_storage_error)?;
        Ok(workspace_id)
    }

    /// Reads the durable reindex intent of one knowledge batch. Used by the
    /// pump to decide whether an existing cleaned copy may be reused.
    pub fn stage3_knowledge_batch_reindex(
        &self,
        owner_id: &str,
        batch_id: &str,
    ) -> Result<bool, Stage3KnowledgeExecutionError> {
        self.client()
            .map_err(|_| unavailable())?
            .query_opt(
                "SELECT reindex FROM yichen_resource.stage3_knowledge_batches
                 WHERE owner_id=$1 AND batch_id=$2",
                &[&owner_id, &batch_id],
            )
            .map_err(|_| unavailable())?
            .map(|row| row.get("reindex"))
            .ok_or_else(|| {
                execution_error(
                    Stage3KnowledgeExecutionErrorKind::NotFound,
                    "resource.stage3.knowledge_batch_not_found",
                )
            })
    }

    /// Loads the durable Stage 3 ledger through the shared Resource Manager
    /// activity contract. Active batches are never truncated; only terminal
    /// history is bounded. Package rows are projected as runs in deterministic
    /// package-key order and deliberately omit Stage 1 pipeline metadata.
    pub fn load_stage3_knowledge_activities(
        &self,
        owner_id: &str,
        terminal_limit: u32,
    ) -> Result<Vec<ResourceManagerIndexBatchActivity>, Stage3KnowledgeExecutionError> {
        if terminal_limit == 0
            || terminal_limit > RESOURCE_MANAGER_INDEX_ACTIVITY_MAX_TERMINAL_BATCHES
        {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::InvalidInput,
                "resource.stage3.knowledge_activity_limit_invalid",
            ));
        }
        let terminal_limit = i64::from(terminal_limit);
        let Some(mut client) = self.try_client().map_err(|_| unavailable())? else {
            return Err(admission_busy());
        };
        let mut transaction = client.transaction().map_err(admission_storage_error)?;
        transaction
            .batch_execute(DATABASE_INDEX_ADMISSION_TIMEOUTS_SQL)
            .map_err(admission_storage_error)?;
        let rows = transaction
            .query(
                "WITH active_batches AS (
                     SELECT owner_id,batch_id,status,control_state,control_revision,
                            last_feedback_code,channel_id,model_id,definition_fingerprint,
                            created_at_unix_ms,updated_at_unix_ms
                     FROM yichen_resource.stage3_knowledge_batches
                     WHERE owner_id=$1 AND status NOT IN ('completed','failed','cancelled')
                 ), recent_terminal_batches AS (
                     SELECT owner_id,batch_id,status,control_state,control_revision,
                            last_feedback_code,channel_id,model_id,definition_fingerprint,
                            created_at_unix_ms,updated_at_unix_ms
                     FROM yichen_resource.stage3_knowledge_batches
                     WHERE owner_id=$1 AND status IN ('completed','failed','cancelled')
                     ORDER BY updated_at_unix_ms DESC,batch_id DESC
                     LIMIT $2
                 ), selected_batches AS (
                     SELECT * FROM active_batches
                     UNION ALL
                     SELECT * FROM recent_terminal_batches
                 )
                 SELECT b.batch_id,b.status AS batch_status,b.control_state,b.control_revision,
                        b.last_feedback_code AS batch_feedback_code,b.channel_id,b.model_id,
                        b.definition_fingerprint,b.created_at_unix_ms AS batch_created_at_unix_ms,
                        b.updated_at_unix_ms AS batch_updated_at_unix_ms,
                        t.task_id,t.package_key,t.state AS task_state,t.generation,
                        t.total_target_count,t.completed_target_count,t.failed_target_count,
                        t.cancelled_target_count,t.error_code AS task_error_code,
                        t.updated_at_unix_ms AS task_updated_at_unix_ms,
                        retry.attempt_count AS task_attempt_count,
                        retry.next_retry_at_unix_ms AS task_next_retry_at_unix_ms
                 FROM selected_batches b
                 JOIN yichen_resource.stage3_knowledge_package_tasks t
                   ON t.owner_id=b.owner_id AND t.batch_id=b.batch_id
                 JOIN LATERAL (
                     SELECT COALESCE(
                                max(x.attempt_count) FILTER (
                                    WHERE x.state IN ('queued','running')
                                ),
                                max(x.attempt_count),
                                0
                            )::bigint AS attempt_count,
                            min(x.next_retry_at_unix_ms) FILTER (
                                WHERE x.state='queued'
                                  AND x.next_retry_at_unix_ms >= t.updated_at_unix_ms
                            ) AS next_retry_at_unix_ms
                     FROM yichen_resource.stage3_knowledge_targets x
                     WHERE x.owner_id=t.owner_id AND x.task_id=t.task_id
                 ) retry ON true
                 ORDER BY b.created_at_unix_ms DESC,b.batch_id DESC,t.package_key",
                &[&owner_id, &terminal_limit],
            )
            .map_err(admission_storage_error)?;
        transaction.commit().map_err(admission_storage_error)?;

        let mut activities = Vec::new();
        let mut current: Option<Stage3KnowledgeActivityAccumulator> = None;
        for row in rows {
            let batch_id: String = row.get("batch_id");
            if current
                .as_ref()
                .is_some_and(|activity| activity.batch_id != batch_id)
            {
                activities.push(
                    current
                        .take()
                        .expect("checked Stage 3 activity accumulator")
                        .finish()?,
                );
            }
            if current.is_none() {
                current = Some(Stage3KnowledgeActivityAccumulator::from_row(&row)?);
            }
            current
                .as_mut()
                .expect("initialized Stage 3 activity accumulator")
                .push_run(&row)?;
        }
        if let Some(activity) = current {
            activities.push(activity.finish()?);
        }
        Ok(activities)
    }

    pub fn apply_stage3_knowledge_control(
        &self,
        owner_id: &str,
        request: &ResourceManagerIndexControlRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceManagerIndexControlResult, Stage3KnowledgeExecutionError> {
        self.apply_stage3_knowledge_control_scoped(owner_id, request, now_unix_ms, false)
    }

    pub fn apply_stage3_knowledge_cleanup_control(
        &self,
        owner_id: &str,
        request: &ResourceManagerIndexControlRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceManagerIndexControlResult, Stage3KnowledgeExecutionError> {
        self.apply_stage3_knowledge_control_scoped(owner_id, request, now_unix_ms, true)
    }

    fn apply_stage3_knowledge_control_scoped(
        &self,
        owner_id: &str,
        request: &ResourceManagerIndexControlRequest,
        now_unix_ms: u64,
        cancellation_only: bool,
    ) -> Result<ResourceManagerIndexControlResult, Stage3KnowledgeExecutionError> {
        let now = positive_db(now_unix_ms)?;
        let Some(mut client) = self.try_client().map_err(|_| unavailable())? else {
            return Err(admission_busy());
        };
        let mut transaction = client.transaction().map_err(admission_storage_error)?;
        transaction
            .batch_execute(DATABASE_INDEX_ADMISSION_TIMEOUTS_SQL)
            .map_err(admission_storage_error)?;
        let row = transaction
            .query_opt(
                "SELECT control_state,control_revision,status
                 FROM yichen_resource.stage3_knowledge_batches
                 WHERE owner_id=$1 AND batch_id=$2 FOR UPDATE NOWAIT",
                &[&owner_id, &request.batch_id],
            )
            .map_err(admission_storage_error)?
            .ok_or_else(|| {
                execution_error(
                    Stage3KnowledgeExecutionErrorKind::NotFound,
                    "resource.stage3.knowledge_batch_not_found",
                )
            })?;
        let revision: i64 = row.get("control_revision");
        if positive_u64(revision)? != request.expected_control_revision {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::Conflict,
                "resource.index_control_revision_conflict",
            ));
        }
        if cancellation_only && request.action != ResourceManagerIndexControlAction::Cancel {
            return Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::Conflict,
                "resource.stage3_temporarily_disabled",
            ));
        }
        let current = parse_control_state(&row.get::<_, String>("control_state"))?;
        let terminal = matches!(
            row.get::<_, String>("status").as_str(),
            "completed" | "failed" | "cancelled"
        );
        if terminal {
            transaction.commit().map_err(admission_storage_error)?;
            let progress = stage3_knowledge_batch_progress_with_client(
                &mut client,
                owner_id,
                &request.batch_id,
            )?;
            return Ok(ResourceManagerIndexControlResult {
                disposition: ResourceManagerIndexControlDisposition::AlreadyApplied,
                control: progress.control.clone(),
                progress,
            });
        }
        let (next, disposition, feedback) = control_transition(current, request.action, false);
        let next_revision = revision.checked_add(1).ok_or_else(integrity)?;
        if request.action == ResourceManagerIndexControlAction::Cancel
            && next == ResourceManagerIndexControlState::CancelRequested
        {
            let active_bindings = transaction
                .query(
                    "SELECT wb.public_run_id
                     FROM yichen_resource.stage3_knowledge_workbench_bindings wb
                     JOIN yichen_resource.stage3_knowledge_package_tasks t
                       ON t.owner_id=wb.owner_id AND t.task_id=wb.task_id
                     WHERE wb.owner_id=$1 AND t.batch_id=$2
                       AND wb.state IN ('prepared','submitted','cancel_requested')
                     ORDER BY wb.public_run_id",
                    &[&owner_id, &request.batch_id],
                )
                .map_err(admission_storage_error)?;
            for binding in active_bindings {
                enqueue_workbench_cancel_in_transaction(
                    &mut transaction,
                    &WorkbenchCancelEnqueueRequest {
                        owner_id: owner_id.to_owned(),
                        target_kind: WorkbenchCancelTargetKind::Run,
                        target_id: binding.get("public_run_id"),
                        reason_code: "resource.stage3.knowledge_cancelled".to_owned(),
                        now_unix_ms,
                    },
                )
                .map_err(|_| unavailable())?;
            }
            transaction
                .execute(
                    "UPDATE yichen_resource.stage3_knowledge_workbench_bindings wb
                     SET state='cancel_requested',error_code='resource.stage3.knowledge_cancelled',
                         updated_at_unix_ms=$3
                     FROM yichen_resource.stage3_knowledge_package_tasks t
                     WHERE wb.owner_id=$1 AND t.batch_id=$2 AND t.owner_id=wb.owner_id
                       AND t.task_id=wb.task_id AND wb.state IN ('prepared','submitted')",
                    &[&owner_id, &request.batch_id, &now],
                )
                .map_err(admission_storage_error)?;
            transaction
                .execute(
                    "UPDATE yichen_resource.stage3_knowledge_package_tasks t
                     SET state='running',worker_id=NULL,runtime_session_id=NULL,lease_token=NULL,
                         lease_expires_at_unix_ms=NULL,
                         error_code='resource.stage3.knowledge_cancelled',updated_at_unix_ms=$3
                     WHERE t.owner_id=$1 AND t.batch_id=$2 AND t.state IN ('queued','paused')
                       AND EXISTS (
                           SELECT 1
                           FROM yichen_resource.stage3_knowledge_workbench_bindings wb
                           WHERE wb.owner_id=t.owner_id AND wb.task_id=t.task_id
                             AND wb.state='cancel_requested'
                       )",
                    &[&owner_id, &request.batch_id, &now],
                )
                .map_err(admission_storage_error)?;
            transaction
                .execute(
                    "UPDATE yichen_resource.stage3_knowledge_package_tasks t
                     SET state='cancelled',error_code='resource.stage3.knowledge_cancelled',
                         updated_at_unix_ms=$3
                     WHERE t.owner_id=$1 AND t.batch_id=$2 AND t.state IN ('queued','paused')
                       AND NOT EXISTS (
                           SELECT 1 FROM yichen_resource.stage3_knowledge_targets x
                           WHERE x.owner_id=t.owner_id AND x.task_id=t.task_id
                             AND x.state IN ('queued','running') AND x.attempt_count > 0
                       )",
                    &[&owner_id, &request.batch_id, &now],
                )
                .map_err(admission_storage_error)?;
            transaction
                .execute(
                    "UPDATE yichen_resource.stage3_knowledge_targets x
                     SET state='cancelled',error_code='resource.stage3.knowledge_cancelled',updated_at_unix_ms=$3
                     FROM yichen_resource.stage3_knowledge_package_tasks t
                     WHERE x.owner_id=$1 AND t.batch_id=$2 AND t.owner_id=x.owner_id
                       AND t.task_id=x.task_id AND t.state='cancelled'
                       AND x.state IN ('queued','running')",
                    &[&owner_id, &request.batch_id, &now],
                )
                .map_err(admission_storage_error)?;
            transaction
                .execute(
                    "UPDATE yichen_resource.stage3_knowledge_package_tasks t
                     SET completed_target_count=counts.completed,
                         failed_target_count=counts.failed,
                         cancelled_target_count=counts.cancelled
                     FROM (
                         SELECT task_id,
                             count(*) FILTER (WHERE state='completed') AS completed,
                             count(*) FILTER (WHERE state='failed') AS failed,
                             count(*) FILTER (WHERE state='cancelled') AS cancelled
                         FROM yichen_resource.stage3_knowledge_targets
                         WHERE owner_id=$1 GROUP BY task_id
                     ) counts
                     WHERE t.owner_id=$1 AND t.batch_id=$2 AND t.task_id=counts.task_id
                       AND t.state='cancelled'",
                    &[&owner_id, &request.batch_id],
                )
                .map_err(admission_storage_error)?;
        }
        if request.action == ResourceManagerIndexControlAction::Pause
            && next == ResourceManagerIndexControlState::PauseRequested
        {
            transaction
                .execute(
                    "UPDATE yichen_resource.stage3_knowledge_package_tasks
                     SET state='paused',updated_at_unix_ms=$3
                     WHERE owner_id=$1 AND batch_id=$2 AND state='queued'",
                    &[&owner_id, &request.batch_id, &now],
                )
                .map_err(admission_storage_error)?;
        }
        if request.action == ResourceManagerIndexControlAction::Resume
            && next == ResourceManagerIndexControlState::Active
        {
            transaction
                .execute(
                    "UPDATE yichen_resource.stage3_knowledge_package_tasks
                     SET state='queued',updated_at_unix_ms=$3
                    WHERE owner_id=$1 AND batch_id=$2 AND state='paused'",
                    &[&owner_id, &request.batch_id, &now],
                )
                .map_err(admission_storage_error)?;
        }
        transaction
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_batches
                 SET control_state=$3,control_revision=$4,last_feedback_code=$5,
                     status=CASE WHEN $3='paused' THEN 'waiting' ELSE status END,
                     updated_at_unix_ms=$6
                 WHERE owner_id=$1 AND batch_id=$2",
                &[
                    &owner_id,
                    &request.batch_id,
                    &control_state_token(next),
                    &next_revision,
                    &feedback,
                    &now,
                ],
            )
            .map_err(admission_storage_error)?;
        transaction.commit().map_err(admission_storage_error)?;
        // The durable control CAS owns this connection until its acknowledgement
        // is projected. Never release and then queue behind a worker on the same
        // process-wide client mutex.
        reconcile_stage3_knowledge_batch_with_client(
            &mut client,
            owner_id,
            &request.batch_id,
            now_unix_ms,
        )?;
        let progress =
            stage3_knowledge_batch_progress_with_client(&mut client, owner_id, &request.batch_id)?;
        Ok(ResourceManagerIndexControlResult {
            disposition,
            control: progress.control.clone(),
            progress,
        })
    }

    pub fn stage3_knowledge_batch_progress(
        &self,
        owner_id: &str,
        batch_id: &str,
    ) -> Result<ResourceManagerIndexBatchProgress, Stage3KnowledgeExecutionError> {
        let mut client = self.client().map_err(|_| unavailable())?;
        stage3_knowledge_batch_progress_with_client(&mut client, owner_id, batch_id)
    }

    fn release_claim(
        &self,
        owner_id: &str,
        claim: &Stage3KnowledgeTaskClaim,
        state: &str,
        now_unix_ms: u64,
    ) -> Result<(), Stage3KnowledgeExecutionError> {
        let changed = self
            .client()
            .map_err(|_| unavailable())?
            .execute(
                "UPDATE yichen_resource.stage3_knowledge_package_tasks
                 SET state=$5,worker_id=NULL,runtime_session_id=NULL,lease_token=NULL,
                      lease_expires_at_unix_ms=NULL,updated_at_unix_ms=$6
                 WHERE owner_id=$1 AND task_id=$2 AND generation=$3 AND lease_token=$4
                   AND state='running'",
                &[
                    &owner_id,
                    &claim.task_id,
                    &positive_db(claim.generation)?,
                    &claim.lease_token,
                    &state,
                    &positive_db(now_unix_ms)?,
                ],
            )
            .map_err(|_| unavailable())?;
        if changed == 1 {
            Ok(())
        } else {
            Err(execution_error(
                Stage3KnowledgeExecutionErrorKind::Conflict,
                "resource.stage3.knowledge_task_authority_lost",
            ))
        }
    }

    fn reconcile_stage3_knowledge_batch(
        &self,
        owner_id: &str,
        batch_id: &str,
        now_unix_ms: u64,
    ) -> Result<(), Stage3KnowledgeExecutionError> {
        let mut client = self.client().map_err(|_| unavailable())?;
        reconcile_stage3_knowledge_batch_with_client(&mut client, owner_id, batch_id, now_unix_ms)
    }
}

fn stage3_knowledge_batch_progress_with_client(
    client: &mut Client,
    owner_id: &str,
    batch_id: &str,
) -> Result<ResourceManagerIndexBatchProgress, Stage3KnowledgeExecutionError> {
    let batch = client
        .query_opt(
            "SELECT status,control_state,control_revision,last_feedback_code,updated_at_unix_ms
                 FROM yichen_resource.stage3_knowledge_batches
                 WHERE owner_id=$1 AND batch_id=$2",
            &[&owner_id, &batch_id],
        )
        .map_err(|_| unavailable())?
        .ok_or_else(|| {
            execution_error(
                Stage3KnowledgeExecutionErrorKind::NotFound,
                "resource.stage3.knowledge_batch_not_found",
            )
        })?;
    let counts = client
        .query_one(
            "SELECT
                    count(*) AS total,
                    count(*) FILTER (WHERE state='completed') AS completed,
                    count(*) FILTER (WHERE state='failed') AS failed,
                    count(*) FILTER (WHERE state='cancelled') AS cancelled,
                    count(*) FILTER (WHERE state='running') AS active,
                    count(*) FILTER (WHERE state IN ('queued','paused')) AS waiting
                 FROM yichen_resource.stage3_knowledge_package_tasks
                 WHERE owner_id=$1 AND batch_id=$2",
            &[&owner_id, &batch_id],
        )
        .map_err(|_| unavailable())?;
    let total = nonnegative_u64(counts.get("total"))?;
    let completed = nonnegative_u64(counts.get("completed"))?;
    let failed = nonnegative_u64(counts.get("failed"))?;
    let cancelled = nonnegative_u64(counts.get("cancelled"))?;
    let active = nonnegative_u64(counts.get("active"))?;
    let waiting = nonnegative_u64(counts.get("waiting"))?;
    if total == 0 || completed + failed + cancelled + active + waiting != total {
        return Err(integrity());
    }
    let terminal = completed + failed + cancelled;
    let basis = u32::try_from(terminal.saturating_mul(10_000) / total).map_err(|_| integrity())?;
    let control = ResourceManagerIndexControlSnapshot {
        batch_id: batch_id.to_owned(),
        state: parse_control_state(&batch.get::<_, String>("control_state"))?,
        revision: positive_u64(batch.get("control_revision"))?,
        last_feedback_code: batch.get("last_feedback_code"),
        updated_at_unix_ms: positive_u64(batch.get("updated_at_unix_ms"))?,
    };
    let current = client
        .query_opt(
            "SELECT task_id,package_key
                 FROM yichen_resource.stage3_knowledge_package_tasks
                 WHERE owner_id=$1 AND batch_id=$2 AND state='running'
                 ORDER BY package_ordinal LIMIT 1",
            &[&owner_id, &batch_id],
        )
        .map_err(|_| unavailable())?;
    let waiting_reason = (control.state == ResourceManagerIndexControlState::Paused)
        .then(|| "resource.index_paused".to_owned());
    let last_feedback_code = control.last_feedback_code.clone();
    let updated_at_unix_ms = control.updated_at_unix_ms;
    Ok(ResourceManagerIndexBatchProgress {
        batch_id: batch_id.to_owned(),
        status: parse_run_status(&batch.get::<_, String>("status"))?,
        control,
        total_count: total,
        completed_count: completed,
        failed_count: failed,
        cancelled_count: cancelled,
        active_count: active,
        waiting_count: waiting,
        progress_basis_points: basis,
        current_run_id: current.as_ref().map(|row| row.get("task_id")),
        current_entry_id: current.as_ref().map(|row| row.get("package_key")),
        current_stage_id: current.as_ref().map(|_| "stage3-knowledge".to_owned()),
        current_stage_label: current.as_ref().map(|_| "数据库索引".to_owned()),
        waiting_reason,
        last_feedback_code,
        exact_error_path: None,
        updated_at_unix_ms,
    })
}

fn reconcile_stage3_knowledge_batch_with_client(
    client: &mut Client,
    owner_id: &str,
    batch_id: &str,
    now_unix_ms: u64,
) -> Result<(), Stage3KnowledgeExecutionError> {
    let now = positive_db(now_unix_ms)?;
    let mut transaction = client.transaction().map_err(admission_storage_error)?;
    transaction
        .batch_execute(DATABASE_INDEX_ADMISSION_TIMEOUTS_SQL)
        .map_err(admission_storage_error)?;
    let row = transaction
        .query_one(
            "SELECT
                    count(*) FILTER (WHERE state='queued') AS queued,
                    count(*) FILTER (WHERE state='running') AS running,
                    count(*) FILTER (WHERE state='paused') AS paused,
                    count(*) FILTER (WHERE state='failed') AS failed,
                    count(*) FILTER (WHERE state='cancelled') AS cancelled,
                    count(*) FILTER (WHERE state='completed') AS completed,
                    count(*) AS total
                 FROM yichen_resource.stage3_knowledge_package_tasks
                 WHERE owner_id=$1 AND batch_id=$2",
            &[&owner_id, &batch_id],
        )
        .map_err(admission_storage_error)?;
    let queued: i64 = row.get("queued");
    let running: i64 = row.get("running");
    let paused: i64 = row.get("paused");
    let failed: i64 = row.get("failed");
    let cancelled: i64 = row.get("cancelled");
    let completed: i64 = row.get("completed");
    let total: i64 = row.get("total");
    if total <= 0 || queued + running + paused + failed + cancelled + completed != total {
        return Err(integrity());
    }
    let control: String = transaction
        .query_one(
            "SELECT control_state FROM yichen_resource.stage3_knowledge_batches
                 WHERE owner_id=$1 AND batch_id=$2 FOR UPDATE NOWAIT",
            &[&owner_id, &batch_id],
        )
        .map_err(admission_storage_error)?
        .get("control_state");
    let active_bindings: i64 = transaction
        .query_one(
            "SELECT count(*) AS active
                 FROM yichen_resource.stage3_knowledge_workbench_bindings wb
                 JOIN yichen_resource.stage3_knowledge_package_tasks t
                   ON t.owner_id=wb.owner_id AND t.task_id=wb.task_id
                 WHERE wb.owner_id=$1 AND t.batch_id=$2
                   AND wb.state IN ('prepared','submitted','cancel_requested')",
            &[&owner_id, &batch_id],
        )
        .map_err(admission_storage_error)?
        .get("active");
    let (status, next_control) = reconciled_batch_tokens(
        &control,
        BatchStateCounts {
            queued,
            running,
            paused,
            failed,
            cancelled,
            active_bindings,
        },
    )?;
    transaction
        .execute(
            "UPDATE yichen_resource.stage3_knowledge_batches
                 SET status=$3,control_state=$4,updated_at_unix_ms=$5
                 WHERE owner_id=$1 AND batch_id=$2",
            &[&owner_id, &batch_id, &status, &next_control, &now],
        )
        .map_err(admission_storage_error)?;
    transaction.commit().map_err(admission_storage_error)
}

#[derive(Debug)]
struct Stage3KnowledgeActivityAccumulator {
    batch_id: String,
    batch_status: String,
    control_state: String,
    control_revision: u64,
    batch_feedback_code: Option<String>,
    route: Option<LlmToolboxRoute>,
    awaiting_route: bool,
    created_at_unix_ms: u64,
    updated_at_unix_ms: u64,
    run_progress: Vec<ResourceManagerIndexRunProgress>,
}

impl Stage3KnowledgeActivityAccumulator {
    fn from_row(row: &Row) -> Result<Self, Stage3KnowledgeExecutionError> {
        let batch_status: String = row.get("batch_status");
        let mut awaiting_route = false;
        let route = match (
            row.get::<_, Option<String>>("channel_id"),
            row.get::<_, Option<String>>("model_id"),
            row.get::<_, Option<String>>("definition_fingerprint"),
        ) {
            (Some(channel_id), Some(model_id), Some(definition_fingerprint)) => {
                let route = LlmToolboxRoute {
                    channel_id,
                    model_id,
                    definition_fingerprint,
                };
                if route.channel_id == DATABASE_ROUTE_PENDING_CHANNEL_ID
                    && route.model_id == DATABASE_ROUTE_PENDING_MODEL_ID
                    && route.definition_fingerprint == DATABASE_ROUTE_PENDING_FINGERPRINT
                {
                    awaiting_route = true;
                    None
                } else if route.validate().is_err() {
                    if !stage3_status_is_terminal(&batch_status) {
                        return Err(integrity());
                    }
                    None
                } else {
                    Some(route)
                }
            }
            (None, None, None) if stage3_status_is_terminal(&batch_status) => None,
            _ if stage3_status_is_terminal(&batch_status) => None,
            _ => return Err(integrity()),
        };
        Ok(Self {
            batch_id: row.get("batch_id"),
            batch_status,
            control_state: row.get("control_state"),
            control_revision: positive_u64(row.get("control_revision"))?,
            batch_feedback_code: row.get("batch_feedback_code"),
            route,
            awaiting_route,
            created_at_unix_ms: positive_u64(row.get("batch_created_at_unix_ms"))?,
            updated_at_unix_ms: positive_u64(row.get("batch_updated_at_unix_ms"))?,
            run_progress: Vec::new(),
        })
    }

    fn push_run(&mut self, row: &Row) -> Result<(), Stage3KnowledgeExecutionError> {
        if row.get::<_, String>("batch_id") != self.batch_id {
            return Err(integrity());
        }
        let status = parse_stage3_package_status(&row.get::<_, String>("task_state"))?;
        let total_target_count = nonnegative_u64(row.get("total_target_count"))?;
        let completed_target_count = nonnegative_u64(row.get("completed_target_count"))?;
        let failed_target_count = nonnegative_u64(row.get("failed_target_count"))?;
        let cancelled_target_count = nonnegative_u64(row.get("cancelled_target_count"))?;
        let terminal_target_count = completed_target_count
            .checked_add(failed_target_count)
            .and_then(|value| value.checked_add(cancelled_target_count))
            .ok_or_else(integrity)?;
        if terminal_target_count > total_target_count
            || (matches!(
                status,
                ResourceManagerIndexRunStatus::Completed
                    | ResourceManagerIndexRunStatus::Failed
                    | ResourceManagerIndexRunStatus::Cancelled
            ) && terminal_target_count != total_target_count)
        {
            return Err(integrity());
        }
        let (total_steps, completed_steps) =
            projected_stage3_target_steps(total_target_count, terminal_target_count)?;
        let progress_basis_points = completed_steps.saturating_mul(10_000) / total_steps;
        let updated_at_unix_ms = positive_u64(row.get("task_updated_at_unix_ms"))?;
        let attempt_count = u32::try_from(nonnegative_u64(row.get("task_attempt_count"))?)
            .map_err(|_| integrity())?;
        let next_retry_at_unix_ms = row
            .get::<_, Option<i64>>("task_next_retry_at_unix_ms")
            .map(positive_u64)
            .transpose()?;
        let waiting_reason = if status == ResourceManagerIndexRunStatus::WaitingForChannel {
            Some("resource.index_paused".to_owned())
        } else {
            next_retry_at_unix_ms
                .is_some()
                .then(|| "resource.database_index.retry_scheduled".to_owned())
        };
        let progress = ResourceManagerIndexRunProgress {
            run_id: row.get("task_id"),
            batch_id: self.batch_id.clone(),
            entry_id: row.get("package_key"),
            status,
            current_stage_id: "stage3-knowledge".to_owned(),
            current_stage_label: "数据库索引".to_owned(),
            total_steps,
            completed_steps,
            progress_basis_points,
            attempt_count,
            max_attempts: RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS,
            waiting_reason,
            last_feedback_code: row.get("task_error_code"),
            next_retry_at_unix_ms,
            exact_error_path: None,
            revision: updated_at_unix_ms,
            updated_at_unix_ms,
        };
        progress.validate().map_err(|_| integrity())?;
        self.run_progress.push(progress);
        Ok(())
    }

    fn finish(self) -> Result<ResourceManagerIndexBatchActivity, Stage3KnowledgeExecutionError> {
        if self.run_progress.is_empty()
            || self
                .run_progress
                .windows(2)
                .any(|pair| pair[0].entry_id >= pair[1].entry_id)
        {
            return Err(integrity());
        }
        let total_count = u64::try_from(self.run_progress.len()).map_err(|_| integrity())?;
        let completed_count =
            count_stage3_runs(&self.run_progress, ResourceManagerIndexRunStatus::Completed)?;
        let failed_count =
            count_stage3_runs(&self.run_progress, ResourceManagerIndexRunStatus::Failed)?;
        let cancelled_count =
            count_stage3_runs(&self.run_progress, ResourceManagerIndexRunStatus::Cancelled)?;
        let active_count =
            count_stage3_runs(&self.run_progress, ResourceManagerIndexRunStatus::Running)?;
        let waiting_count = self
            .run_progress
            .iter()
            .filter(|progress| {
                matches!(
                    progress.status,
                    ResourceManagerIndexRunStatus::Queued
                        | ResourceManagerIndexRunStatus::WaitingForChannel
                )
            })
            .count();
        let waiting_count = u64::try_from(waiting_count).map_err(|_| integrity())?;
        if completed_count + failed_count + cancelled_count + active_count + waiting_count
            != total_count
        {
            return Err(integrity());
        }
        let terminal_count = completed_count + failed_count + cancelled_count;
        let progress_basis_points =
            u32::try_from(terminal_count.saturating_mul(10_000) / total_count)
                .map_err(|_| integrity())?;
        let status = parse_run_status(&self.batch_status)?;
        let control_state = parse_control_state(&self.control_state)?;
        let control = ResourceManagerIndexControlSnapshot {
            batch_id: self.batch_id.clone(),
            state: control_state,
            revision: self.control_revision,
            last_feedback_code: self.batch_feedback_code.clone(),
            updated_at_unix_ms: self.updated_at_unix_ms,
        };
        let current = self
            .run_progress
            .iter()
            .find(|progress| progress.status == ResourceManagerIndexRunStatus::Running);
        let waiting_reason = matches!(
            control_state,
            ResourceManagerIndexControlState::PauseRequested
                | ResourceManagerIndexControlState::Paused
        )
        .then(|| "resource.index_paused".to_owned());
        let (execution_route_state, batch_frozen_route) = match self.route {
            Some(route) => (
                ResourceIndexExecutionRouteState::Frozen,
                Some(ResourceManagerIndexFrozenRouteActivity {
                    selection_kind: ResourceManagerIndexRouteSelectionKind::Default,
                    channel_id: route.channel_id,
                    model_id: route.model_id,
                    definition_fingerprint: route.definition_fingerprint,
                }),
            ),
            None if self.awaiting_route => {
                (ResourceIndexExecutionRouteState::AwaitingCatalog, None)
            }
            None => (ResourceIndexExecutionRouteState::LegacyUnresolved, None),
        };
        let activity = ResourceManagerIndexBatchActivity {
            batch: ResourceManagerIndexBatchActivitySummary {
                batch_id: self.batch_id.clone(),
                status,
                execution_mode: ResourceIndexStageExecutionMode::Automatic,
                engine_selector: ResourceIndexBatchEngineSelector::Stage3KnowledgeV1,
                resource_count: total_count,
                created_at_unix_ms: self.created_at_unix_ms,
                updated_at_unix_ms: self.updated_at_unix_ms,
            },
            progress: ResourceManagerIndexBatchProgress {
                batch_id: self.batch_id,
                status,
                control,
                total_count,
                completed_count,
                failed_count,
                cancelled_count,
                active_count,
                waiting_count,
                progress_basis_points,
                current_run_id: current.map(|progress| progress.run_id.clone()),
                current_entry_id: current.map(|progress| progress.entry_id.clone()),
                current_stage_id: current.map(|progress| progress.current_stage_id.clone()),
                current_stage_label: current.map(|progress| progress.current_stage_label.clone()),
                waiting_reason,
                last_feedback_code: self.batch_feedback_code,
                exact_error_path: None,
                updated_at_unix_ms: self.updated_at_unix_ms,
            },
            run_progress: self.run_progress,
            item_progress_total_count: 0,
            item_progress: Vec::new(),
            pipeline_id: None,
            pipeline_version: None,
            pipeline_fingerprint: None,
            pipeline_display_name: None,
            execution_route_state,
            batch_frozen_route,
            run_checkpoints: Vec::new(),
            pending_classification_confirmation_total_count: 0,
            pending_classification_confirmations: Vec::new(),
        };
        activity.validate().map_err(|_| integrity())?;
        Ok(activity)
    }
}

fn stage3_status_is_terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled")
}

fn parse_stage3_package_status(
    value: &str,
) -> Result<ResourceManagerIndexRunStatus, Stage3KnowledgeExecutionError> {
    match value {
        "paused" => Ok(ResourceManagerIndexRunStatus::WaitingForChannel),
        other => parse_run_status(other),
    }
}

fn projected_stage3_target_steps(
    total: u64,
    terminal: u64,
) -> Result<(u32, u32), Stage3KnowledgeExecutionError> {
    if terminal > total {
        return Err(integrity());
    }
    if total == 0 {
        return Ok((1, 1));
    }
    let projected_total = total.min(u64::from(RESOURCE_MANAGER_INDEX_MAX_PROGRESS_STEPS));
    let projected_completed = if terminal == total {
        projected_total
    } else {
        terminal.saturating_mul(projected_total) / total
    };
    Ok((
        u32::try_from(projected_total).map_err(|_| integrity())?,
        u32::try_from(projected_completed).map_err(|_| integrity())?,
    ))
}

fn count_stage3_runs(
    runs: &[ResourceManagerIndexRunProgress],
    status: ResourceManagerIndexRunStatus,
) -> Result<u64, Stage3KnowledgeExecutionError> {
    u64::try_from(
        runs.iter()
            .filter(|progress| progress.status == status)
            .count(),
    )
    .map_err(|_| integrity())
}

#[derive(Debug, Clone, Copy)]
struct BatchStateCounts {
    queued: i64,
    running: i64,
    paused: i64,
    failed: i64,
    cancelled: i64,
    active_bindings: i64,
}

fn reconciled_batch_tokens(
    control: &str,
    counts: BatchStateCounts,
) -> Result<(&'static str, &'static str), Stage3KnowledgeExecutionError> {
    let status = match control {
        "cancel_requested"
            if counts.queued + counts.running + counts.paused > 0 || counts.active_bindings > 0 =>
        {
            "running"
        }
        "cancel_requested" => "cancelled",
        "cancelled" => "cancelled",
        "pause_requested" if counts.running > 0 => "running",
        "pause_requested" | "paused" => "waiting",
        "active" | "committing" if counts.running > 0 => "running",
        "active" | "committing" if counts.queued > 0 => "queued",
        "active" | "committing" if counts.paused > 0 => "waiting",
        "active" | "committing" if counts.failed > 0 => "failed",
        "active" | "committing" if counts.cancelled > 0 => "cancelled",
        "active" | "committing" => "completed",
        _ => return Err(integrity()),
    };
    let next_control = match control {
        "pause_requested" if counts.running == 0 => "paused",
        "cancel_requested"
            if counts.queued + counts.running + counts.paused == 0 && counts.active_bindings == 0 =>
        {
            "cancelled"
        }
        "active"
            if counts.running == 0
                && counts.queued == 0
                && counts.paused == 0
                && counts.failed == 0
                && counts.cancelled > 0 =>
        {
            "cancelled"
        }
        "active" => "active",
        "pause_requested" => "pause_requested",
        "paused" => "paused",
        "cancel_requested" => "cancel_requested",
        "cancelled" => "cancelled",
        "committing" => "committing",
        _ => return Err(integrity()),
    };
    Ok((status, next_control))
}

fn assert_claim_authority(
    transaction: &mut postgres::Transaction<'_>,
    owner_id: &str,
    claim: &Stage3KnowledgeTaskClaim,
) -> Result<(), Stage3KnowledgeExecutionError> {
    let row = transaction
        .query_opt(
            "SELECT 1 FROM yichen_resource.stage3_knowledge_package_tasks
             WHERE owner_id=$1 AND task_id=$2 AND generation=$3 AND lease_token=$4
               AND state='running' FOR UPDATE",
            &[
                &owner_id,
                &claim.task_id,
                &positive_db(claim.generation)?,
                &claim.lease_token,
            ],
        )
        .map_err(|_| unavailable())?;
    if row.is_some() {
        Ok(())
    } else {
        Err(execution_error(
            Stage3KnowledgeExecutionErrorKind::Conflict,
            "resource.stage3.knowledge_task_authority_lost",
        ))
    }
}

fn assert_claim_identity(
    transaction: &mut postgres::Transaction<'_>,
    owner_id: &str,
    claim: &Stage3KnowledgeTaskClaim,
) -> Result<(), Stage3KnowledgeExecutionError> {
    let row = transaction
        .query_opt(
            "SELECT 1 FROM yichen_resource.stage3_knowledge_package_tasks
             WHERE owner_id=$1 AND task_id=$2 AND batch_id=$3 AND generation=$4
             FOR UPDATE",
            &[
                &owner_id,
                &claim.task_id,
                &claim.batch_id,
                &positive_db(claim.generation)?,
            ],
        )
        .map_err(|_| unavailable())?;
    if row.is_some() {
        Ok(())
    } else {
        Err(execution_error(
            Stage3KnowledgeExecutionErrorKind::Conflict,
            "resource.stage3.knowledge_task_authority_lost",
        ))
    }
}

fn lock_stage3_knowledge_batch_control(
    transaction: &mut postgres::Transaction<'_>,
    owner_id: &str,
    batch_id: &str,
) -> Result<ResourceManagerIndexControlState, Stage3KnowledgeExecutionError> {
    let row = transaction
        .query_opt(
            "SELECT control_state
             FROM yichen_resource.stage3_knowledge_batches
             WHERE owner_id=$1 AND batch_id=$2
             FOR UPDATE",
            &[&owner_id, &batch_id],
        )
        .map_err(|_| unavailable())?
        .ok_or_else(|| {
            execution_error(
                Stage3KnowledgeExecutionErrorKind::Conflict,
                "resource.stage3.knowledge_task_authority_lost",
            )
        })?;
    parse_control_state(&row.get::<_, String>("control_state"))
}

fn package_key(selection: &ResourceStage3KnowledgeBatchSelection) -> String {
    match selection {
        ResourceStage3KnowledgeBatchSelection::Local { entry_id, .. } => entry_id.clone(),
        ResourceStage3KnowledgeBatchSelection::External {
            module_id,
            module_resource_id,
            ..
        } => format!("external:{module_id}:{module_resource_id}"),
    }
}

fn package_source_fence(
    package: &yichen_contracts::ResourceStage3KnowledgeBatchPackageResult,
) -> Result<String, Stage3KnowledgeExecutionError> {
    source_fence_from_parts(
        &package.selection,
        package.targets.iter().map(|target| {
            (
                &target.source_key,
                &target.source_revision,
                &target.identity,
                &target.file_name,
            )
        }),
    )
}

/// Rebuilds the same formal-roster fence used during admission. Completion,
/// skip and execution states are deliberately absent: this fence represents
/// only the selected package's current formal source roster.
pub fn stage3_knowledge_snapshot_source_fence(
    selection: &ResourceStage3KnowledgeBatchSelection,
    targets: &[Stage3KnowledgePackageTarget],
) -> Result<String, Stage3KnowledgeExecutionError> {
    source_fence_from_parts(
        selection,
        targets.iter().map(|target| {
            (
                &target.source_key,
                &target.source_revision,
                &target.identity,
                &target.file_name,
            )
        }),
    )
}

fn source_fence_from_parts<'a>(
    selection: &ResourceStage3KnowledgeBatchSelection,
    targets: impl Iterator<
        Item = (
            &'a String,
            &'a String,
            &'a ResourceStage3KnowledgeBatchTargetIdentity,
            &'a String,
        ),
    >,
) -> Result<String, Stage3KnowledgeExecutionError> {
    let targets = targets
        .map(|(source_key, source_revision, identity, file_name)| {
            serde_json::json!({
                "source_key": source_key,
                "source_revision": source_revision,
                "identity": identity,
                "file_name": file_name,
            })
        })
        .collect::<Vec<_>>();
    let bytes = serde_json::to_vec(&serde_json::json!({
        "selection": selection,
        "targets": targets,
    }))
    .map_err(|_| integrity())?;
    Ok(hex_sha256(&bytes))
}

fn parse_binding(
    row: &Row,
) -> Result<Stage3KnowledgeWorkbenchBinding, Stage3KnowledgeExecutionError> {
    Ok(Stage3KnowledgeWorkbenchBinding {
        public_run_id: row.get("public_run_id"),
        request_sha256: row.get("request_sha256"),
        state: parse_binding_state(&row.get::<_, String>("state"))?,
        final_output: row.get("final_output"),
        error_code: row.get("error_code"),
    })
}

fn parse_binding_state(
    value: &str,
) -> Result<Stage3KnowledgeBindingState, Stage3KnowledgeExecutionError> {
    Ok(match value {
        "prepared" => Stage3KnowledgeBindingState::Prepared,
        "submitted" => Stage3KnowledgeBindingState::Submitted,
        "succeeded" => Stage3KnowledgeBindingState::Succeeded,
        "failed" => Stage3KnowledgeBindingState::Failed,
        "cancel_requested" => Stage3KnowledgeBindingState::CancelRequested,
        "cancelled" => Stage3KnowledgeBindingState::Cancelled,
        _ => return Err(integrity()),
    })
}

const fn binding_state_token(state: Stage3KnowledgeBindingState) -> &'static str {
    match state {
        Stage3KnowledgeBindingState::Prepared => "prepared",
        Stage3KnowledgeBindingState::Submitted => "submitted",
        Stage3KnowledgeBindingState::Succeeded => "succeeded",
        Stage3KnowledgeBindingState::Failed => "failed",
        Stage3KnowledgeBindingState::CancelRequested => "cancel_requested",
        Stage3KnowledgeBindingState::Cancelled => "cancelled",
    }
}

fn parse_control_state(
    value: &str,
) -> Result<ResourceManagerIndexControlState, Stage3KnowledgeExecutionError> {
    Ok(match value {
        "active" => ResourceManagerIndexControlState::Active,
        "pause_requested" => ResourceManagerIndexControlState::PauseRequested,
        "paused" => ResourceManagerIndexControlState::Paused,
        "cancel_requested" => ResourceManagerIndexControlState::CancelRequested,
        "cancelled" => ResourceManagerIndexControlState::Cancelled,
        "committing" => ResourceManagerIndexControlState::Committing,
        _ => return Err(integrity()),
    })
}

const fn control_state_token(state: ResourceManagerIndexControlState) -> &'static str {
    match state {
        ResourceManagerIndexControlState::Active => "active",
        ResourceManagerIndexControlState::PauseRequested => "pause_requested",
        ResourceManagerIndexControlState::Paused => "paused",
        ResourceManagerIndexControlState::CancelRequested => "cancel_requested",
        ResourceManagerIndexControlState::Cancelled => "cancelled",
        ResourceManagerIndexControlState::Committing => "committing",
    }
}

fn control_transition(
    current: ResourceManagerIndexControlState,
    action: ResourceManagerIndexControlAction,
    terminal: bool,
) -> (
    ResourceManagerIndexControlState,
    ResourceManagerIndexControlDisposition,
    Option<&'static str>,
) {
    if terminal {
        return (
            current,
            ResourceManagerIndexControlDisposition::AlreadyApplied,
            Some("resource.index_control_terminal"),
        );
    }
    match (current, action) {
        (ResourceManagerIndexControlState::Active, ResourceManagerIndexControlAction::Pause) => (
            ResourceManagerIndexControlState::PauseRequested,
            ResourceManagerIndexControlDisposition::PendingWorkerCheckpoint,
            Some("resource.index_pause_requested"),
        ),
        (
            ResourceManagerIndexControlState::PauseRequested
            | ResourceManagerIndexControlState::Paused,
            ResourceManagerIndexControlAction::Resume,
        ) => (
            ResourceManagerIndexControlState::Active,
            ResourceManagerIndexControlDisposition::Applied,
            Some("resource.index_resumed"),
        ),
        (
            ResourceManagerIndexControlState::Active
            | ResourceManagerIndexControlState::PauseRequested
            | ResourceManagerIndexControlState::Paused,
            ResourceManagerIndexControlAction::Cancel,
        ) => (
            ResourceManagerIndexControlState::CancelRequested,
            ResourceManagerIndexControlDisposition::PendingWorkerCheckpoint,
            Some("resource.index_cancel_requested"),
        ),
        (ResourceManagerIndexControlState::Committing, _) => (
            current,
            ResourceManagerIndexControlDisposition::CommitInProgress,
            Some("resource.index_commit_in_progress"),
        ),
        _ => (
            current,
            ResourceManagerIndexControlDisposition::AlreadyApplied,
            Some("resource.index_control_already_applied"),
        ),
    }
}

fn parse_run_status(
    value: &str,
) -> Result<ResourceManagerIndexRunStatus, Stage3KnowledgeExecutionError> {
    Ok(match value {
        "queued" => ResourceManagerIndexRunStatus::Queued,
        "running" => ResourceManagerIndexRunStatus::Running,
        "waiting" => ResourceManagerIndexRunStatus::WaitingForChannel,
        "completed" => ResourceManagerIndexRunStatus::Completed,
        "failed" => ResourceManagerIndexRunStatus::Failed,
        "cancelled" => ResourceManagerIndexRunStatus::Cancelled,
        _ => return Err(integrity()),
    })
}

fn positive_db(value: u64) -> Result<i64, Stage3KnowledgeExecutionError> {
    if value == 0 {
        return Err(execution_error(
            Stage3KnowledgeExecutionErrorKind::InvalidInput,
            "resource.stage3.knowledge_execution_invalid",
        ));
    }
    i64::try_from(value).map_err(|_| integrity())
}

fn database_index_next_retry_at_unix_ms(
    now_unix_ms: u64,
    attempt_count: u32,
) -> Result<u64, Stage3KnowledgeExecutionError> {
    if attempt_count == 0 || attempt_count >= RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS {
        return Err(integrity());
    }
    let shift = attempt_count.saturating_sub(1);
    let delay = DATABASE_INDEX_RETRY_BASE_DELAY_MS
        .checked_mul(1_u64.checked_shl(shift).ok_or_else(integrity)?)
        .ok_or_else(integrity)?;
    now_unix_ms.checked_add(delay).ok_or_else(integrity)
}

fn positive_or_zero_db(value: u64) -> Result<i64, Stage3KnowledgeExecutionError> {
    i64::try_from(value).map_err(|_| integrity())
}

fn positive_u64(value: i64) -> Result<u64, Stage3KnowledgeExecutionError> {
    if value <= 0 {
        return Err(integrity());
    }
    u64::try_from(value).map_err(|_| integrity())
}

fn nonnegative_u64(value: i64) -> Result<u64, Stage3KnowledgeExecutionError> {
    u64::try_from(value).map_err(|_| integrity())
}

fn nonnegative_u32(value: i32) -> Result<u32, Stage3KnowledgeExecutionError> {
    u32::try_from(value).map_err(|_| integrity())
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_execution_workers_claim_only_explicit_database_cancellations() {
        let source = include_str!("knowledge_execution.rs");
        let claim = source
            .split_once("pub fn claim_cancelling_stage3_knowledge_task")
            .unwrap()
            .1
            .split_once("pub fn stage3_knowledge_control_gate")
            .unwrap()
            .0;
        assert!(claim.contains("now_unix_ms, true,"));
        assert!(claim.contains("t.owner_id=$1 AND b.workspace_id=$2"));
        assert!(claim.contains("NOT $8 AND b.control_state='active'"));
        assert!(claim.contains("OR (b.control_state='cancel_requested'"));

        let control = source
            .split_once("pub fn apply_stage3_knowledge_cleanup_control")
            .unwrap()
            .1
            .split_once("pub fn stage3_knowledge_batch_progress")
            .unwrap()
            .0;
        assert!(control.contains("request, now_unix_ms, true)"));
        let gate = control
            .find("if cancellation_only && request.action != ResourceManagerIndexControlAction::Cancel")
            .unwrap();
        assert!(gate < control.find("let (next, disposition, feedback)").unwrap());
        assert!(gate < control.find("enqueue_workbench_cancel_in_transaction").unwrap());
    }

    #[test]
    fn migration_has_one_package_parent_and_durable_workbench_bindings() {
        assert!(
            RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL
                .contains("UNIQUE (owner_id, batch_id, package_key)")
        );
        assert!(
            RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL
                .contains("stage3_knowledge_workbench_bindings")
        );
        assert!(
            RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL.contains("lease_expires_at_unix_ms")
        );
        assert!(
            RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL
                .contains("stage3_knowledge_one_active_package_generation")
        );
        assert!(
            RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL
                .contains("indexed_at_unix_ms bigint NOT NULL")
        );
        assert!(
            RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL
                .contains("classification_id text NOT NULL")
        );
        assert!(
            RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL
                .contains("stage3_knowledge_active_target_classification_valid")
        );
        assert!(
            RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL
                .contains("resource.database_index.slice_classification_missing")
        );
        assert!(
            RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL
                .contains("ADD COLUMN IF NOT EXISTS reindex boolean NOT NULL DEFAULT false")
        );
        for frozen_route_field in [
            "channel_id text NOT NULL",
            "model_id text NOT NULL",
            "definition_fingerprint text NOT NULL",
        ] {
            assert!(RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL.contains(frozen_route_field));
        }
        assert!(
            RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL
                .contains("resource.stage3.knowledge_route_missing")
        );
        assert!(
            RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL
                .contains("stage3_knowledge_active_route_valid")
        );
        assert!(
            RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL
                .contains("definition_fingerprint !~ '^[0-9a-f]{64}$'")
        );
        assert!(
            RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL
                .contains("enqueue_resource_workbench_cancel")
        );
        assert!(RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL.contains(
            "SET state='failed',worker_id=NULL,runtime_session_id=NULL,lease_token=NULL"
        ));
        assert!(!RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL.contains("review"));
        assert!(!RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL.contains("candidate"));
        assert!(!RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL.contains("test_corpus"));
    }

    #[test]
    fn migration_adds_backward_compatible_target_retry_ledger() {
        let migration = RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL;
        assert!(
            migration.contains("ADD COLUMN IF NOT EXISTS attempt_count integer NOT NULL DEFAULT 0")
        );
        assert!(migration.contains("ADD COLUMN IF NOT EXISTS next_retry_at_unix_ms bigint"));
        assert!(migration.contains("stage3_knowledge_target_attempt_count_valid"));
        assert!(migration.contains("stage3_knowledge_target_next_retry_valid"));
        assert!(migration.contains("stage3_knowledge_targets_retry"));
    }

    #[test]
    fn claim_filters_retry_deadlines_and_atomically_consumes_an_attempt() {
        let source = include_str!("knowledge_execution.rs");
        let claim = source
            .split("pub fn claim_stage3_knowledge_task")
            .nth(1)
            .expect("claim implementation")
            .split("pub fn stage3_knowledge_control_gate")
            .next()
            .expect("claim boundary");
        assert!(claim.contains("x.attempt_count < $7"));
        assert!(claim.contains("x.next_retry_at_unix_ms <= $3"));
        assert!(
            claim
                .contains("attempt_count=attempt_count+CASE WHEN state='queued' THEN 1 ELSE 0 END")
        );
        assert!(claim.contains("x.state='running'"));
        assert!(claim.contains("next_retry_at_unix_ms=NULL"));
    }

    #[test]
    fn worker_control_gate_uses_the_dedicated_heartbeat_connection() {
        let source = include_str!("knowledge_execution.rs");
        let gate = source
            .split("pub fn stage3_knowledge_control_gate")
            .nth(1)
            .expect("worker control gate")
            .split("pub fn release_stage3_knowledge_claim_for_pause")
            .next()
            .expect("control gate boundary");
        assert!(gate.contains(".heartbeat_client()"));
        assert!(!gate.contains("self.client()"));
    }

    #[test]
    fn retry_backoff_is_exponential_and_exhaustion_is_terminal_per_target() {
        assert_eq!(
            database_index_next_retry_at_unix_ms(10_000, 1).expect("first retry"),
            11_000
        );
        assert_eq!(
            database_index_next_retry_at_unix_ms(10_000, 2).expect("second retry"),
            12_000
        );
        assert!(database_index_next_retry_at_unix_ms(10_000, 3).is_err());

        let source = include_str!("knowledge_execution.rs");
        let release = source
            .split("pub fn release_stage3_knowledge_claim_for_retry")
            .nth(1)
            .expect("retry release")
            .split("pub fn next_stage3_knowledge_retry_at_unix_ms")
            .next()
            .expect("retry release boundary");
        assert!(release.contains("attempt_count >= RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS"));
        assert!(release.contains("fail_stage3_knowledge_target"));
        let finish = source
            .split("fn finish_target")
            .nth(1)
            .expect("target finish")
            .split("pub fn ensure_stage3_knowledge_binding")
            .next()
            .expect("target finish boundary");
        assert!(finish.contains("if queued + running > 0"));
        assert!(finish.contains("\"queued\""));
    }

    #[test]
    fn activity_projects_durable_attempt_and_retry_fields() {
        let source = include_str!("knowledge_execution.rs");
        let activity = source
            .split("pub fn load_stage3_knowledge_activities")
            .nth(1)
            .expect("activity loader")
            .split("pub fn apply_stage3_knowledge_control")
            .next()
            .expect("activity loader boundary");
        assert!(activity.contains("retry.attempt_count AS task_attempt_count"));
        assert!(activity.contains("retry.next_retry_at_unix_ms AS task_next_retry_at_unix_ms"));
        assert!(source.contains("attempt_count,"));
        assert!(source.contains("next_retry_at_unix_ms,"));
    }

    #[test]
    fn admission_busy_is_a_typed_retryable_conflict() {
        assert!(require_stage3_knowledge_admission_lock(true).is_ok());
        let error = require_stage3_knowledge_admission_lock(false)
            .expect_err("a contended admission lock must reject immediately");
        assert_eq!(error.kind(), Stage3KnowledgeExecutionErrorKind::Conflict);
        assert_eq!(error.code(), "resource.database_index.admission_busy");
    }

    #[test]
    fn admission_uses_nonblocking_transaction_locks_before_durable_writes() {
        let source = include_str!("knowledge_execution.rs");
        let admission = source
            .split("pub fn admit_stage3_knowledge_batch")
            .nth(1)
            .expect("admission implementation")
            .split("/// Freezes the current default Workbench route")
            .next()
            .expect("admission boundary");
        let first_insert = admission
            .find("INSERT INTO yichen_resource.stage3_knowledge_batches")
            .expect("durable batch insert");
        let command_lock = admission
            .find("stage3-command:{owner_id}:{command_id}")
            .expect("command lock");
        let package_lock = admission
            .find("stage3-package:{owner_id}:{workspace_id}:{package_key}")
            .expect("package lock");

        assert!(source.contains("pg_try_advisory_xact_lock(hashtextextended($1, 0))"));
        assert!(!admission.contains("pg_advisory_xact_lock(hashtextextended($1, 0))"));
        assert!(admission.contains("DATABASE_INDEX_ADMISSION_TIMEOUTS_SQL"));
        assert!(DATABASE_INDEX_ADMISSION_TIMEOUTS_SQL.contains("statement_timeout = '3s'"));
        assert!(DATABASE_INDEX_ADMISSION_TIMEOUTS_SQL.contains("lock_timeout = '250ms'"));
        assert!(admission.contains("FOR UPDATE NOWAIT"));
        assert!(command_lock < first_insert);
        assert!(package_lock < first_insert);
        assert!(admission.contains("state IN ('queued','running','paused')"));
    }

    #[test]
    fn admission_gate_store_calls_never_take_the_blocking_client_mutex() {
        let source = include_str!("knowledge_execution.rs");
        let bindings = source
            .split("pub fn list_stage3_slice_classification_bindings_for_admission")
            .nth(1)
            .expect("admission binding read")
            .split("pub fn set_stage3_slice_classification_binding")
            .next()
            .expect("admission binding read boundary");
        let replay = source
            .split("pub fn load_stage3_knowledge_admission")
            .nth(1)
            .expect("admission replay read")
            .split("#[allow(clippy::too_many_arguments)]")
            .next()
            .expect("admission replay read boundary");
        let admission = source
            .split("pub fn admit_stage3_knowledge_batch")
            .nth(1)
            .expect("admission persistence")
            .split("/// Freezes the current default Workbench route")
            .next()
            .expect("admission persistence boundary");

        for gate_read in [bindings, replay, admission] {
            assert!(gate_read.contains("self.try_client()"));
            assert!(gate_read.contains("return Err(admission_busy())"));
        }
    }

    #[test]
    fn terminal_paths_never_reenter_the_store_client_mutex() {
        let source = include_str!("knowledge_execution.rs");
        let cancellation = source
            .split("pub fn cancel_stage3_knowledge_claim")
            .nth(1)
            .expect("claim cancellation")
            .split("pub fn complete_stage3_knowledge_target")
            .next()
            .expect("claim cancellation boundary");
        let finish = source
            .split("fn finish_target")
            .nth(1)
            .expect("target finish")
            .split("pub fn ensure_stage3_knowledge_binding")
            .next()
            .expect("target finish boundary");
        let control = source
            .split("pub fn apply_stage3_knowledge_control")
            .nth(1)
            .expect("knowledge control")
            .split("pub fn stage3_knowledge_batch_progress")
            .next()
            .expect("knowledge control boundary");

        for terminal_path in [cancellation, finish] {
            let commit = terminal_path
                .rfind("transaction.commit()")
                .expect("terminal transaction commit");
            let release = terminal_path
                .rfind("drop(client)")
                .expect("terminal client release");
            let reconcile = terminal_path
                .rfind("self.reconcile_stage3_knowledge_batch")
                .expect("terminal reconciliation");
            assert!(commit < release && release < reconcile);
        }

        assert!(control.contains("stage3_knowledge_batch_progress_with_client"));
        assert!(control.contains("reconcile_stage3_knowledge_batch_with_client"));
        assert!(!control.contains("drop(client)"));
        assert!(!control.contains("self.stage3_knowledge_batch_progress"));
        assert!(!control.contains("self.reconcile_stage3_knowledge_batch"));
    }

    #[test]
    fn stale_terminal_batch_repair_is_bounded_and_never_reclaims_work() {
        let source = include_str!("knowledge_execution.rs");
        let repair = source
            .split("pub fn reconcile_terminal_stage3_knowledge_batches")
            .nth(1)
            .expect("terminal batch repair")
            .split("/// Returns the earliest durable retry wake")
            .next()
            .expect("terminal batch repair boundary");
        assert!(repair.contains("b.status IN ('queued','running','waiting')"));
        assert!(repair.contains("NOT EXISTS"));
        assert!(repair.contains("t.state IN ('queued','running','paused')"));
        assert!(repair.contains("LIMIT 32"));
        assert!(repair.contains("reconcile_stage3_knowledge_batch_with_client"));
        assert!(!repair.contains("claim_stage3_knowledge_task"));
    }

    #[test]
    fn database_control_rejects_connection_and_row_lock_contention_without_waiting() {
        let source = include_str!("knowledge_execution.rs");
        let control = source
            .split("pub fn apply_stage3_knowledge_control")
            .nth(1)
            .expect("knowledge control")
            .split("pub fn stage3_knowledge_batch_progress")
            .next()
            .expect("knowledge control boundary");

        assert!(control.contains("self.try_client()"));
        assert!(control.contains("return Err(admission_busy())"));
        assert!(control.contains("DATABASE_INDEX_ADMISSION_TIMEOUTS_SQL"));
        assert!(control.contains("FOR UPDATE NOWAIT"));
        assert!(!control.contains("let mut client = self.client()"));
    }

    #[test]
    fn control_routing_and_activity_reads_do_not_wait_for_the_worker_client() {
        let source = include_str!("knowledge_execution.rs");
        for boundary in [
            source
                .split("pub fn try_stage3_knowledge_batch_workspace_id")
                .nth(1)
                .expect("control routing read")
                .split("/// Reads the durable reindex intent")
                .next()
                .expect("control routing boundary"),
            source
                .split("pub fn load_stage3_knowledge_activities")
                .nth(1)
                .expect("activity read")
                .split("pub fn apply_stage3_knowledge_control")
                .next()
                .expect("activity boundary"),
        ] {
            assert!(boundary.contains("self.try_client()"));
            assert!(boundary.contains("return Err(admission_busy())"));
            assert!(boundary.contains("DATABASE_INDEX_ADMISSION_TIMEOUTS_SQL"));
            assert!(!boundary.contains("self.client()"));
        }
    }

    #[test]
    fn cancellation_covers_pre_submit_and_submit_cas_crash_windows() {
        let migration = RESOURCE_STAGE3_KNOWLEDGE_EXECUTION_MIGRATION_SQL;
        assert!(migration.contains("wb.state IN ('prepared','submitted','cancel_requested')"));
        let source = include_str!("knowledge_execution.rs");
        let ensure = source
            .split("pub fn ensure_stage3_knowledge_binding")
            .nth(1)
            .expect("binding ensure")
            .split("pub fn transition_stage3_knowledge_binding")
            .next()
            .expect("binding ensure boundary");
        let submit_transition = source
            .split("pub fn transition_stage3_knowledge_binding")
            .nth(1)
            .expect("binding transition")
            .split("pub fn active_stage3_knowledge_claim_bindings")
            .next()
            .expect("binding transition boundary");
        let control = source
            .split("pub fn apply_stage3_knowledge_control")
            .nth(1)
            .expect("control")
            .split("pub fn stage3_knowledge_batch_progress")
            .next()
            .expect("control boundary");
        let batch_lock_helper = source
            .split("fn lock_stage3_knowledge_batch_control")
            .nth(1)
            .expect("batch lock helper")
            .split("fn package_key")
            .next()
            .expect("batch lock helper boundary");

        for worker_write in [ensure, submit_transition] {
            let batch_lock = worker_write
                .find("lock_stage3_knowledge_batch_control")
                .expect("batch control lock");
            let task_lock = worker_write
                .find("assert_claim_authority")
                .expect("task authority lock");
            assert!(
                batch_lock < task_lock,
                "worker lock order must be batch -> task"
            );
            assert!(worker_write.contains("assert_claim_identity"));
            assert!(worker_write.contains("enqueue_workbench_cancel_in_transaction"));
            assert!(worker_write.contains("resource.stage3.knowledge_cancelled"));
        }
        assert!(ensure.contains("let initial_state = if cancellation_won"));
        assert!(ensure.contains("Stage3KnowledgeBindingState::CancelRequested"));
        assert!(ensure.contains("VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$9)"));
        assert!(
            submit_transition
                .contains("cancellation_won && to != Stage3KnowledgeBindingState::Cancelled")
        );
        assert!(submit_transition.contains("state IN ('prepared','submitted','cancel_requested')"));
        assert!(control.contains("wb.state IN ('prepared','submitted','cancel_requested')"));
        assert!(batch_lock_helper.contains("stage3_knowledge_batches"));
        assert!(batch_lock_helper.contains("FOR UPDATE"));
        const {
            assert!(
                crate::workbench_cancel_outbox::WORKBENCH_CANCEL_NOT_FOUND_GRACE_MS > 0,
                "exact run cancellation must outlive a transient run-not-found response"
            );
        }
        assert_eq!(
            binding_state_token(Stage3KnowledgeBindingState::Cancelled),
            "cancelled"
        );
    }

    #[test]
    fn control_never_turns_pause_into_cancel() {
        let (paused, _, _) = control_transition(
            ResourceManagerIndexControlState::Active,
            ResourceManagerIndexControlAction::Pause,
            false,
        );
        assert_eq!(paused, ResourceManagerIndexControlState::PauseRequested);
        let (resumed, _, _) = control_transition(
            ResourceManagerIndexControlState::Paused,
            ResourceManagerIndexControlAction::Resume,
            false,
        );
        assert_eq!(resumed, ResourceManagerIndexControlState::Active);
    }

    #[test]
    fn terminal_control_is_returned_without_mutating_its_revision() {
        let (state, disposition, _) = control_transition(
            ResourceManagerIndexControlState::Cancelled,
            ResourceManagerIndexControlAction::Resume,
            true,
        );
        assert_eq!(state, ResourceManagerIndexControlState::Cancelled);
        assert_eq!(
            disposition,
            ResourceManagerIndexControlDisposition::AlreadyApplied
        );

        let source = include_str!("knowledge_execution.rs");
        let apply = source
            .split("pub fn apply_stage3_knowledge_control")
            .nth(1)
            .expect("control implementation")
            .split("pub fn stage3_knowledge_batch_progress")
            .next()
            .expect("control implementation boundary");
        assert!(
            apply.find("if terminal {").expect("terminal branch")
                < apply
                    .find("let next_revision")
                    .expect("nonterminal revision mutation")
        );
        assert!(
            apply.contains("disposition: ResourceManagerIndexControlDisposition::AlreadyApplied")
        );
    }

    #[test]
    fn cancel_converges_only_after_worker_and_workbench_binding_are_terminal() {
        let (status, control) = reconciled_batch_tokens(
            "cancel_requested",
            BatchStateCounts {
                queued: 0,
                running: 1,
                paused: 0,
                failed: 0,
                cancelled: 0,
                active_bindings: 1,
            },
        )
        .expect("active cancellation remains recoverable");
        assert_eq!((status, control), ("running", "cancel_requested"));

        let (status, control) = reconciled_batch_tokens(
            "cancel_requested",
            BatchStateCounts {
                queued: 0,
                running: 0,
                paused: 0,
                failed: 0,
                cancelled: 1,
                active_bindings: 0,
            },
        )
        .expect("terminal cancellation converges");
        assert_eq!((status, control), ("cancelled", "cancelled"));
    }

    #[test]
    fn paused_batches_wait_and_mixed_cancelled_completion_is_cancelled() {
        let paused = reconciled_batch_tokens(
            "pause_requested",
            BatchStateCounts {
                queued: 0,
                running: 0,
                paused: 2,
                failed: 0,
                cancelled: 0,
                active_bindings: 0,
            },
        )
        .expect("parked work is paused");
        assert_eq!(paused, ("waiting", "paused"));

        let mixed = reconciled_batch_tokens(
            "active",
            BatchStateCounts {
                queued: 0,
                running: 0,
                paused: 0,
                failed: 0,
                cancelled: 1,
                active_bindings: 0,
            },
        )
        .expect("cancelled package is not projected as completed");
        assert_eq!(mixed, ("cancelled", "cancelled"));
    }

    #[test]
    fn activity_step_projection_is_bounded_and_exact_at_completion() {
        assert_eq!(
            projected_stage3_target_steps(0, 0).expect("empty target projection"),
            (1, 1)
        );
        assert_eq!(
            projected_stage3_target_steps(10, 4).expect("partial target projection"),
            (10, 4)
        );
        assert_eq!(
            projected_stage3_target_steps(10_000, 10_000)
                .expect("bounded completed target projection"),
            (
                RESOURCE_MANAGER_INDEX_MAX_PROGRESS_STEPS,
                RESOURCE_MANAGER_INDEX_MAX_PROGRESS_STEPS
            )
        );
        assert!(projected_stage3_target_steps(1, 2).is_err());
    }
}
