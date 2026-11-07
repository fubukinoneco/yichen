use std::collections::{BTreeMap, BTreeSet};

use chrono::{Offset, TimeZone, Utc};
use chrono_tz::Tz;
use postgres::{Row, Transaction, types::FromSqlOwned};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::canonical::{canonical_value_bytes, sha256_bytes, sha256_parts};
use crate::model::{
    FormalRunRecord, FormalRunStatus, FormalTaskKind, MAX_FORMAL_MEMORY_LOGICAL_BYTES,
    MAX_TEXT_BYTES, to_i64, to_u64,
    validate_hash, validate_identifier, validate_text,
};
use crate::{PostgresXingshiFormalStore, XingshiFormalError, XingshiFormalErrorKind};

pub const ORGANIZER_USER_QUIET_WINDOW_MS: u64 = 15 * 60 * 1_000;
pub const MIN_ORGANIZER_LEASE_MS: u64 = 30_000;
pub const MAX_ORGANIZER_LEASE_MS: u64 = 6 * 60 * 60 * 1_000;
pub const FORMAL_MEMORY_M01_SOURCE: &str = "m01_experience_journal";
pub const FORMAL_MEMORY_ZONE_SCHEMA_VERSION: u32 = 1;
pub const FORMAL_MEMORY_RENDERER_VERSION: &str = "xingshi.formal_memory.render.v1";
pub const FORMAL_MEMORY_PROJECTION_VERSION: &str = "xingshi.formal_memory.projection.v1";
const FORMAL_MEMORY_ORDINAL_WIDTH: usize = 10;
const FORMAL_MEMORY_ORDINAL_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const FORMAL_MEMORY_MAX_LOCAL_DATE_ORDINAL: u64 = (1_u64 << 50) - 1;
const RECONCILABLE_FORMAL_ORGANIZER_RECEIPTS_SQL: &str =
    "SELECT plan.plan_id, plan.task_kind, plan.period_key, plan.cutoff_end_unix_ms,
            plan.claimed_by, plan.lease_id,
            run.run_id, receipt.status AS receipt_status,
            receipt.result_json::text AS result_json, receipt.result_sha256
     FROM yichen_xingshi.organizer_plans AS plan
     JOIN yichen_xingshi.organizer_plan_run_bindings AS binding
       ON binding.plan_id = plan.plan_id
      AND binding.workspace_id = plan.workspace_id
      AND binding.claim_lease_id = plan.lease_id
     JOIN yichen_xingshi.formal_runs AS run ON run.run_id = binding.run_id
     JOIN yichen_xingshi.run_receipts AS receipt ON receipt.run_id = run.run_id
     WHERE plan.workspace_id = $1
       AND plan.status = 'running'
       AND plan.lease_id IS NOT NULL
       AND receipt.status IN ('completed', 'completed_noop')
     ORDER BY plan.cutoff_end_unix_ms, plan.priority, plan.plan_id
     FOR UPDATE OF plan";
const RESET_UNBOUND_EXPIRED_ORGANIZER_PLANS_SQL: &str =
    "UPDATE yichen_xingshi.organizer_plans AS plan
     SET status = 'pending', claimed_by = NULL, lease_id = NULL,
         lease_expires_at_unix_ms = NULL, updated_at_unix_ms = $2
     WHERE plan.workspace_id = $1 AND plan.status = 'running'
       AND plan.lease_expires_at_unix_ms <= $2
       AND NOT EXISTS (
           SELECT 1 FROM yichen_xingshi.organizer_plan_run_bindings AS binding
           WHERE binding.plan_id = plan.plan_id
             AND binding.workspace_id = plan.workspace_id
             AND binding.claim_lease_id = plan.lease_id
       )";
const ORGANIZER_SCHEDULE_PENDING_SOURCE_STATUS_FILTER: &str =
    "run.status IN ('pending', 'running')";
const SELECT_NEXT_ORGANIZER_PLAN_SQL: &str =
    "SELECT plan_id, workspace_id, task_kind, period_key, cutoff_end_unix_ms,
            due_at_unix_ms, priority, status, claimed_by, lease_id,
            lease_expires_at_unix_ms, error_code, created_at_unix_ms, updated_at_unix_ms
     FROM yichen_xingshi.organizer_plans AS candidate
     WHERE candidate.workspace_id = $1
       AND candidate.status = 'pending'
       AND candidate.due_at_unix_ms <= $2
       AND (candidate.task_kind NOT IN ('weekly', 'monthly')
            OR ($3::bigint IS NOT NULL AND candidate.cutoff_end_unix_ms > $3)
            OR EXISTS (SELECT 1 FROM yichen_xingshi.organizer_plan_run_bindings AS prior_binding
                WHERE prior_binding.workspace_id = candidate.workspace_id AND prior_binding.plan_id = candidate.plan_id))
       AND (
           candidate.task_kind <> 'monthly_backup'
           OR NOT EXISTS (
               SELECT 1
               FROM yichen_xingshi.organizer_plans AS organizer_work
               WHERE organizer_work.workspace_id = candidate.workspace_id
                 AND organizer_work.task_kind <> 'monthly_backup'
                 AND organizer_work.due_at_unix_ms <= $2
                 AND organizer_work.status NOT IN ('completed', 'completed_noop')
                 AND (organizer_work.task_kind NOT IN ('weekly', 'monthly')
                      OR ($3::bigint IS NOT NULL AND organizer_work.cutoff_end_unix_ms > $3)
                      OR EXISTS (SELECT 1 FROM yichen_xingshi.organizer_plan_run_bindings AS prior_binding
                          WHERE prior_binding.workspace_id = organizer_work.workspace_id AND prior_binding.plan_id = organizer_work.plan_id))
           )
       )
       AND NOT EXISTS (
           SELECT 1
           FROM yichen_xingshi.organizer_plans AS predecessor
           WHERE predecessor.workspace_id = candidate.workspace_id
             AND predecessor.status NOT IN ('completed', 'completed_noop')
             AND predecessor.due_at_unix_ms <= $2
             AND (predecessor.task_kind NOT IN ('weekly', 'monthly')
                  OR ($3::bigint IS NOT NULL AND predecessor.cutoff_end_unix_ms > $3)
                  OR EXISTS (SELECT 1 FROM yichen_xingshi.organizer_plan_run_bindings AS prior_binding
                      WHERE prior_binding.workspace_id = predecessor.workspace_id AND prior_binding.plan_id = predecessor.plan_id))
             AND (
                 (candidate.task_kind = 'monthly_backup'
                  AND predecessor.task_kind = 'monthly_backup')
                 OR
                 (candidate.task_kind <> 'monthly_backup'
                  AND predecessor.task_kind <> 'monthly_backup')
             )
             AND (
                 predecessor.priority < candidate.priority
                 OR (
                     predecessor.priority = candidate.priority
                     AND predecessor.cutoff_end_unix_ms < candidate.cutoff_end_unix_ms
                 )
             )
       )
     ORDER BY (candidate.task_kind = 'monthly_backup'),
              candidate.priority, candidate.cutoff_end_unix_ms,
              candidate.due_at_unix_ms, candidate.plan_id
     FOR UPDATE SKIP LOCKED
     LIMIT 1";
const READING_INCREMENT_BUSY_SQL: &str =
    "SELECT
        EXISTS (
            SELECT 1 FROM yichen_xingshi.organizer_plans AS plan
            WHERE plan.workspace_id = $1
              AND plan.task_kind <> 'monthly_backup'
              AND plan.status IN ('pending', 'running', 'blocked', 'failed')
              AND (plan.status = 'running' OR plan.due_at_unix_ms <= $2)
              AND (plan.status = 'running'
                   OR plan.task_kind NOT IN ('weekly', 'monthly')
                   OR ($3::bigint IS NOT NULL AND plan.cutoff_end_unix_ms > $3)
                   OR EXISTS (
                       SELECT 1 FROM yichen_xingshi.organizer_plan_run_bindings AS binding
                       WHERE binding.workspace_id = plan.workspace_id
                         AND binding.plan_id = plan.plan_id
                   ))
        )
        OR EXISTS (
            SELECT 1 FROM yichen_xingshi.organizer_workspace_leases
            WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
              AND expires_at_unix_ms > $2
        )
        OR EXISTS (
            SELECT 1 FROM yichen_xingshi.organizer_maintenance_leases
            WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
              AND expires_at_unix_ms > $2
        )
        OR EXISTS (
            SELECT 1 FROM yichen_xingshi.organizer_write_leases
            WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
              AND expires_at_unix_ms > $2
        )
        OR EXISTS (
            SELECT 1 FROM yichen_xingshi.reading_increment_fences
            WHERE $4 AND workspace_id = $1 AND released_at_unix_ms IS NULL
              AND expires_at_unix_ms > $2
        ) AS busy";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganizerTaskKind {
    DailyEvent,
    DailyCognitionAndTemporaryKnowledge,
    DailyRelationshipAndOrganization,
    Weekly,
    Monthly,
    Yearly,
    MonthlyBackup,
}

impl OrganizerTaskKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DailyEvent => "daily_event",
            Self::DailyCognitionAndTemporaryKnowledge => "daily_cognition_and_temporary_knowledge",
            Self::DailyRelationshipAndOrganization => "daily_relationship_and_organization",
            Self::Weekly => "weekly",
            Self::Monthly => "monthly",
            Self::Yearly => "yearly",
            Self::MonthlyBackup => "monthly_backup",
        }
    }

    pub fn parse(value: &str) -> Result<Self, XingshiFormalError> {
        match value {
            "daily_event" => Ok(Self::DailyEvent),
            "daily_cognition_and_temporary_knowledge" => {
                Ok(Self::DailyCognitionAndTemporaryKnowledge)
            }
            "daily_relationship_and_organization" => Ok(Self::DailyRelationshipAndOrganization),
            "weekly" => Ok(Self::Weekly),
            "monthly" => Ok(Self::Monthly),
            "yearly" => Ok(Self::Yearly),
            "monthly_backup" => Ok(Self::MonthlyBackup),
            _ => Err(integrity()),
        }
    }

    #[must_use]
    pub const fn priority(self) -> u8 {
        match self {
            Self::DailyEvent => 10,
            Self::DailyCognitionAndTemporaryKnowledge => 20,
            Self::DailyRelationshipAndOrganization => 30,
            Self::Weekly => 40,
            Self::Monthly => 50,
            Self::Yearly => 60,
            // A backup is maintenance, not a competing model-organizing task.
            Self::MonthlyBackup => 90,
        }
    }

    #[must_use]
    pub const fn requires_model(self) -> bool {
        !matches!(self, Self::MonthlyBackup)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganizerPlanStatus {
    Pending,
    Running,
    Blocked,
    Completed,
    CompletedNoop,
    Failed,
}

impl OrganizerPlanStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Blocked => "blocked",
            Self::Completed => "completed",
            Self::CompletedNoop => "completed_noop",
            Self::Failed => "failed",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self, XingshiFormalError> {
        match value {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "blocked" => Ok(Self::Blocked),
            "completed" => Ok(Self::Completed),
            "completed_noop" => Ok(Self::CompletedNoop),
            "failed" => Ok(Self::Failed),
            _ => Err(integrity()),
        }
    }

    #[must_use]
    pub const fn advances_progress(self) -> bool {
        matches!(self, Self::Completed | Self::CompletedNoop)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizerPlanRecord {
    pub plan_id: String,
    pub workspace_id: String,
    pub task_kind: OrganizerTaskKind,
    pub period_key: String,
    pub cutoff_end_unix_ms: u64,
    pub due_at_unix_ms: u64,
    pub priority: u8,
    pub status: OrganizerPlanStatus,
    pub claimed_by: Option<String>,
    pub lease_id: Option<String>,
    pub lease_expires_at_unix_ms: Option<u64>,
    pub error_code: Option<String>,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnsureOrganizerPlanRequest {
    pub plan_id: String,
    pub workspace_id: String,
    pub task_kind: OrganizerTaskKind,
    pub period_key: String,
    pub cutoff_end_unix_ms: u64,
    pub due_at_unix_ms: u64,
    pub now_unix_ms: u64,
}

impl EnsureOrganizerPlanRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.plan_id)?;
        validate_identifier(&self.workspace_id)?;
        validate_organizer_period_key(self.task_kind, &self.period_key)?;
        if self.cutoff_end_unix_ms == 0
            || self.due_at_unix_ms == 0
            || self.now_unix_ms == 0
            || self.due_at_unix_ms < self.cutoff_end_unix_ms
        {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizerUserActivityRequest {
    pub workspace_id: String,
    pub actor_id: String,
    pub occurred_at_unix_ms: u64,
}

impl OrganizerUserActivityRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.actor_id)?;
        if self.occurred_at_unix_ms == 0 {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimNextOrganizerPlanRequest {
    pub workspace_id: String,
    pub worker_id: String,
    pub lease_id: String,
    pub lease_duration_ms: u64,
    pub now_unix_ms: u64,
}

/// Binds a scheduled formal run to the exact organizer claim that created it.
/// The binding is immutable: reconciliation may only consume the run receipt
/// through this lease-scoped record, never through a later period head.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindOrganizerPlanRunRequest {
    pub plan_id: String,
    pub workspace_id: String,
    pub worker_id: String,
    pub lease_id: String,
    pub run_id: String,
    pub bound_at_unix_ms: u64,
}

impl BindOrganizerPlanRunRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.plan_id)?;
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.worker_id)?;
        validate_identifier(&self.lease_id)?;
        validate_identifier(&self.run_id)?;
        if self.bound_at_unix_ms == 0 {
            return invalid();
        }
        Ok(())
    }
}

impl ClaimNextOrganizerPlanRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.worker_id)?;
        validate_identifier(&self.lease_id)?;
        if !(MIN_ORGANIZER_LEASE_MS..=MAX_ORGANIZER_LEASE_MS).contains(&self.lease_duration_ms)
            || self.now_unix_ms == 0
        {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganizerClaimDisposition {
    Claimed,
    NoEligiblePlan,
    Busy,
    WaitingForUserQuiet,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizerClaimResult {
    pub disposition: OrganizerClaimDisposition,
    pub plan: Option<OrganizerPlanRecord>,
    pub quiet_until_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizerTaskScheduleStatus {
    pub task_kind: OrganizerTaskKind,
    pub requires_model: bool,
    pub last_completed_cutoff_unix_ms: Option<u64>,
    pub next_due_at_unix_ms: Option<u64>,
    pub missing_or_pending: bool,
    pub source_marker_kind: String,
    pub last_successful_m01_cutoff_seq: Option<u64>,
    pub last_successful_organizer_input_cutoff_seq: Option<u64>,
    pub last_successful_source_manifest_sha256: Option<String>,
    pub last_successful_organizer_input_seq: Option<u64>,
    pub last_successful_memory_id: Option<String>,
    pub last_successful_memory_revision: Option<u64>,
    pub pending_source_run_id: Option<String>,
    pub pending_m01_cutoff_seq: Option<u64>,
    pub pending_organizer_input_cutoff_seq: Option<u64>,
    pub pending_source_manifest_sha256: Option<String>,
    pub pending_plan_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_plan_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_updated_at_unix_ms: Option<u64>,
    pub backup_last_change_seq: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizerScheduleStatus {
    pub schema_version: u32,
    pub workspace_id: String,
    pub observed_at_unix_ms: u64,
    pub task_statuses: Vec<OrganizerTaskScheduleStatus>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteOrganizerPlanRequest {
    pub plan_id: String,
    pub workspace_id: String,
    pub worker_id: String,
    pub lease_id: String,
    pub status: OrganizerPlanStatus,
    pub receipt_id: String,
    pub result: Value,
    pub result_sha256: String,
    pub completed_at_unix_ms: u64,
}

impl CompleteOrganizerPlanRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.plan_id)?;
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.worker_id)?;
        validate_identifier(&self.lease_id)?;
        validate_identifier(&self.receipt_id)?;
        validate_sha256(&self.result_sha256)?;
        if !self.status.advances_progress()
            || self.completed_at_unix_ms == 0
            || !self.result.is_object()
            || json_len(&self.result)? > 262_144
        {
            return invalid();
        }
        if sha256_bytes(&canonical_value_bytes(&self.result)?) != self.result_sha256 {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailOrganizerPlanRequest {
    pub plan_id: String,
    pub workspace_id: String,
    pub worker_id: String,
    pub lease_id: String,
    pub receipt_id: String,
    pub error_code: String,
    pub failed_at_unix_ms: u64,
}

/// Explicitly reopens one failed organizer plan without changing period
/// progress. The expected failure identity makes an operator's recovery
/// decision stale-safe when another recovery or settlement has already won.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoverFailedOrganizerPlanRequest {
    pub plan_id: String,
    pub workspace_id: String,
    pub expected_error_code: String,
    pub expected_updated_at_unix_ms: u64,
    pub recovered_at_unix_ms: u64,
}

impl RecoverFailedOrganizerPlanRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.plan_id)?;
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.expected_error_code)?;
        if self.expected_updated_at_unix_ms == 0
            || self.recovered_at_unix_ms <= self.expected_updated_at_unix_ms
        {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoverFailedOrganizerPlanResult {
    pub plan: OrganizerPlanRecord,
}

impl FailOrganizerPlanRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.plan_id)?;
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.worker_id)?;
        validate_identifier(&self.lease_id)?;
        validate_identifier(&self.receipt_id)?;
        validate_identifier(&self.error_code)?;
        if self.failed_at_unix_ms == 0 {
            return invalid();
        }
        Ok(())
    }
}

/// Settles the organizer claim bound to a formal run whose terminal outcome
/// is blocked, failed, or cancelled. These outcomes use the existing `failed`
/// organizer-plan state: neither outcome advances period progress.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettleFormalOrganizerPlanRequest {
    pub workspace_id: String,
    pub run_id: String,
    pub status: FormalRunStatus,
    pub error_code: String,
    pub settled_at_unix_ms: u64,
}

impl SettleFormalOrganizerPlanRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.run_id)?;
        validate_identifier(&self.error_code)?;
        if self.settled_at_unix_ms == 0 {
            return invalid();
        }
        terminal_organizer_plan_status(self.status).map(|_| ())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganizerWriteScope {
    FormalMemory,
    Event,
    Cognition,
    TemporaryKnowledge,
    Relationship,
    Organization,
    Journal,
    SystemLog,
}

impl OrganizerWriteScope {
    const fn as_str(self) -> &'static str {
        match self {
            Self::FormalMemory => "formal_memory",
            Self::Event => "event",
            Self::Cognition => "cognition",
            Self::TemporaryKnowledge => "temporary_knowledge",
            Self::Relationship => "relationship",
            Self::Organization => "organization",
            Self::Journal => "journal",
            Self::SystemLog => "system_log",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizerWriteLeaseRequest {
    pub workspace_id: String,
    pub lease_id: String,
    pub holder_id: String,
    pub scope: OrganizerWriteScope,
    pub lease_duration_ms: u64,
    pub now_unix_ms: u64,
}

impl OrganizerWriteLeaseRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.lease_id)?;
        validate_identifier(&self.holder_id)?;
        if self.scope == OrganizerWriteScope::SystemLog
            || !(MIN_ORGANIZER_LEASE_MS..=MAX_ORGANIZER_LEASE_MS).contains(&self.lease_duration_ms)
            || self.now_unix_ms == 0
        {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganizerWriteLeaseRecord {
    pub workspace_id: String,
    pub lease_id: String,
    pub holder_id: String,
    pub scope: OrganizerWriteScope,
    pub acquired_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
    pub released_at_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseOrganizerWriteLeaseRequest {
    pub workspace_id: String,
    pub lease_id: String,
    pub holder_id: String,
    pub released_at_unix_ms: u64,
}

impl ReleaseOrganizerWriteLeaseRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.lease_id)?;
        validate_identifier(&self.holder_id)?;
        if self.released_at_unix_ms == 0 {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadingIncrementFenceRequest {
    pub workspace_id: String,
    pub fence_id: String,
    pub holder_id: String,
    pub lease_duration_ms: u64,
    pub now_unix_ms: u64,
}

impl ReadingIncrementFenceRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.fence_id)?;
        validate_identifier(&self.holder_id)?;
        if !(MIN_ORGANIZER_LEASE_MS..=MAX_ORGANIZER_LEASE_MS).contains(&self.lease_duration_ms)
            || self.now_unix_ms == 0
        {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadingIncrementFenceDisposition {
    Acquired,
    Busy,
    WaitingForUserQuiet,
    HistoryChanged,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadingIncrementFenceResult {
    pub disposition: ReadingIncrementFenceDisposition,
    pub quiet_until_unix_ms: Option<u64>,
    pub expires_at_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseReadingIncrementFenceRequest {
    pub workspace_id: String,
    pub fence_id: String,
    pub holder_id: String,
    pub released_at_unix_ms: u64,
}

/// A single, short-lived reading-increment operation. The fence is acquired
/// before the snapshot and released by the same call, so callers cannot leave
/// a formal-memory write freeze behind after an exception or an abandoned
/// request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadingIncrementSnapshotRequest {
    pub workspace_id: String,
    pub fence_id: String,
    pub holder_id: String,
    pub lease_duration_ms: u64,
    /// Owner-issued generation belongs to the cursor. Only a zero-cursor first
    /// read may omit it; old nonzero checkpoints must not bind to a new history.
    #[serde(default)]
    pub history_generation: Option<u64>,
    /// The last M01 sequence fully consumed by the reader. The returned
    /// cursor advances only across M01 experiences that are present as
    /// complete formal-memory records.
    pub after_origin_m01_seq: u64,
    pub max_records: u32,
    pub max_output_bytes: u32,
    pub now_unix_ms: u64,
}

impl ReadingIncrementSnapshotRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        ReadingIncrementFenceRequest {
            workspace_id: self.workspace_id.clone(),
            fence_id: self.fence_id.clone(),
            holder_id: self.holder_id.clone(),
            lease_duration_ms: self.lease_duration_ms,
            now_unix_ms: self.now_unix_ms,
        }
        .validate()?;
        if !(1..=50).contains(&self.max_records)
            || !(MAX_TEXT_BYTES as u32..=1_048_576).contains(&self.max_output_bytes)
        {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadingIncrementSnapshotResult {
    pub disposition: ReadingIncrementFenceDisposition,
    pub quiet_until_unix_ms: Option<u64>,
    pub expires_at_unix_ms: Option<u64>,
    pub history_generation: Option<u64>,
    pub highest_contiguous_origin_m01_seq: Option<u64>,
    pub records: Vec<Value>,
    pub next_after_origin_m01_seq: Option<u64>,
    pub output_bytes: Option<u32>,
    pub truncated: bool,
}

impl ReleaseReadingIncrementFenceRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.fence_id)?;
        validate_identifier(&self.holder_id)?;
        if self.released_at_unix_ms == 0 {
            return invalid();
        }
        Ok(())
    }
}

/// The stable seven-zone memory representation. These zones are a lossless
/// projection of one immutable M01 `FinalStandardInformation`; they are not a
/// summary and must never infer a relation or identity that the source did not
/// contain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryPathZone {
    pub ingress_domain: String,
    pub stable_endpoint: String,
    pub activity_scope: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemorySourceIdentityZone {
    pub actor: Value,
    pub source: Value,
    pub identity_snapshot: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormalMemoryStatusState {
    Complete,
    Partial,
    Conflict,
    Damaged,
}

impl FormalMemoryStatusState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Conflict => "conflict",
            Self::Damaged => "damaged",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self, XingshiFormalError> {
        match value {
            "complete" => Ok(Self::Complete),
            "partial" => Ok(Self::Partial),
            "conflict" => Ok(Self::Conflict),
            "damaged" => Ok(Self::Damaged),
            _ => Err(integrity()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryStatusZone {
    pub state: FormalMemoryStatusState,
    pub objective_report: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryZones {
    pub zone_schema_version: u32,
    pub canonical_memory_id: String,
    pub path: FormalMemoryPathZone,
    pub memory_type: String,
    pub source_identity: FormalMemorySourceIdentityZone,
    pub body_parts: Vec<Value>,
    pub relations: Vec<Value>,
    pub memory_status: FormalMemoryStatusZone,
}

impl FormalMemoryZones {
    pub(crate) fn validate(&self) -> Result<(), XingshiFormalError> {
        if self.zone_schema_version != FORMAL_MEMORY_ZONE_SCHEMA_VERSION {
            return invalid();
        }
        validate_canonical_memory_id(&self.canonical_memory_id)?;
        for value in [
            self.path.ingress_domain.as_str(),
            self.path.stable_endpoint.as_str(),
            self.path.activity_scope.as_str(),
            self.memory_type.as_str(),
        ] {
            validate_text(value, false, 1_024)?;
        }
        let mut memory_type_parts = self.memory_type.split('.');
        if !matches!(
            (memory_type_parts.next(), memory_type_parts.next(), memory_type_parts.next()),
            (Some(direction), Some(category), None) if !direction.is_empty() && !category.is_empty()
        ) {
            return invalid();
        }
        if !self.source_identity.actor.is_object()
            || !self.source_identity.source.is_object()
            || self.body_parts.is_empty()
            || self.body_parts.iter().any(|part| !part.is_object())
            || self.relations.iter().any(|relation| !relation.is_object())
            || (self.memory_status.state == FormalMemoryStatusState::Complete
                && self.memory_status.objective_report.is_some())
            || (self.memory_status.state != FormalMemoryStatusState::Complete
                && !self
                    .memory_status
                    .objective_report
                    .as_ref()
                    .is_some_and(Value::is_object))
            || canonical_value_bytes(&serde_json::to_value(self).map_err(|_| invalid_error())?)?
                .len()
                > MAX_FORMAL_MEMORY_LOGICAL_BYTES
        {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryOrganizerInput {
    pub input_schema_version: u32,
    pub input_revision: u64,
    pub canonical_memory_id: String,
    pub origin_m01_seq: u64,
    pub information_id: String,
    pub final_hash: String,
    pub journal_content_hash: String,
    pub final_standard_information: Value,
    pub zones: FormalMemoryZones,
    pub renderer_version: String,
    pub projection_version: String,
    pub input_sha256: String,
}

pub(crate) fn organizer_input_storage_value(
    input: &FormalMemoryOrganizerInput,
) -> Result<Value, XingshiFormalError> {
    let mut value = serde_json::to_value(input).map_err(|_| integrity())?;
    value
        .as_object_mut()
        .ok_or_else(integrity)?
        .remove("final_standard_information");
    Ok(value)
}

pub(crate) fn organizer_input_from_storage(
    mut value: Value,
    final_standard_information: Value,
) -> Result<FormalMemoryOrganizerInput, XingshiFormalError> {
    value.as_object_mut().ok_or_else(integrity)?.insert(
        "final_standard_information".to_owned(),
        final_standard_information,
    );
    serde_json::from_value(value).map_err(|_| integrity())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryInitialRevision {
    pub revision_schema_version: u32,
    pub canonical_memory_id: String,
    pub revision: u64,
    pub organizer_input_revision: u64,
    pub organizer_input_sha256: String,
    pub zones_sha256: String,
    pub created_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintenance: Option<FormalMemoryMaintenanceMetadata>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryMaintenanceMetadata {
    pub action: String,
    pub actor_person_id: String,
    pub reason: String,
    pub reauth_receipt_id: String,
    pub reauth_purpose: String,
    pub credential_revision: u64,
    pub candidate_sha256: String,
    #[serde(default)]
    pub authentication_source: crate::formal_memory_maintenance::PrivilegedReauthAuthenticationSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemorySourceReceipt {
    pub receipt_schema_version: u32,
    pub canonical_memory_id: String,
    pub workspace_id: String,
    pub origin_m01_seq: u64,
    pub information_id: String,
    pub final_hash: String,
    pub journal_content_hash: String,
    pub received_at_unix_ms: u64,
    pub receipt_sha256: String,
}

/// Owner-side proof that one immutable M01 information item has reached the
/// formal-memory store and is covered by its contiguous source watermark.
/// Recovery uses this receipt to acknowledge an existing M01 source item; it
/// never creates a second memory source from the recovery cache.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryRecoveryReadbackReceipt {
    pub receipt_schema_version: u32,
    pub workspace_id: String,
    pub information_id: String,
    pub final_hash: String,
    pub journal_content_hash: String,
    pub origin_m01_seq: u64,
    pub canonical_memory_id: String,
    pub formal_revision: u64,
    pub source_receipt_sha256: String,
    pub highest_contiguous_origin_m01_seq: u64,
    pub readback_sha256: String,
}

/// Exact committed audit-only origin proof. This is not a formal-memory
/// recovery receipt or permission to delete any source or reader reference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditOnlyConsumptionReadbackReceipt {
    pub receipt_schema_version: u32,
    pub workspace_id: String,
    pub information_id: String,
    pub origin_m01_seq: u64,
    pub final_hash: String,
    pub journal_content_hash: String,
    pub audit_job_id: String,
    pub ingested_at_unix_ms: u64,
    pub highest_contiguous_origin_m01_seq: u64,
    pub readback_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditOnlyOriginCandidate {
    pub information_id: String,
    pub origin_m01_seq: u64,
}

/// One immutable M01 journal entry carrying the complete
/// `FinalStandardInformation` snapshot. The source snapshot is immutable and
/// complete; any UI preview is derived later and is never a prompt source.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryM01PageEntry {
    pub origin_m01_seq: u64,
    pub information_id: String,
    pub final_hash: String,
    pub journal_content_hash: String,
    pub inline_snapshot: Value,
}

impl FormalMemoryM01PageEntry {
    pub(crate) fn validate(&self) -> Result<(), XingshiFormalError> {
        if self.origin_m01_seq == 0
            || self.information_id.is_empty()
            || self.information_id.len() > 512
        {
            return invalid();
        }
        validate_hash(&self.final_hash)?;
        validate_hash(&self.journal_content_hash)?;
        validate_m01_final_standard_information(self)
    }
}

/// A page is accepted atomically. `source_cursor`/`next_source_cursor` retain
/// the M01 paging contract while the PG watermark retains only committed,
/// contiguous source sequences.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryM01PageRequest {
    pub workspace_id: String,
    pub write_lease_id: String,
    pub source_cursor: u64,
    pub next_source_cursor: u64,
    pub source_high_watermark: u64,
    pub entries: Vec<FormalMemoryM01PageEntry>,
    pub ingested_at_unix_ms: u64,
}

impl FormalMemoryM01PageRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.write_lease_id)?;
        if self.entries.len() > 50
            || self.ingested_at_unix_ms == 0
            || self.next_source_cursor < self.source_cursor
            || self.source_high_watermark < self.next_source_cursor
        {
            return invalid();
        }
        to_i64(self.source_cursor)?;
        to_i64(self.next_source_cursor)?;
        to_i64(self.source_high_watermark)?;
        if self.entries.is_empty() {
            return (self.next_source_cursor == self.source_cursor)
                .then_some(())
                .ok_or_else(invalid_error);
        }
        let mut prior = self.source_cursor;
        for entry in &self.entries {
            entry.validate()?;
            if entry.origin_m01_seq != prior.checked_add(1).ok_or_else(invalid_error)? {
                return invalid();
            }
            prior = entry.origin_m01_seq;
        }
        (self.next_source_cursor == prior)
            .then_some(())
            .ok_or_else(invalid_error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalMemoryM01IngestResult {
    /// Total formal-memory destinations committed from this page.
    pub inserted_count: u32,
    pub formal_memory_inserted_count: u32,
    pub duplicate_count: u32,
    pub canonical_memory_ids: Vec<String>,
    pub highest_contiguous_origin_m01_seq: u64,
    pub source_high_watermark: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemporaryKnowledgeWriteRequest {
    pub workspace_id: String,
    pub knowledge_id: String,
    pub content: String,
    pub source_refs: Vec<String>,
    pub recorded_at_unix_ms: u64,
    pub write_lease_id: String,
    pub created_at_unix_ms: u64,
}

impl TemporaryKnowledgeWriteRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.knowledge_id)?;
        validate_identifier(&self.write_lease_id)?;
        validate_text(&self.content, false, 65_536)?;
        if self.recorded_at_unix_ms == 0 || self.created_at_unix_ms == 0 {
            return invalid();
        }
        if self.source_refs.is_empty() {
            return invalid();
        }
        for value in &self.source_refs {
            validate_identifier(value)?;
        }
        Ok(())
    }
}

impl PostgresXingshiFormalStore {
    pub fn peek_next_organizer_plan(
        &self,
        workspace_id: &str,
        now_unix_ms: u64,
    ) -> Result<OrganizerClaimResult, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        if now_unix_ms == 0 {
            return invalid();
        }
        let now = to_i64(now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, workspace_id)?;
        cleanup_expired_organizer_state(&mut transaction, workspace_id, now)?;
        let busy = transaction
            .query_opt(
                "SELECT 1 FROM yichen_xingshi.organizer_workspace_leases
                 WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
                   AND expires_at_unix_ms > $2
                 UNION ALL
                 SELECT 1 FROM yichen_xingshi.organizer_maintenance_leases
                 WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
                   AND expires_at_unix_ms > $2
                 UNION ALL
                 SELECT 1 FROM yichen_xingshi.reading_increment_fences
                 WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
                   AND expires_at_unix_ms > $2
                 LIMIT 1",
                &[&workspace_id, &now],
            )
            .map_err(storage)?
            .is_some();
        if busy {
            transaction.commit().map_err(storage)?;
            return Ok(OrganizerClaimResult {
                disposition: OrganizerClaimDisposition::Busy,
                plan: None,
                quiet_until_unix_ms: None,
            });
        }
        let row = select_next_organizer_plan(&mut transaction, workspace_id, now)?;
        if let Some(row) = row.as_ref()
            && row_value::<String>(row, "task_kind")? != "monthly_backup"
        {
            let quiet_until = organizer_quiet_until(
                &mut transaction,
                workspace_id,
                to_u64(row_value::<i64>(row, "due_at_unix_ms")?)?,
            )?;
            if quiet_until.is_some_and(|until| until > now_unix_ms) {
                transaction.commit().map_err(storage)?;
                return Ok(OrganizerClaimResult {
                    disposition: OrganizerClaimDisposition::WaitingForUserQuiet,
                    plan: None,
                    quiet_until_unix_ms: quiet_until,
                });
            }
        }
        transaction.commit().map_err(storage)?;
        Ok(match row {
            Some(row) => OrganizerClaimResult {
                disposition: OrganizerClaimDisposition::Claimed,
                plan: Some(row_to_plan(&row)?),
                quiet_until_unix_ms: None,
            },
            None => OrganizerClaimResult {
                disposition: OrganizerClaimDisposition::NoEligiblePlan,
                plan: None,
                quiet_until_unix_ms: None,
            },
        })
    }

    pub fn record_organizer_user_activity(
        &self,
        request: OrganizerUserActivityRequest,
    ) -> Result<(), XingshiFormalError> {
        request.validate()?;
        let occurred = to_i64(request.occurred_at_unix_ms)?;
        self.client()?
            .execute(
                "INSERT INTO yichen_xingshi.organizer_user_activity
                    (workspace_id, last_user_interaction_at_unix_ms, actor_id, updated_at_unix_ms)
                 VALUES ($1, $2, $3, $2)
                 ON CONFLICT (workspace_id) DO UPDATE
                 SET last_user_interaction_at_unix_ms = GREATEST(
                        yichen_xingshi.organizer_user_activity.last_user_interaction_at_unix_ms,
                        EXCLUDED.last_user_interaction_at_unix_ms
                     ),
                     actor_id = CASE
                        WHEN EXCLUDED.last_user_interaction_at_unix_ms >=
                             yichen_xingshi.organizer_user_activity.last_user_interaction_at_unix_ms
                        THEN EXCLUDED.actor_id
                        ELSE yichen_xingshi.organizer_user_activity.actor_id
                     END,
                     updated_at_unix_ms = GREATEST(
                        yichen_xingshi.organizer_user_activity.updated_at_unix_ms,
                        EXCLUDED.updated_at_unix_ms
                     )",
                &[&request.workspace_id, &occurred, &request.actor_id],
            )
            .map_err(storage)?;
        Ok(())
    }

    pub fn ensure_organizer_plan(
        &self,
        request: EnsureOrganizerPlanRequest,
    ) -> Result<OrganizerPlanRecord, XingshiFormalError> {
        request.validate()?;
        let cutoff = to_i64(request.cutoff_end_unix_ms)?;
        let due = to_i64(request.due_at_unix_ms)?;
        let now = to_i64(request.now_unix_ms)?;
        let priority = i16::from(request.task_kind.priority());
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, &request.workspace_id)?;
        if matches!(request.task_kind, OrganizerTaskKind::Weekly | OrganizerTaskKind::Monthly) {
            let exists = transaction.query_opt(
                "SELECT 1 FROM yichen_xingshi.organizer_plans
                 WHERE workspace_id=$1 AND task_kind=$2 AND period_key=$3",
                &[&request.workspace_id, &request.task_kind.as_str(), &request.period_key],
            ).map_err(storage)?.is_some();
            if !exists {
                let timezone: String = transaction.query_opt(
                    "SELECT timezone_name FROM yichen_xingshi.formal_settings WHERE workspace_id=$1",
                    &[&request.workspace_id],
                ).map_err(storage)?.ok_or_else(invalid_error)?.get(0);
                let formal_kind = if request.task_kind == OrganizerTaskKind::Weekly {
                    FormalTaskKind::WeeklyJournal
                } else { FormalTaskKind::MonthlyJournal };
                let first = crate::first_formal_memory_at_unix_ms(&mut transaction, &request.workspace_id)?;
                if let Some(code) = crate::journal_initial_period_rejection(
                    formal_kind, &request.period_key, first, &timezone, None,
                )? {
                    return Err(XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::InvalidTransition, code));
                }
                if crate::journal_period_window_unix_ms(formal_kind, &request.period_key, &timezone)?.1
                    != request.cutoff_end_unix_ms
                {
                    return invalid();
                }
            }
        }
        if request.task_kind == OrganizerTaskKind::Yearly {
            let timezone: String = transaction.query_opt(
                "SELECT timezone_name FROM yichen_xingshi.formal_settings WHERE workspace_id=$1",
                &[&request.workspace_id]).map_err(storage)?.ok_or_else(invalid_error)?.get(0);
            let window = crate::source::yearly_journal_plan_window(&request.period_key, &timezone,
                request.cutoff_end_unix_ms, request.due_at_unix_ms)?;
            let effective = crate::source::yearly_journal_effective_period_key(&request.period_key,
                &timezone, window.0, window.1)?;
            let rows = transaction.query(
                "SELECT plan_id, workspace_id, task_kind, period_key, cutoff_end_unix_ms,
                        due_at_unix_ms, priority, status, claimed_by, lease_id,
                        lease_expires_at_unix_ms, error_code, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.organizer_plans
                 WHERE workspace_id=$1 AND task_kind='yearly' AND cutoff_end_unix_ms=$2 AND due_at_unix_ms=$3
                 ORDER BY plan_id LIMIT 2 FOR UPDATE",
                &[&request.workspace_id, &cutoff, &due]).map_err(storage)?;
            if rows.len() > 1 { return Err(conflict()); }
            if let Some(row) = rows.first() {
                let existing = row_to_plan(row)?;
                let old_window = crate::source::yearly_journal_plan_window(&existing.period_key,
                    &timezone, existing.cutoff_end_unix_ms, existing.due_at_unix_ms)?;
                if existing.priority != request.task_kind.priority()
                    || crate::source::yearly_journal_effective_period_key(&existing.period_key,
                        &timezone, old_window.0, old_window.1)? != effective
                { return Err(conflict()); }
                transaction.commit().map_err(storage)?;
                return Ok(existing);
            }
        }
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.organizer_plans
                    (plan_id, workspace_id, task_kind, period_key, cutoff_end_unix_ms,
                     due_at_unix_ms, priority, status, claimed_by, lease_id,
                     lease_expires_at_unix_ms, error_code, created_at_unix_ms, updated_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, 'pending', NULL, NULL, NULL, NULL, $8, $8)
                 ON CONFLICT (workspace_id, task_kind, period_key) DO NOTHING",
                &[
                    &request.plan_id,
                    &request.workspace_id,
                    &request.task_kind.as_str(),
                    &request.period_key,
                    &cutoff,
                    &due,
                    &priority,
                    &now,
                ],
            )
            .map_err(storage)?;
        let row = transaction
            .query_one(
                "SELECT plan_id, workspace_id, task_kind, period_key, cutoff_end_unix_ms,
                        due_at_unix_ms, priority, status, claimed_by, lease_id,
                        lease_expires_at_unix_ms, error_code, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.organizer_plans
                 WHERE workspace_id = $1 AND task_kind = $2 AND period_key = $3
                 FOR UPDATE",
                &[
                    &request.workspace_id,
                    &request.task_kind.as_str(),
                    &request.period_key,
                ],
            )
            .map_err(storage)?;
        let existing = row_to_plan(&row)?;
        if existing.plan_id != request.plan_id
            || existing.cutoff_end_unix_ms != request.cutoff_end_unix_ms
            || existing.due_at_unix_ms != request.due_at_unix_ms
            || existing.priority != request.task_kind.priority()
        {
            return Err(conflict());
        }
        transaction.commit().map_err(storage)?;
        Ok(existing)
    }

    /// Journals fill missing periods independently; neither they nor maintenance
    /// plans may move this cursor past missing daily or yearly work.
    pub fn latest_organizer_plan_for_reconciliation(
        &self,
        workspace_id: &str,
    ) -> Result<Option<OrganizerPlanRecord>, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        self.client()?
            .query_opt(
                "SELECT plan_id, workspace_id, task_kind, period_key,
                        cutoff_end_unix_ms, due_at_unix_ms, priority, status,
                        claimed_by, lease_id, lease_expires_at_unix_ms,
                        error_code, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.organizer_plans
                 WHERE workspace_id = $1 AND task_kind NOT IN ('weekly', 'monthly', 'monthly_backup')
                 ORDER BY cutoff_end_unix_ms DESC, priority DESC,
                          due_at_unix_ms DESC, period_key DESC
                 LIMIT 1",
                &[&workspace_id],
            )
            .map_err(storage)?
            .as_ref()
            .map(row_to_plan)
            .transpose()
    }

    /// Returns only missing calendar keys. Existing rows, including old failed
    /// plans, remain owned by their original lifecycle rather than being reset.
    pub fn missing_organizer_journal_periods(
        &self,
        workspace_id: &str,
        task_kind: OrganizerTaskKind,
        ordered_period_keys: &[String],
        limit: u32,
    ) -> Result<Vec<String>, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        if !matches!(task_kind, OrganizerTaskKind::Weekly | OrganizerTaskKind::Monthly)
            || !(1..=4_096).contains(&limit)
        {
            return invalid();
        }
        if ordered_period_keys.is_empty() { return Ok(Vec::new()); }
        for key in ordered_period_keys { validate_organizer_period_key(task_kind, key)?; }
        let mut client = self.client_for_read()?;
        client.query(
            "SELECT generated.period_key
             FROM unnest($3::text[]) WITH ORDINALITY AS generated(period_key, ordinal)
             LEFT JOIN yichen_xingshi.organizer_plans AS existing
               ON existing.workspace_id=$1 AND existing.task_kind=$2 AND existing.period_key=generated.period_key
             WHERE existing.plan_id IS NULL
             ORDER BY generated.ordinal LIMIT $4",
            &[&workspace_id, &task_kind.as_str(), &ordered_period_keys, &i64::from(limit)],
        ).map_err(storage).map(|rows| rows.into_iter().map(|row| row.get(0)).collect())
    }

    /// Independent durable cursor for non-LLM maintenance reconciliation.
    pub fn latest_organizer_maintenance_plan_for_reconciliation(
        &self,
        workspace_id: &str,
    ) -> Result<Option<OrganizerPlanRecord>, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        self.client()?
            .query_opt(
                "SELECT plan_id, workspace_id, task_kind, period_key,
                        cutoff_end_unix_ms, due_at_unix_ms, priority, status,
                        claimed_by, lease_id, lease_expires_at_unix_ms,
                        error_code, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.organizer_plans
                 WHERE workspace_id = $1 AND task_kind = 'monthly_backup'
                 ORDER BY cutoff_end_unix_ms DESC, priority DESC,
                          due_at_unix_ms DESC, period_key DESC
                 LIMIT 1",
                &[&workspace_id],
            )
            .map_err(storage)?
            .as_ref()
            .map(row_to_plan)
            .transpose()
    }

    /// Versioned read-only schedule truth for the organizer timeline. Pending
    /// journals follow the current memory origin; completed history and owned
    /// recovery remain visible without UI-side synthetic schedule state.
    pub fn organizer_schedule_status(
        &self,
        workspace_id: &str,
        observed_at_unix_ms: u64,
    ) -> Result<OrganizerScheduleStatus, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        if observed_at_unix_ms == 0 {
            return invalid();
        }
        let mut client = self.client()?;
        let first = crate::first_formal_memory_at_unix_ms(&mut *client, workspace_id)?
            .map(to_i64)
            .transpose()?;
        let rows = client
            .query(
                &format!(
                    "SELECT kind.task_kind,
                        max(plan.cutoff_end_unix_ms) FILTER (
                            WHERE plan.status IN ('completed', 'completed_noop')
                        ) AS last_completed_cutoff_unix_ms,
                        min(plan.due_at_unix_ms) FILTER (
                            WHERE plan.status NOT IN ('completed', 'completed_noop')
                        ) AS next_due_at_unix_ms,
                        (count(plan.plan_id) = 0
                         AND (kind.task_kind NOT IN ('weekly', 'monthly') OR $2::bigint IS NOT NULL))
                        OR pending_source.run_id IS NOT NULL OR COALESCE(bool_or(
                            plan.status NOT IN ('completed', 'completed_noop')
                        ), false) AS missing_or_pending,
                        count(plan.plan_id) FILTER (
                            WHERE plan.status NOT IN ('completed', 'completed_noop')
                        ) AS pending_plan_count,
                        progress.m01_cutoff_seq,
                        progress.organizer_input_cutoff_seq,
                        progress.source_manifest_sha256,
                        progress.last_organizer_input_seq,
                        progress.last_memory_id,
                        progress.last_memory_revision,
                        pending_source.run_id AS pending_source_run_id,
                        pending_source.m01_cutoff_seq AS pending_m01_cutoff_seq,
                        pending_source.organizer_input_cutoff_seq AS pending_organizer_input_cutoff_seq,
                        pending_source.manifest_sha256 AS pending_source_manifest_sha256,
                        failed_plan.plan_id AS failed_plan_id,
                        failed_plan.error_code AS failed_error_code,
                        failed_plan.updated_at_unix_ms AS failed_updated_at_unix_ms,
                        backup_cursor.last_change_seq AS backup_last_change_seq
                 FROM (VALUES
                    (10, 'daily_event', 'daily_event'),
                    (20, 'daily_cognition_and_temporary_knowledge', 'daily_cognition_and_temporary_knowledge'),
                    (30, 'daily_relationship_and_organization', 'daily_relationship_and_organization'),
                    (40, 'weekly', 'weekly_journal'),
                    (50, 'monthly', 'monthly_journal'),
                    (60, 'yearly', 'yearly_journal'),
                    (90, 'monthly_backup', 'monthly_backup')
                 ) AS kind(sort_order, task_kind, formal_task_kind)
                 LEFT JOIN yichen_xingshi.organizer_plans AS plan
                   ON plan.workspace_id = $1
                  AND plan.task_kind = kind.task_kind
                  AND (plan.status IN ('completed', 'completed_noop', 'running')
                       OR plan.task_kind NOT IN ('weekly', 'monthly')
                       OR ($2::bigint IS NOT NULL AND plan.cutoff_end_unix_ms > $2)
                       OR EXISTS (
                           SELECT 1 FROM yichen_xingshi.organizer_plan_run_bindings AS binding
                           WHERE binding.workspace_id = plan.workspace_id AND binding.plan_id = plan.plan_id
                       ))
                 LEFT JOIN LATERAL (
                    SELECT m01_cutoff_seq, organizer_input_cutoff_seq,
                           manifest_sha256 AS source_manifest_sha256,
                           last_organizer_input_seq,
                           last_memory_id, last_memory_revision
                    FROM yichen_xingshi.formal_run_source_activations
                    WHERE workspace_id = $1 AND task_kind = kind.formal_task_kind
                      AND status IN ('completed', 'completed_noop')
                    ORDER BY activated_at_unix_ms DESC, run_id DESC
                    LIMIT 1
                 ) AS progress ON true
                 LEFT JOIN LATERAL (
                    SELECT run.run_id, manifest.m01_cutoff_seq,
                           manifest.organizer_input_cutoff_seq,
                           COALESCE(manifest.manifest_sha256, run.source_fingerprint_sha256)
                               AS manifest_sha256
                    FROM yichen_xingshi.formal_runs AS run
                    LEFT JOIN yichen_xingshi.formal_run_input_manifests AS manifest
                      ON manifest.run_id = run.run_id
                    WHERE run.workspace_id = $1
                      AND run.task_kind = kind.formal_task_kind
                       AND {ORGANIZER_SCHEDULE_PENDING_SOURCE_STATUS_FILTER}
                    ORDER BY run.updated_at_unix_ms DESC, run.run_id DESC
                    LIMIT 1
                 ) AS pending_source ON true
                 LEFT JOIN LATERAL (
                    SELECT failed.plan_id, failed.error_code, failed.updated_at_unix_ms
                    FROM yichen_xingshi.organizer_plans AS failed
                    WHERE failed.workspace_id = $1
                      AND failed.task_kind = kind.task_kind
                      AND failed.status = 'failed'
                      AND failed.error_code IS NOT NULL
                      AND (failed.task_kind NOT IN ('weekly', 'monthly')
                           OR ($2::bigint IS NOT NULL AND failed.cutoff_end_unix_ms > $2)
                           OR EXISTS (
                               SELECT 1 FROM yichen_xingshi.organizer_plan_run_bindings AS binding
                               WHERE binding.workspace_id = failed.workspace_id AND binding.plan_id = failed.plan_id
                           ))
                    ORDER BY failed.cutoff_end_unix_ms, failed.priority DESC,
                             failed.due_at_unix_ms, failed.period_key, failed.plan_id
                    LIMIT 1
                 ) AS failed_plan ON true
                 LEFT JOIN yichen_xingshi.incremental_backup_cursors AS backup_cursor
                   ON backup_cursor.workspace_id = $1
                  AND kind.task_kind = 'monthly_backup'
                 GROUP BY kind.sort_order, kind.task_kind,
                          progress.m01_cutoff_seq,
                          progress.organizer_input_cutoff_seq,
                          progress.source_manifest_sha256,
                          progress.last_organizer_input_seq,
                          progress.last_memory_id,
                          progress.last_memory_revision,
                          pending_source.run_id,
                          pending_source.m01_cutoff_seq,
                          pending_source.organizer_input_cutoff_seq,
                          pending_source.manifest_sha256,
                          failed_plan.plan_id,
                          failed_plan.error_code,
                          failed_plan.updated_at_unix_ms,
                          backup_cursor.last_change_seq
                 ORDER BY kind.sort_order"
                ),
                &[&workspace_id, &first],
            )
            .map_err(storage)?;
        let task_statuses = rows
            .into_iter()
            .map(|row| {
                let task_kind = OrganizerTaskKind::parse(&row_value::<String>(&row, "task_kind")?)?;
                Ok(OrganizerTaskScheduleStatus {
                    task_kind,
                    requires_model: task_kind.requires_model(),
                    last_completed_cutoff_unix_ms: row
                        .try_get::<_, Option<i64>>("last_completed_cutoff_unix_ms")
                        .map_err(|_| row_decode_integrity())?
                        .map(to_u64)
                        .transpose()?,
                    next_due_at_unix_ms: row
                        .try_get::<_, Option<i64>>("next_due_at_unix_ms")
                        .map_err(|_| row_decode_integrity())?
                        .map(to_u64)
                        .transpose()?,
                    missing_or_pending: row_value(&row, "missing_or_pending")?,
                    source_marker_kind: match task_kind {
                        OrganizerTaskKind::DailyEvent
                        | OrganizerTaskKind::DailyCognitionAndTemporaryKnowledge
                        | OrganizerTaskKind::DailyRelationshipAndOrganization => {
                            "formal_memory_input_manifest"
                        }
                        OrganizerTaskKind::Weekly => "organizer_input_manifest",
                        OrganizerTaskKind::Monthly => "weekly_journal_manifest",
                        OrganizerTaskKind::Yearly => "monthly_journal_manifest",
                        OrganizerTaskKind::MonthlyBackup => "incremental_backup_cursor",
                    }
                    .to_owned(),
                    last_successful_m01_cutoff_seq: row
                        .try_get::<_, Option<i64>>("m01_cutoff_seq")
                        .map_err(|_| row_decode_integrity())?
                        .map(to_u64)
                        .transpose()?,
                    last_successful_organizer_input_cutoff_seq: row
                        .try_get::<_, Option<i64>>("organizer_input_cutoff_seq")
                        .map_err(|_| row_decode_integrity())?
                        .map(to_u64)
                        .transpose()?,
                    last_successful_source_manifest_sha256: row_value(
                        &row,
                        "source_manifest_sha256",
                    )?,
                    last_successful_organizer_input_seq: row
                        .try_get::<_, Option<i64>>("last_organizer_input_seq")
                        .map_err(|_| row_decode_integrity())?
                        .map(to_u64)
                        .transpose()?,
                    last_successful_memory_id: row_value(&row, "last_memory_id")?,
                    last_successful_memory_revision: row
                        .try_get::<_, Option<i64>>("last_memory_revision")
                        .map_err(|_| row_decode_integrity())?
                        .map(to_u64)
                        .transpose()?,
                    pending_source_run_id: row_value(&row, "pending_source_run_id")?,
                    pending_m01_cutoff_seq: row
                        .try_get::<_, Option<i64>>("pending_m01_cutoff_seq")
                        .map_err(|_| row_decode_integrity())?
                        .map(to_u64)
                        .transpose()?,
                    pending_organizer_input_cutoff_seq: row
                        .try_get::<_, Option<i64>>("pending_organizer_input_cutoff_seq")
                        .map_err(|_| row_decode_integrity())?
                        .map(to_u64)
                        .transpose()?,
                    pending_source_manifest_sha256: row_value(
                        &row,
                        "pending_source_manifest_sha256",
                    )?,
                    pending_plan_count: to_u64(row_value(&row, "pending_plan_count")?)?,
                    failed_plan_id: row_value(&row, "failed_plan_id")?,
                    failed_error_code: row_value(&row, "failed_error_code")?,
                    failed_updated_at_unix_ms: row
                        .try_get::<_, Option<i64>>("failed_updated_at_unix_ms")
                        .map_err(|_| row_decode_integrity())?
                        .map(to_u64)
                        .transpose()?,
                    backup_last_change_seq: row
                        .try_get::<_, Option<i64>>("backup_last_change_seq")
                        .map_err(|_| row_decode_integrity())?
                        .map(to_u64)
                        .transpose()?,
                })
            })
            .collect::<Result<Vec<_>, XingshiFormalError>>()?;
        Ok(OrganizerScheduleStatus {
            schema_version: 3,
            workspace_id: workspace_id.to_owned(),
            observed_at_unix_ms,
            task_statuses,
        })
    }

    pub fn claim_next_organizer_plan(
        &self,
        request: ClaimNextOrganizerPlanRequest,
    ) -> Result<OrganizerClaimResult, XingshiFormalError> {
        request.validate()?;
        let now = to_i64(request.now_unix_ms)?;
        let expires = to_i64(
            request
                .now_unix_ms
                .checked_add(request.lease_duration_ms)
                .ok_or_else(invalid_error)?,
        )?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, &request.workspace_id)?;
        if crate::migration_memory::migration_memory_entrypoint_pending(&mut transaction, &request.workspace_id)? {
            transaction.commit().map_err(storage)?;
            return Ok(OrganizerClaimResult { disposition: OrganizerClaimDisposition::Busy, plan: None, quiet_until_unix_ms: None });
        }
        let automation_enabled = transaction
            .query_opt(
                "SELECT enabled FROM yichen_xingshi.formal_settings WHERE workspace_id = $1",
                &[&request.workspace_id],
            )
            .map_err(storage)?
            .map(|row| row_value::<bool>(&row, "enabled"))
            .transpose()?
            .unwrap_or(false);
        if !automation_enabled {
            transaction.commit().map_err(storage)?;
            return Ok(OrganizerClaimResult {
                disposition: OrganizerClaimDisposition::NoEligiblePlan,
                plan: None,
                quiet_until_unix_ms: None,
            });
        }
        cleanup_expired_organizer_state(&mut transaction, &request.workspace_id, now)?;

        let row = select_next_organizer_plan(&mut transaction, &request.workspace_id, now)?;
        let Some(row) = row else {
            transaction.commit().map_err(storage)?;
            return Ok(OrganizerClaimResult {
                disposition: OrganizerClaimDisposition::NoEligiblePlan,
                plan: None,
                quiet_until_unix_ms: None,
            });
        };
        let task_kind = OrganizerTaskKind::parse(&row_value::<String>(&row, "task_kind")?)?;
        if task_kind.requires_model() {
            let quiet_until = organizer_quiet_until(
                &mut transaction,
                &request.workspace_id,
                to_u64(row_value::<i64>(&row, "due_at_unix_ms")?)?,
            )?;
            if quiet_until.is_some_and(|until| until > request.now_unix_ms) {
                transaction.commit().map_err(storage)?;
                return Ok(OrganizerClaimResult {
                    disposition: OrganizerClaimDisposition::WaitingForUserQuiet,
                    plan: None,
                    quiet_until_unix_ms: quiet_until,
                });
            }
        }
        let conflicting_lease = transaction
            .query_one(
                "SELECT
                    EXISTS (
                        SELECT 1 FROM yichen_xingshi.organizer_workspace_leases
                        WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
                          AND expires_at_unix_ms > $2
                    ) AS workspace_busy,
                    EXISTS (
                        SELECT 1 FROM yichen_xingshi.organizer_maintenance_leases
                        WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
                          AND expires_at_unix_ms > $2
                    ) AS maintenance_busy,
                    EXISTS (
                        SELECT 1 FROM yichen_xingshi.organizer_write_leases
                        WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
                          AND expires_at_unix_ms > $2
                    ) AS write_busy,
                    EXISTS (
                        SELECT 1 FROM yichen_xingshi.reading_increment_fences
                        WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
                          AND expires_at_unix_ms > $2
                    ) AS reading_busy",
                &[&request.workspace_id, &now],
            )
            .map_err(storage)?;
        let workspace_busy = row_value::<bool>(&conflicting_lease, "workspace_busy")?;
        let maintenance_busy = row_value::<bool>(&conflicting_lease, "maintenance_busy")?;
        let write_busy = row_value::<bool>(&conflicting_lease, "write_busy")?;
        let reading_busy = row_value::<bool>(&conflicting_lease, "reading_busy")?;
        if workspace_busy
            || maintenance_busy
            || reading_busy
            || (task_kind == OrganizerTaskKind::MonthlyBackup && write_busy)
        {
            transaction.commit().map_err(storage)?;
            return Ok(OrganizerClaimResult {
                disposition: OrganizerClaimDisposition::Busy,
                plan: None,
                quiet_until_unix_ms: None,
            });
        }
        if task_kind == OrganizerTaskKind::MonthlyBackup {
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.organizer_maintenance_leases
                        (workspace_id, lease_id, holder_id, maintenance_kind,
                         acquired_at_unix_ms, expires_at_unix_ms, released_at_unix_ms)
                     VALUES ($1, $2, $3, 'monthly_backup', $4, $5, NULL)
                     ON CONFLICT (workspace_id) DO UPDATE
                     SET lease_id = EXCLUDED.lease_id,
                         holder_id = EXCLUDED.holder_id,
                         maintenance_kind = EXCLUDED.maintenance_kind,
                         acquired_at_unix_ms = EXCLUDED.acquired_at_unix_ms,
                         expires_at_unix_ms = EXCLUDED.expires_at_unix_ms,
                         released_at_unix_ms = NULL",
                    &[
                        &request.workspace_id,
                        &request.lease_id,
                        &request.worker_id,
                        &now,
                        &expires,
                    ],
                )
                .map_err(storage)?;
        } else {
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.organizer_workspace_leases
                        (workspace_id, holder_id, lease_id, acquired_at_unix_ms,
                         expires_at_unix_ms, released_at_unix_ms, revision)
                     VALUES ($1, $2, $3, $4, $5, NULL, 1)
                     ON CONFLICT (workspace_id) DO UPDATE
                     SET holder_id = EXCLUDED.holder_id,
                         lease_id = EXCLUDED.lease_id,
                         acquired_at_unix_ms = EXCLUDED.acquired_at_unix_ms,
                         expires_at_unix_ms = EXCLUDED.expires_at_unix_ms,
                         released_at_unix_ms = NULL,
                         revision = yichen_xingshi.organizer_workspace_leases.revision + 1",
                    &[
                        &request.workspace_id,
                        &request.worker_id,
                        &request.lease_id,
                        &now,
                        &expires,
                    ],
                )
                .map_err(storage)?;
        }
        let plan_id: String = row_value(&row, "plan_id")?;
        transaction
            .execute(
                "UPDATE yichen_xingshi.organizer_plans
                 SET status = 'running', claimed_by = $2, lease_id = $3,
                     lease_expires_at_unix_ms = $4, error_code = NULL, updated_at_unix_ms = $5
                 WHERE plan_id = $1",
                &[
                    &plan_id,
                    &request.worker_id,
                    &request.lease_id,
                    &expires,
                    &now,
                ],
            )
            .map_err(storage)?;
        let row = transaction
            .query_one(
                "SELECT plan_id, workspace_id, task_kind, period_key, cutoff_end_unix_ms,
                        due_at_unix_ms, priority, status, claimed_by, lease_id,
                        lease_expires_at_unix_ms, error_code, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.organizer_plans WHERE plan_id = $1",
                &[&plan_id],
            )
            .map_err(storage)?;
        transaction.commit().map_err(storage)?;
        Ok(OrganizerClaimResult {
            disposition: OrganizerClaimDisposition::Claimed,
            plan: Some(row_to_plan(&row)?),
            quiet_until_unix_ms: None,
        })
    }

    pub fn complete_organizer_plan(
        &self,
        request: CompleteOrganizerPlanRequest,
    ) -> Result<OrganizerPlanRecord, XingshiFormalError> {
        request.validate()?;
        let now = to_i64(request.completed_at_unix_ms)?;
        let result_json = serde_json::to_string(&request.result).map_err(|_| invalid_error())?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, &request.workspace_id)?;
        let row = transaction
            .query_one(
                "SELECT plan_id, workspace_id, task_kind, period_key, cutoff_end_unix_ms,
                        due_at_unix_ms, priority, status, claimed_by, lease_id,
                        lease_expires_at_unix_ms, error_code, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.organizer_plans
                 WHERE plan_id = $1 AND workspace_id = $2 FOR UPDATE",
                &[&request.plan_id, &request.workspace_id],
            )
            .map_err(storage)?;
        let current = row_to_plan(&row)?;
        if current.status.advances_progress() {
            let existing = transaction
                .query_opt(
                    "SELECT status, result_sha256, claim_lease_id
                     FROM yichen_xingshi.organizer_receipts WHERE receipt_id = $1",
                    &[&request.receipt_id],
                )
                .map_err(storage)?;
            if existing.is_some_and(|receipt| {
                receipt.get::<_, String>("status") == request.status.as_str()
                    && receipt.get::<_, String>("result_sha256") == request.result_sha256
                    && receipt.get::<_, String>("claim_lease_id") == request.lease_id
            }) {
                transaction.commit().map_err(storage)?;
                return Ok(current);
            }
            return Err(conflict());
        }
        ensure_plan_lease(
            &current,
            &request.worker_id,
            &request.lease_id,
            request.completed_at_unix_ms,
        )?;
        transaction
            .execute(
                "UPDATE yichen_xingshi.organizer_plans
                 SET status = $2, claimed_by = NULL, lease_id = NULL,
                     lease_expires_at_unix_ms = NULL, error_code = NULL, updated_at_unix_ms = $3
                 WHERE plan_id = $1",
                &[&request.plan_id, &request.status.as_str(), &now],
            )
            .map_err(storage)?;
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.organizer_receipts
                    (receipt_id, plan_id, workspace_id, claim_lease_id, task_kind, period_key,
                     status, result_json, result_sha256, completed_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, ($8::text)::jsonb, $9, $10)",
                &[
                    &request.receipt_id,
                    &request.plan_id,
                    &request.workspace_id,
                    &request.lease_id,
                    &current.task_kind.as_str(),
                    &current.period_key,
                    &request.status.as_str(),
                    &result_json,
                    &request.result_sha256,
                    &now,
                ],
            )
            .map_err(database)?;
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.organizer_period_progress
                    (workspace_id, task_kind, period_key, cutoff_end_unix_ms, status,
                     receipt_id, updated_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (workspace_id, task_kind, period_key) DO UPDATE
                 SET cutoff_end_unix_ms = EXCLUDED.cutoff_end_unix_ms,
                     status = EXCLUDED.status, receipt_id = EXCLUDED.receipt_id,
                     updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                &[
                    &request.workspace_id,
                    &current.task_kind.as_str(),
                    &current.period_key,
                    &to_i64(current.cutoff_end_unix_ms)?,
                    &request.status.as_str(),
                    &request.receipt_id,
                    &now,
                ],
            )
            .map_err(storage)?;
        release_organizer_plan_lease(
            &mut transaction,
            current.task_kind,
            &request.workspace_id,
            &request.worker_id,
            &request.lease_id,
            now,
        )?;
        let row = transaction
            .query_one(
                "SELECT plan_id, workspace_id, task_kind, period_key, cutoff_end_unix_ms,
                        due_at_unix_ms, priority, status, claimed_by, lease_id,
                        lease_expires_at_unix_ms, error_code, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.organizer_plans WHERE plan_id = $1",
                &[&request.plan_id],
            )
            .map_err(storage)?;
        transaction.commit().map_err(storage)?;
        row_to_plan(&row)
    }

    pub fn bind_organizer_plan_run(
        &self,
        request: BindOrganizerPlanRunRequest,
    ) -> Result<(), XingshiFormalError> {
        request.validate()?;
        let now = to_i64(request.bound_at_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, &request.workspace_id)?;
        let row = transaction
            .query_one(
                "SELECT plan_id, workspace_id, task_kind, period_key, cutoff_end_unix_ms,
                        due_at_unix_ms, priority, status, claimed_by, lease_id,
                        lease_expires_at_unix_ms, error_code, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.organizer_plans
                 WHERE plan_id = $1 AND workspace_id = $2 FOR UPDATE",
                &[&request.plan_id, &request.workspace_id],
            )
            .map_err(storage)?;
        let plan = row_to_plan(&row)?;
        ensure_plan_lease(
            &plan,
            &request.worker_id,
            &request.lease_id,
            request.bound_at_unix_ms,
        )?;
        let run = transaction
            .query_opt(
                "SELECT workspace_id, task_kind, period_key, timezone_name,
                        window_start_unix_ms, window_end_exclusive_unix_ms
                 FROM yichen_xingshi.formal_runs WHERE run_id = $1 FOR UPDATE",
                &[&request.run_id],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        let run_workspace: String = run.get("workspace_id");
        let run_task_kind = FormalTaskKind::parse(run.get("task_kind"))?;
        let run_period_key: String = run.get("period_key");
        let period_matches = if plan.task_kind == OrganizerTaskKind::Yearly
            && run_task_kind == FormalTaskKind::YearlyJournal
        {
            let timezone: String = run.get("timezone_name");
            let plan_window = crate::source::yearly_journal_plan_window(&plan.period_key,
                &timezone, plan.cutoff_end_unix_ms, plan.due_at_unix_ms)?;
            let run_window = (to_u64(run.get("window_start_unix_ms"))?,
                to_u64(run.get("window_end_exclusive_unix_ms"))?);
            run_window == plan_window
                && crate::source::yearly_journal_effective_period_key(&run_period_key,
                    &timezone, run_window.0, run_window.1)?
                    == crate::source::yearly_journal_effective_period_key(&plan.period_key,
                        &timezone, plan_window.0, plan_window.1)?
        } else {
            run_period_key == plan.period_key
        };
        if run_workspace != request.workspace_id
            || !period_matches
            || !organizer_task_matches_formal(plan.task_kind, run_task_kind)
        {
            return Err(conflict());
        }
        let existing = transaction
            .query_opt(
                "SELECT workspace_id, claim_lease_id, run_id
                 FROM yichen_xingshi.organizer_plan_run_bindings
                 WHERE plan_id = $1 AND claim_lease_id = $2 FOR UPDATE",
                &[&request.plan_id, &request.lease_id],
            )
            .map_err(storage)?;
        if let Some(existing) = existing {
            if existing.get::<_, String>("workspace_id") == request.workspace_id
                && existing.get::<_, String>("claim_lease_id") == request.lease_id
                && existing.get::<_, String>("run_id") == request.run_id
            {
                transaction.commit().map_err(storage)?;
                return Ok(());
            }
            return Err(conflict());
        }
        if transaction
            .query_opt(
                "SELECT 1 FROM yichen_xingshi.organizer_plan_run_bindings
                 WHERE run_id = $1 FOR UPDATE",
                &[&request.run_id],
            )
            .map_err(storage)?
            .is_some()
        {
            return Err(conflict());
        }
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.organizer_plan_run_bindings
                    (plan_id, workspace_id, claim_lease_id, run_id, created_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5)",
                &[
                    &request.plan_id,
                    &request.workspace_id,
                    &request.lease_id,
                    &request.run_id,
                    &now,
                ],
            )
            .map_err(database)?;
        transaction.commit().map_err(storage)?;
        Ok(())
    }

    pub fn fail_organizer_plan(
        &self,
        request: FailOrganizerPlanRequest,
    ) -> Result<OrganizerPlanRecord, XingshiFormalError> {
        request.validate()?;
        let now = to_i64(request.failed_at_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, &request.workspace_id)?;
        let row = transaction
            .query_one(
                "SELECT plan_id, workspace_id, task_kind, period_key, cutoff_end_unix_ms,
                        due_at_unix_ms, priority, status, claimed_by, lease_id,
                        lease_expires_at_unix_ms, error_code, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.organizer_plans
                 WHERE plan_id = $1 AND workspace_id = $2 FOR UPDATE",
                &[&request.plan_id, &request.workspace_id],
            )
            .map_err(storage)?;
        let current = row_to_plan(&row)?;
        if current.status.advances_progress() {
            return Err(conflict());
        }
        if current.status != OrganizerPlanStatus::Failed {
            ensure_plan_lease(
                &current,
                &request.worker_id,
                &request.lease_id,
                request.failed_at_unix_ms,
            )?;
        }
        let plan = settle_failed_organizer_plan_locked(
            &mut transaction,
            &current,
            Some(OrganizerFailureReceipt {
                receipt_id: &request.receipt_id,
                lease_id: &request.lease_id,
                holder_id: Some(&request.worker_id),
                release: OrganizerFailureLeaseRelease::Required,
            }),
            &request.error_code,
            now,
        )?;
        transaction.commit().map_err(storage)?;
        Ok(plan)
    }

    pub fn recover_failed_organizer_plan(
        &self,
        request: RecoverFailedOrganizerPlanRequest,
    ) -> Result<RecoverFailedOrganizerPlanResult, XingshiFormalError> {
        request.validate()?;
        let expected_updated_at = to_i64(request.expected_updated_at_unix_ms)?;
        let recovered_at = to_i64(request.recovered_at_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, &request.workspace_id)?;
        let row = transaction
            .query_opt(
                "SELECT plan_id, workspace_id, task_kind, period_key, cutoff_end_unix_ms,
                        due_at_unix_ms, priority, status, claimed_by, lease_id,
                        lease_expires_at_unix_ms, error_code, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.organizer_plans
                 WHERE plan_id = $1 AND workspace_id = $2 FOR UPDATE",
                &[&request.plan_id, &request.workspace_id],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        let current = row_to_plan(&row)?;
        if current.status != OrganizerPlanStatus::Failed
            || current.error_code.as_deref() != Some(request.expected_error_code.as_str())
            || current.updated_at_unix_ms != request.expected_updated_at_unix_ms
        {
            return Err(conflict());
        }
        let updated = transaction
            .execute(
                "UPDATE yichen_xingshi.organizer_plans
                 SET status = 'pending', claimed_by = NULL, lease_id = NULL,
                     lease_expires_at_unix_ms = NULL, error_code = NULL,
                     updated_at_unix_ms = $5
                 WHERE plan_id = $1 AND workspace_id = $2
                   AND status = 'failed' AND error_code = $3
                   AND updated_at_unix_ms = $4",
                &[
                    &request.plan_id,
                    &request.workspace_id,
                    &request.expected_error_code,
                    &expected_updated_at,
                    &recovered_at,
                ],
            )
            .map_err(storage)?;
        if updated != 1 {
            return Err(conflict());
        }
        let row = transaction
            .query_one(
                "SELECT plan_id, workspace_id, task_kind, period_key, cutoff_end_unix_ms,
                        due_at_unix_ms, priority, status, claimed_by, lease_id,
                        lease_expires_at_unix_ms, error_code, created_at_unix_ms, updated_at_unix_ms
                 FROM yichen_xingshi.organizer_plans WHERE plan_id = $1",
                &[&request.plan_id],
            )
            .map_err(storage)?;
        let plan = row_to_plan(&row)?;
        transaction.commit().map_err(storage)?;
        Ok(RecoverFailedOrganizerPlanResult { plan })
    }

    /// Settles a running organizer plan whose bound formal run has reached a
    /// terminal blocked, failed, or cancelled state. This intentionally does not require
    /// the claim lease to still be live: a formal run may finish after its
    /// organizer lease expires, but its immutable binding still identifies the
    /// claim that must be settled. A failure receipt never advances period
    /// progress, so a later eligible plan can proceed.
    pub fn settle_formal_organizer_plan(
        &self,
        request: SettleFormalOrganizerPlanRequest,
    ) -> Result<Option<OrganizerPlanRecord>, XingshiFormalError> {
        request.validate()?;
        let now = to_i64(request.settled_at_unix_ms)?;
        terminal_organizer_plan_status(request.status)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, &request.workspace_id)?;
        let row = transaction
            .query_opt(
                "SELECT plan.plan_id, plan.workspace_id, plan.task_kind, plan.period_key,
                        plan.cutoff_end_unix_ms, plan.due_at_unix_ms, plan.priority,
                        plan.status, plan.claimed_by, plan.lease_id,
                        plan.lease_expires_at_unix_ms, plan.error_code,
                        plan.created_at_unix_ms, plan.updated_at_unix_ms,
                        binding.claim_lease_id AS binding_claim_lease_id,
                        run.workspace_id AS run_workspace_id,
                        run.task_kind AS run_task_kind,
                        run.period_key AS run_period_key,
                        run.status AS run_status
                 FROM yichen_xingshi.organizer_plan_run_bindings AS binding
                 JOIN yichen_xingshi.organizer_plans AS plan
                   ON plan.plan_id = binding.plan_id
                  AND plan.workspace_id = binding.workspace_id
                 JOIN yichen_xingshi.formal_runs AS run
                   ON run.run_id = binding.run_id
                 WHERE binding.workspace_id = $1 AND binding.run_id = $2
                 FOR UPDATE OF plan, run",
                &[&request.workspace_id, &request.run_id],
            )
            .map_err(storage)?;
        let Some(row) = row else {
            transaction.commit().map_err(storage)?;
            return Ok(None);
        };
        let current = row_to_plan(&row)?;
        let binding_claim_lease_id: String = row_value(&row, "binding_claim_lease_id")?;
        let run_workspace_id: String = row_value(&row, "run_workspace_id")?;
        let run_task_kind = FormalTaskKind::parse(&row_value::<String>(&row, "run_task_kind")?)?;
        let run_period_key: String = row_value(&row, "run_period_key")?;
        let run_status = FormalRunStatus::parse(&row_value::<String>(&row, "run_status")?)?;
        if run_status != request.status
            || run_workspace_id != request.workspace_id
            || run_period_key != current.period_key
            || !organizer_task_matches_formal(current.task_kind, run_task_kind)
        {
            return Err(conflict());
        }

        let receipt_id =
            organizer_formal_receipt_id(&current.plan_id, &binding_claim_lease_id, &request.run_id);
        let holder_id = current.claimed_by.as_deref();
        let plan = settle_failed_organizer_plan_locked(
            &mut transaction,
            &current,
            Some(OrganizerFailureReceipt {
                receipt_id: &receipt_id,
                lease_id: &binding_claim_lease_id,
                holder_id,
                release: OrganizerFailureLeaseRelease::FormalTerminal,
            }),
            &request.error_code,
            now,
        )?;
        transaction.commit().map_err(storage)?;
        Ok(Some(plan))
    }

    pub fn acquire_organizer_write_lease(
        &self,
        request: OrganizerWriteLeaseRequest,
    ) -> Result<Option<OrganizerWriteLeaseRecord>, XingshiFormalError> {
        request.validate()?;
        let now = to_i64(request.now_unix_ms)?;
        let expires = to_i64(
            request
                .now_unix_ms
                .checked_add(request.lease_duration_ms)
                .ok_or_else(invalid_error)?,
        )?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, &request.workspace_id)?;
        cleanup_expired_organizer_state(&mut transaction, &request.workspace_id, now)?;
        let fenced = transaction
            .query_opt(
                "SELECT 1 FROM yichen_xingshi.organizer_maintenance_leases
                 WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
                   AND expires_at_unix_ms > $2
                 UNION ALL
                 SELECT 1 FROM yichen_xingshi.reading_increment_fences
                 WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
                   AND expires_at_unix_ms > $2 AND $3 = 'formal_memory'
                 UNION ALL
                 SELECT 1 FROM yichen_xingshi.formal_memory_migration_candidates
                 WHERE workspace_id=$1 AND status='handover_pending' AND $3='formal_memory'
                 LIMIT 1",
                &[&request.workspace_id, &now, &request.scope.as_str()],
            )
            .map_err(storage)?
            .is_some();
        if fenced {
            transaction.commit().map_err(storage)?;
            return Ok(None);
        }
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.organizer_write_leases
                    (workspace_id, lease_id, holder_id, scope, acquired_at_unix_ms,
                     expires_at_unix_ms, released_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, NULL)",
                &[
                    &request.workspace_id,
                    &request.lease_id,
                    &request.holder_id,
                    &request.scope.as_str(),
                    &now,
                    &expires,
                ],
            )
            .map_err(database)?;
        let row = transaction
            .query_one(
                "SELECT workspace_id, lease_id, holder_id, scope, acquired_at_unix_ms,
                        expires_at_unix_ms, released_at_unix_ms
                 FROM yichen_xingshi.organizer_write_leases
                 WHERE workspace_id = $1 AND lease_id = $2",
                &[&request.workspace_id, &request.lease_id],
            )
            .map_err(storage)?;
        transaction.commit().map_err(storage)?;
        Ok(Some(row_to_write_lease(&row)?))
    }

    pub fn release_organizer_write_lease(
        &self,
        request: ReleaseOrganizerWriteLeaseRequest,
    ) -> Result<(), XingshiFormalError> {
        request.validate()?;
        let affected = self
            .client()?
            .execute(
                "DELETE FROM yichen_xingshi.organizer_write_leases
             WHERE workspace_id = $1 AND lease_id = $2 AND holder_id = $3",
                &[&request.workspace_id, &request.lease_id, &request.holder_id],
            )
            .map_err(storage)?;
        if affected == 0 {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::NotFound));
        }
        Ok(())
    }

    pub fn acquire_reading_increment_fence(
        &self,
        request: ReadingIncrementFenceRequest,
    ) -> Result<ReadingIncrementFenceResult, XingshiFormalError> {
        request.validate()?;
        let now = to_i64(request.now_unix_ms)?;
        let expires = to_i64(
            request
                .now_unix_ms
                .checked_add(request.lease_duration_ms)
                .ok_or_else(invalid_error)?,
        )?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, &request.workspace_id)?;
        crate::migration_memory::assert_migration_memory_entrypoint(&mut transaction, &request.workspace_id)?;
        cleanup_expired_organizer_state(&mut transaction, &request.workspace_id, now)?;
        let busy = reading_increment_busy(&mut transaction, &request.workspace_id, now, true)?;
        if busy {
            transaction.commit().map_err(storage)?;
            return Ok(ReadingIncrementFenceResult {
                disposition: ReadingIncrementFenceDisposition::Busy,
                quiet_until_unix_ms: None,
                expires_at_unix_ms: None,
            });
        }
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.reading_increment_fences
                    (workspace_id, fence_id, holder_id, acquired_at_unix_ms,
                     expires_at_unix_ms, released_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, NULL)",
                &[
                    &request.workspace_id,
                    &request.fence_id,
                    &request.holder_id,
                    &now,
                    &expires,
                ],
            )
            .map_err(database)?;
        transaction.commit().map_err(storage)?;
        Ok(ReadingIncrementFenceResult {
            disposition: ReadingIncrementFenceDisposition::Acquired,
            quiet_until_unix_ms: None,
            expires_at_unix_ms: Some(request.now_unix_ms + request.lease_duration_ms),
        })
    }

    pub fn release_reading_increment_fence(
        &self,
        request: ReleaseReadingIncrementFenceRequest,
    ) -> Result<(), XingshiFormalError> {
        request.validate()?;
        let affected = self
            .client()?
            .execute(
                "DELETE FROM yichen_xingshi.reading_increment_fences
             WHERE workspace_id = $1 AND fence_id = $2 AND holder_id = $3",
                &[&request.workspace_id, &request.fence_id, &request.holder_id],
            )
            .map_err(storage)?;
        if affected == 0 {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::NotFound));
        }
        Ok(())
    }

    /// Acquires the formal-memory-only reading fence, reads a consistent
    /// whole-record M01-backed memory slice, and releases the fence before
    /// returning. Other write scopes are not frozen: they are only required
    /// to have been idle when this operation acquired the fence.
    pub fn read_formal_memory_increment_fenced(
        &self,
        request: ReadingIncrementSnapshotRequest,
    ) -> Result<ReadingIncrementSnapshotResult, XingshiFormalError> {
        request.validate()?;
        let fence = self.acquire_reading_increment_fence(ReadingIncrementFenceRequest {
            workspace_id: request.workspace_id.clone(),
            fence_id: request.fence_id.clone(),
            holder_id: request.holder_id.clone(),
            lease_duration_ms: request.lease_duration_ms,
            now_unix_ms: request.now_unix_ms,
        })?;
        if fence.disposition != ReadingIncrementFenceDisposition::Acquired {
            return Ok(ReadingIncrementSnapshotResult {
                disposition: fence.disposition,
                quiet_until_unix_ms: fence.quiet_until_unix_ms,
                expires_at_unix_ms: fence.expires_at_unix_ms,
                history_generation: None,
                highest_contiguous_origin_m01_seq: None,
                records: Vec::new(),
                next_after_origin_m01_seq: None,
                output_bytes: None,
                truncated: false,
            });
        }

        // This guard gives error returns the same immediate best-effort
        // release path as normal completion.  The explicit `release` below
        // surfaces a release failure; Drop is the last-resort finally path.
        let mut guard = ReadingIncrementFenceReleaseGuard {
            store: self,
            request: ReleaseReadingIncrementFenceRequest {
                workspace_id: request.workspace_id.clone(),
                fence_id: request.fence_id.clone(),
                holder_id: request.holder_id.clone(),
                released_at_unix_ms: request.now_unix_ms,
            },
            armed: true,
        };
        let snapshot = self.read_formal_memory_increment_under_fence(&request);
        let release = guard.release();
        match snapshot {
            Ok(snapshot) => {
                release?;
                Ok(snapshot)
            }
            Err(error) => {
                // The guard retries release in Drop if this first attempt
                // fails, but the read error remains the primary failure.
                let _ = release;
                Err(error)
            }
        }
    }

    fn read_formal_memory_increment_under_fence(
        &self,
        request: &ReadingIncrementSnapshotRequest,
    ) -> Result<ReadingIncrementSnapshotResult, XingshiFormalError> {
        let now = to_i64(request.now_unix_ms)?;
        let after = to_i64(request.after_origin_m01_seq)?;
        let fetch_limit = i64::from(request.max_records)
            .checked_add(1)
            .ok_or_else(integrity)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, &request.workspace_id)?;
        cleanup_expired_organizer_state(&mut transaction, &request.workspace_id, now)?;
        let active = transaction
            .query_opt(
                "SELECT 1 FROM yichen_xingshi.reading_increment_fences
                 WHERE workspace_id = $1 AND fence_id = $2 AND holder_id = $3
                   AND released_at_unix_ms IS NULL AND expires_at_unix_ms > $4",
                &[
                    &request.workspace_id,
                    &request.fence_id,
                    &request.holder_id,
                    &now,
                ],
            )
            .map_err(storage)?
            .is_some();
        if !active {
            return Err(conflict());
        }
        let history_generation = transaction.query_opt(
            "SELECT active_generation FROM yichen_xingshi.formal_memory_history_heads WHERE workspace_id=$1",
            &[&request.workspace_id]).map_err(storage)?
            .map(|row| to_u64(row.get::<_, i64>(0))).transpose()?.unwrap_or(0);
        if request.history_generation.is_some_and(|expected| expected != history_generation)
            || (request.history_generation.is_none() && request.after_origin_m01_seq != 0) {
            transaction.commit().map_err(storage)?;
            return Ok(ReadingIncrementSnapshotResult {
                disposition: ReadingIncrementFenceDisposition::HistoryChanged,
                quiet_until_unix_ms: None, expires_at_unix_ms: None,
                history_generation: Some(history_generation), highest_contiguous_origin_m01_seq: None,
                records: Vec::new(), next_after_origin_m01_seq: None, output_bytes: None, truncated: false,
            });
        }
        // Recheck the admission invariant while holding the organizer lock.
        // Due eligible work must drain first. The same admission predicate is
        // rechecked here, except that this operation owns its reading fence.
        let busy = reading_increment_busy(&mut transaction, &request.workspace_id, now, false)?;
        if busy {
            return Err(conflict());
        }
        let highest_contiguous_origin_m01_seq = transaction
            .query_opt(
                "SELECT highest_contiguous_origin_m01_seq
                 FROM yichen_xingshi.formal_memory_m01_watermarks
                 WHERE workspace_id = $1",
                &[&request.workspace_id],
            )
            .map_err(storage)?
            .map(|row| {
                row.try_get::<_, i64>(0)
                    .map_err(|_| row_decode_integrity())
                    .and_then(to_u64)
            })
            .transpose()?
            .unwrap_or(0);
        let rows = transaction
            .query(
                concat!("SELECT memory.memory_id, memory.memory_channel_scope_id,
                        memory.memory_kind, memory.content, memory.context_json,
                        memory.source_refs_json, memory.importance, memory.is_core,
                        memory.source_thread_id, memory.source_run_id,
                        memory.source_event_id, memory.experienced_at_unix_ms,
                        memory.revision, memory.created_at_unix_ms,
                        memory.updated_at_unix_ms, memory.origin_m01_seq,
                        memory.origin_m01_information_id,
                        memory.origin_m01_final_hash,
                        memory.origin_m01_journal_content_hash,
                        memory.final_standard_information_json,
                        memory.canonical_memory_id, memory.zone_schema_version,
                        memory.path_json, memory.memory_type,
                        memory.source_identity_json, memory.body_parts_json,
                        memory.relations_json, memory.memory_status,
                        memory.status_report_json, receipt.receipt_json,
                        input.organizer_input_json, revision.revision_json
                 FROM yichen_xingshi.formal_memory_records_logical AS memory
                 JOIN yichen_xingshi.formal_memory_identity_registry AS identity
                   ON identity.workspace_id = memory.workspace_id
                  AND identity.canonical_memory_id = memory.canonical_memory_id
                  AND identity.identity_kind = 'current'
                 JOIN yichen_xingshi.formal_memory_source_receipts AS receipt
                   ON receipt.workspace_id = memory.workspace_id
                  AND receipt.canonical_memory_id = memory.canonical_memory_id
                 JOIN yichen_xingshi.formal_memory_revisions AS revision
                   ON revision.workspace_id = memory.workspace_id
                  AND revision.canonical_memory_id = memory.canonical_memory_id
                  AND revision.revision = memory.revision
                 JOIN yichen_xingshi.formal_memory_organizer_inputs_logical AS input
                   ON input.workspace_id = revision.workspace_id
                  AND input.canonical_memory_id = revision.canonical_memory_id
                  AND input.input_revision = revision.organizer_input_revision
                 WHERE memory.workspace_id = $1
                   AND ", crate::store::formal_memory_history_visible_sql!(), "
                   AND memory.origin_m01_seq > $2
                   AND memory.origin_m01_seq <= $3
                   AND memory.zone_schema_version = 1
                 ORDER BY memory.origin_m01_seq
                 LIMIT $4"),
                &[
                    &request.workspace_id,
                    &after,
                    &to_i64(highest_contiguous_origin_m01_seq)?,
                    &fetch_limit,
                ],
            )
            .map_err(storage)?;
        let has_more_candidates =
            rows.len() > usize::try_from(request.max_records).map_err(|_| integrity())?;
        let mut records = Vec::new();
        let mut next_after_origin_m01_seq = request.after_origin_m01_seq;
        let mut output_limited = false;
        for row in rows.iter().take(request.max_records as usize) {
            let origin_m01_seq = to_u64(row_value::<i64>(row, "origin_m01_seq")?)?;
            let canonical_memory_id = row_value::<String>(row, "canonical_memory_id")?;
            let zones = FormalMemoryZones {
                zone_schema_version: u32::try_from(row_value::<i32>(row, "zone_schema_version")?)
                    .map_err(|_| integrity())?,
                canonical_memory_id: canonical_memory_id.clone(),
                path: serde_json::from_value(row_value::<Value>(row, "path_json")?)
                    .map_err(|_| integrity())?,
                memory_type: row_value(row, "memory_type")?,
                source_identity: serde_json::from_value(row_value::<Value>(
                    row,
                    "source_identity_json",
                )?)
                .map_err(|_| integrity())?,
                body_parts: serde_json::from_value(row_value::<Value>(row, "body_parts_json")?)
                    .map_err(|_| integrity())?,
                relations: serde_json::from_value(row_value::<Value>(row, "relations_json")?)
                    .map_err(|_| integrity())?,
                memory_status: FormalMemoryStatusZone {
                    state: FormalMemoryStatusState::parse(&row_value::<String>(
                        row,
                        "memory_status",
                    )?)?,
                    objective_report: row_value(row, "status_report_json")?,
                },
            };
            let rendered = render_formal_memory_zones(&zones)?;
            let final_standard_information =
                row_value::<Value>(row, "final_standard_information_json")?;
            let organizer_input = organizer_input_from_storage(
                row_value::<Value>(row, "organizer_input_json")?,
                final_standard_information.clone(),
            )?;
            let candidate = serde_json::json!({
                "record_id": canonical_memory_id,
                "canonical_memory_id": zones.canonical_memory_id,
                "source_path_ref": row_value::<String>(row, "memory_channel_scope_id")?,
                "memory_kind": row_value::<String>(row, "memory_kind")?,
                "content": row_value::<String>(row, "content")?,
                "context": row_value::<Value>(row, "context_json")?,
                "source_refs": row_value::<Value>(row, "source_refs_json")?,
                "importance": row_value::<i16>(row, "importance")?,
                "is_core": row_value::<bool>(row, "is_core")?,
                "source_thread_id": row_value::<Option<String>>(row, "source_thread_id")?,
                "source_run_id": row_value::<Option<String>>(row, "source_run_id")?,
                "source_event_id": row_value::<Option<String>>(row, "source_event_id")?,
                "experienced_at_unix_ms": to_u64(row_value::<i64>(row, "experienced_at_unix_ms")?)?,
                "origin_m01_seq": origin_m01_seq,
                "origin_m01_information_id": row_value::<Option<String>>(row, "origin_m01_information_id")?,
                "origin_m01_final_hash": row_value::<Option<String>>(row, "origin_m01_final_hash")?,
                "origin_m01_journal_content_hash": row_value::<Option<String>>(row, "origin_m01_journal_content_hash")?,
                "final_standard_information": final_standard_information,
                "source_receipt": row_value::<Value>(row, "receipt_json")?,
                "initial_revision": row_value::<Value>(row, "revision_json")?,
                "organizer_input": organizer_input,
                "zone_schema_version": zones.zone_schema_version,
                "path": zones.path,
                "memory_type": zones.memory_type,
                "source_identity": zones.source_identity,
                "body_parts": zones.body_parts,
                "relations": zones.relations,
                "memory_status": zones.memory_status,
                "renderer_version": FORMAL_MEMORY_RENDERER_VERSION,
                "projection_version": FORMAL_MEMORY_PROJECTION_VERSION,
                "rendered": rendered,
                "revision": to_u64(row_value::<i64>(row, "revision")?)?,
                "created_at_unix_ms": to_u64(row_value::<i64>(row, "created_at_unix_ms")?)?,
                "updated_at_unix_ms": to_u64(row_value::<i64>(row, "updated_at_unix_ms")?)?,
            });
            let mut trial = records.clone();
            trial.push(candidate.clone());
            if canonical_value_bytes(&Value::Array(trial))?.len()
                > request.max_output_bytes as usize
            {
                if records.is_empty() {
                    return Err(XingshiFormalError::with_diagnostic_code(
                        XingshiFormalErrorKind::InvalidRequest,
                        "xingshi.formal_memory.reading_increment_requires_paging",
                    ));
                }
                output_limited = true;
                break;
            }
            next_after_origin_m01_seq = origin_m01_seq;
            records.push(candidate);
        }
        let truncated = has_more_candidates || output_limited;
        if !truncated {
            // Every committed M01 sequence has a corresponding formal-memory
            // record, so reaching the watermark means the whole increment was
            // returned without a hidden category gap.
            next_after_origin_m01_seq = highest_contiguous_origin_m01_seq;
        }
        let output_bytes =
            u32::try_from(canonical_value_bytes(&Value::Array(records.clone()))?.len())
                .map_err(|_| integrity())?;
        transaction.commit().map_err(storage)?;
        Ok(ReadingIncrementSnapshotResult {
            disposition: ReadingIncrementFenceDisposition::Acquired,
            quiet_until_unix_ms: None,
            expires_at_unix_ms: Some(
                request
                    .now_unix_ms
                    .checked_add(request.lease_duration_ms)
                    .ok_or_else(invalid_error)?,
            ),
            highest_contiguous_origin_m01_seq: Some(highest_contiguous_origin_m01_seq),
            records,
            next_after_origin_m01_seq: Some(next_after_origin_m01_seq),
            history_generation: Some(history_generation),
            output_bytes: Some(output_bytes),
            truncated,
        })
    }

    pub fn reconcile_formal_organizer_receipts(
        &self,
        workspace_id: &str,
        now_unix_ms: u64,
    ) -> Result<u64, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        if now_unix_ms == 0 {
            return invalid();
        }
        let now = to_i64(now_unix_ms)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, workspace_id)?;
        let rows = transaction
            .query(RECONCILABLE_FORMAL_ORGANIZER_RECEIPTS_SQL, &[&workspace_id])
            .map_err(storage)?;
        let mut count = 0_u64;
        for row in rows {
            let plan_id: String = row_value(&row, "plan_id")?;
            let task_kind: String = row_value(&row, "task_kind")?;
            let period_key: String = row_value(&row, "period_key")?;
            let receipt_status: String = row_value(&row, "receipt_status")?;
            let run_id: String = row_value(&row, "run_id")?;
            let result_json: String = row_value(&row, "result_json")?;
            let result_sha256: String = row_value(&row, "result_sha256")?;
            let lease_id: String =
                row_value::<Option<String>>(&row, "lease_id")?.ok_or_else(integrity)?;
            let completion_status = match receipt_status.as_str() {
                "completed" => "completed",
                "completed_noop" => "completed_noop",
                _ => return Err(integrity()),
            };
            let receipt_id = organizer_formal_receipt_id(&plan_id, &lease_id, &run_id);
            transaction
                .execute(
                    "UPDATE yichen_xingshi.organizer_plans
                     SET status = $2, claimed_by = NULL, lease_id = NULL,
                         lease_expires_at_unix_ms = NULL, error_code = NULL,
                         updated_at_unix_ms = $3
                     WHERE plan_id = $1",
                    &[&plan_id, &completion_status, &now],
                )
                .map_err(storage)?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.organizer_receipts
                        (receipt_id, plan_id, workspace_id, claim_lease_id, task_kind,
                         period_key, status, result_json, result_sha256, completed_at_unix_ms)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, ($8::text)::jsonb, $9, $10)
                     ON CONFLICT (receipt_id) DO NOTHING",
                    &[
                        &receipt_id,
                        &plan_id,
                        &workspace_id,
                        &lease_id,
                        &task_kind,
                        &period_key,
                        &completion_status,
                        &result_json,
                        &result_sha256,
                        &now,
                    ],
                )
                .map_err(database)?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.organizer_period_progress
                        (workspace_id, task_kind, period_key, cutoff_end_unix_ms, status,
                         receipt_id, updated_at_unix_ms)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)
                     ON CONFLICT (workspace_id, task_kind, period_key) DO UPDATE
                     SET cutoff_end_unix_ms = EXCLUDED.cutoff_end_unix_ms,
                         status = EXCLUDED.status, receipt_id = EXCLUDED.receipt_id,
                         updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                    &[
                        &workspace_id,
                        &task_kind,
                        &period_key,
                        &row_value::<i64>(&row, "cutoff_end_unix_ms")?,
                        &completion_status,
                        &receipt_id,
                        &now,
                    ],
                )
                .map_err(storage)?;
            if let (Some(holder), Some(lease_id)) = (
                row_value::<Option<String>>(&row, "claimed_by")?,
                row_value::<Option<String>>(&row, "lease_id")?,
            ) {
                release_workspace_lease(&mut transaction, workspace_id, &holder, &lease_id, now)?;
            }
            count = count.checked_add(1).ok_or_else(integrity)?;
        }
        transaction.commit().map_err(storage)?;
        Ok(count)
    }

    /// Returns the only M01 cursor that may be used as the normal next-page
    /// cursor. It advances solely inside `ingest_formal_memory_page` after all
    /// page rows have been accepted in the same database transaction.
    pub fn formal_memory_m01_watermark(
        &self,
        workspace_id: &str,
    ) -> Result<u64, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        let row = self
            .client()?
            .query_opt(
                "SELECT highest_contiguous_origin_m01_seq
                 FROM yichen_xingshi.formal_memory_m01_watermarks
                 WHERE workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(storage)?;
        row.map(|row| {
            row.try_get::<_, i64>(0)
                .map_err(|_| row_decode_integrity())
                .and_then(to_u64)
        })
        .transpose()
        .map(|value| value.unwrap_or(0))
    }

    /// Reads back the complete immutable M01-to-formal closure for one source
    /// information item. `None` means the M01 item has no formal memory
    /// destination, including audit-only entries. A partial or mismatched closure is an integrity failure,
    /// never a successful recovery acknowledgement.
    pub fn formal_memory_recovery_readback(
        &self,
        workspace_id: &str,
        information_id: &str,
        expected_final_hash: &str,
    ) -> Result<Option<FormalMemoryRecoveryReadbackReceipt>, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        if information_id.is_empty() || information_id.len() > 512 {
            return invalid();
        }
        validate_hash(expected_final_hash)?;
        let rows = self
            .client()?
            .query(
                "SELECT origin.origin_m01_seq,
                        origin.information_id AS origin_information_id,
                        origin.final_hash AS origin_final_hash,
                        origin.journal_content_hash AS origin_journal_content_hash,
                        origin.memory_id AS origin_memory_id,
                        receipt.canonical_memory_id AS receipt_memory_id,
                        receipt.origin_m01_seq AS receipt_origin_m01_seq,
                        receipt.information_id AS receipt_information_id,
                        receipt.final_hash AS receipt_final_hash,
                        receipt.journal_content_hash AS receipt_journal_content_hash,
                        receipt.receipt_json::text AS receipt_json_text,
                        receipt.receipt_sha256 AS stored_receipt_sha256,
                        identity.physical_memory_id AS identity_physical_memory_id,
                        identity.origin_m01_information_id AS identity_information_id,
                        identity.origin_m01_final_hash AS identity_final_hash,
                        memory.memory_id AS formal_memory_id,
                        memory.canonical_memory_id AS formal_canonical_memory_id,
                        memory.origin_m01_seq AS formal_origin_m01_seq,
                        memory.origin_m01_information_id AS formal_information_id,
                        memory.origin_m01_final_hash AS formal_final_hash,
                        memory.origin_m01_journal_content_hash AS formal_journal_content_hash,
                        memory.revision AS formal_revision,
                        memory.final_standard_information_json AS final_information_json,
                        watermark.highest_contiguous_origin_m01_seq,
                        yichen_xingshi.assert_current_formal_memory_payload(
                            origin.workspace_id, origin.memory_id) AS payload_verified
                 FROM yichen_xingshi.formal_memory_m01_origins AS origin
                 LEFT JOIN yichen_xingshi.formal_memory_source_receipts AS receipt
                   ON receipt.workspace_id = origin.workspace_id
                  AND receipt.information_id = origin.information_id
                 LEFT JOIN yichen_xingshi.formal_memory_identity_registry AS identity
                   ON identity.workspace_id = origin.workspace_id
                  AND identity.canonical_memory_id = origin.memory_id
                  AND identity.identity_kind = 'current'
                 LEFT JOIN yichen_xingshi.formal_memory_records_logical AS memory
                   ON memory.workspace_id = identity.workspace_id
                  AND memory.experienced_at_unix_ms = identity.experienced_at_unix_ms
                  AND memory.memory_id = identity.physical_memory_id
                 LEFT JOIN yichen_xingshi.formal_memory_m01_watermarks AS watermark
                   ON watermark.workspace_id = origin.workspace_id
                 WHERE origin.workspace_id = $1 AND origin.information_id = $2
                   AND origin.destination_kind = 'formal_memory'",
                &[&workspace_id, &information_id],
            )
            .map_err(storage)?;
        if rows.is_empty() {
            return Ok(None);
        }
        if rows.len() != 1 {
            return Err(integrity());
        }
        let row = &rows[0];
        if !row_value::<bool>(row, "payload_verified")? {
            return Err(integrity());
        }
        let origin_m01_seq = to_u64(row_value::<i64>(row, "origin_m01_seq")?)?;
        let origin_information_id = row_value::<String>(row, "origin_information_id")?;
        let origin_final_hash = row_value::<String>(row, "origin_final_hash")?;
        let journal_content_hash = row_value::<String>(row, "origin_journal_content_hash")?;
        let canonical_memory_id = row_value::<String>(row, "origin_memory_id")?;
        let receipt_memory_id =
            row_value::<Option<String>>(row, "receipt_memory_id")?.ok_or_else(integrity)?;
        let receipt_origin_m01_seq = row_value::<Option<i64>>(row, "receipt_origin_m01_seq")?
            .ok_or_else(integrity)
            .and_then(to_u64)?;
        let receipt_information_id =
            row_value::<Option<String>>(row, "receipt_information_id")?.ok_or_else(integrity)?;
        let receipt_final_hash =
            row_value::<Option<String>>(row, "receipt_final_hash")?.ok_or_else(integrity)?;
        let receipt_journal_content_hash =
            row_value::<Option<String>>(row, "receipt_journal_content_hash")?
                .ok_or_else(integrity)?;
        let receipt_json_text =
            row_value::<Option<String>>(row, "receipt_json_text")?.ok_or_else(integrity)?;
        let stored_receipt_sha256 =
            row_value::<Option<String>>(row, "stored_receipt_sha256")?.ok_or_else(integrity)?;
        let identity_physical_memory_id =
            row_value::<Option<String>>(row, "identity_physical_memory_id")?
                .ok_or_else(integrity)?;
        let identity_information_id =
            row_value::<Option<String>>(row, "identity_information_id")?.ok_or_else(integrity)?;
        let identity_final_hash =
            row_value::<Option<String>>(row, "identity_final_hash")?.ok_or_else(integrity)?;
        let formal_memory_id =
            row_value::<Option<String>>(row, "formal_memory_id")?.ok_or_else(integrity)?;
        let formal_canonical_memory_id =
            row_value::<Option<String>>(row, "formal_canonical_memory_id")?
                .ok_or_else(integrity)?;
        let formal_origin_m01_seq = row_value::<Option<i64>>(row, "formal_origin_m01_seq")?
            .ok_or_else(integrity)
            .and_then(to_u64)?;
        let formal_information_id =
            row_value::<Option<String>>(row, "formal_information_id")?.ok_or_else(integrity)?;
        let formal_final_hash =
            row_value::<Option<String>>(row, "formal_final_hash")?.ok_or_else(integrity)?;
        let formal_journal_content_hash =
            row_value::<Option<String>>(row, "formal_journal_content_hash")?
                .ok_or_else(integrity)?;
        let formal_revision = row_value::<Option<i64>>(row, "formal_revision")?
            .ok_or_else(integrity)
            .and_then(to_u64)?;
        let final_information =
            row_value::<Option<Value>>(row, "final_information_json")?.ok_or_else(integrity)?;
        let highest_contiguous_origin_m01_seq =
            row_value::<Option<i64>>(row, "highest_contiguous_origin_m01_seq")?
                .ok_or_else(integrity)
                .and_then(to_u64)?;
        let source_receipt = serde_json::from_str::<FormalMemorySourceReceipt>(&receipt_json_text)
            .map_err(|_| integrity())?;
        let source_receipt_hash =
            canonical_sha256_without_field(&source_receipt, "receipt_sha256")?;

        let closure_matches = origin_information_id == information_id
            && origin_final_hash == expected_final_hash
            && receipt_memory_id == canonical_memory_id
            && receipt_origin_m01_seq == origin_m01_seq
            && receipt_information_id == information_id
            && receipt_final_hash == expected_final_hash
            && receipt_journal_content_hash == journal_content_hash
            && source_receipt.workspace_id == workspace_id
            && source_receipt.canonical_memory_id == canonical_memory_id
            && source_receipt.origin_m01_seq == origin_m01_seq
            && source_receipt.information_id == information_id
            && source_receipt.final_hash == expected_final_hash
            && source_receipt.journal_content_hash == journal_content_hash
            && source_receipt.receipt_sha256 == stored_receipt_sha256
            && source_receipt_hash == stored_receipt_sha256
            && identity_physical_memory_id == canonical_memory_id
            && identity_information_id == information_id
            && identity_final_hash == expected_final_hash
            && formal_memory_id == canonical_memory_id
            && formal_canonical_memory_id == canonical_memory_id
            && formal_origin_m01_seq == origin_m01_seq
            && formal_information_id == information_id
            && formal_final_hash == expected_final_hash
            && formal_journal_content_hash == journal_content_hash
            && final_information
                .get("information_id")
                .and_then(Value::as_str)
                == Some(information_id)
            && final_information.get("final_hash").and_then(Value::as_str)
                == Some(expected_final_hash)
            && highest_contiguous_origin_m01_seq >= origin_m01_seq;
        if !closure_matches {
            return Err(integrity());
        }

        let mut receipt = FormalMemoryRecoveryReadbackReceipt {
            receipt_schema_version: 1,
            workspace_id: workspace_id.to_owned(),
            information_id: information_id.to_owned(),
            final_hash: expected_final_hash.to_owned(),
            journal_content_hash,
            origin_m01_seq,
            canonical_memory_id,
            formal_revision,
            source_receipt_sha256: stored_receipt_sha256,
            highest_contiguous_origin_m01_seq,
            readback_sha256: String::new(),
        };
        receipt.readback_sha256 = canonical_sha256_without_field(&receipt, "readback_sha256")?;
        Ok(Some(receipt))
    }

    pub fn audit_only_origin_candidates(
        &self, workspace_id: &str, after_sequence: u64, limit: u32,
    ) -> Result<Vec<AuditOnlyOriginCandidate>, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        if !(1..=10).contains(&limit) { return invalid(); }
        self.client()?.query(
            "SELECT origin.information_id, origin.origin_m01_seq
             FROM yichen_xingshi.formal_memory_m01_origins AS origin
             JOIN yichen_xingshi.formal_memory_m01_watermarks AS watermark
               ON watermark.workspace_id=origin.workspace_id
             WHERE origin.workspace_id=$1 AND origin.origin_m01_seq>$2
               AND origin.origin_m01_seq<=watermark.highest_contiguous_origin_m01_seq
               AND origin.destination_kind='audit_only' AND origin.memory_id IS NULL
               AND origin.destination_id=origin.information_id
             ORDER BY origin.origin_m01_seq LIMIT $3",
            &[&workspace_id, &to_i64(after_sequence)?, &i64::from(limit)],
        ).map_err(storage)?.iter().map(|row| Ok(AuditOnlyOriginCandidate {
            information_id: row_value(row, "information_id")?,
            origin_m01_seq: to_u64(row_value(row, "origin_m01_seq")?)?,
        })).collect()
    }

    /// Phase 3A only: the allowlist is a derived provider reasoning item with
    /// the original formal-audit marker and parent. Runtime or actor strings
    /// alone never qualify a source. Native callers separately check the job's
    /// successful terminal state before authorizing an archive copy/read.
    pub fn audit_only_consumption_readback(
        &self, workspace_id: &str, entry: &FormalMemoryM01PageEntry,
    ) -> Result<Option<AuditOnlyConsumptionReadbackReceipt>, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        entry.validate()?;
        let Some(audit) = archive_reasoning_audit_source(&entry.inline_snapshot) else { return Ok(None); };
        let (parent_id, parent_hash) = audit.required_parent.as_ref().ok_or_else(integrity)?;
        let rows = self.client()?.query(
            "SELECT origin.origin_m01_seq, origin.information_id, origin.final_hash,
                    origin.journal_content_hash, origin.audit_job_id, origin.ingested_at_unix_ms,
                    watermark.highest_contiguous_origin_m01_seq,
                    EXISTS(SELECT 1 FROM yichen_xingshi.formal_memory_m01_origins AS parent
                      WHERE parent.workspace_id=origin.workspace_id AND parent.information_id=$3
                        AND parent.final_hash=$4 AND parent.destination_kind='audit_only' AND parent.memory_id IS NULL
                        AND parent.destination_id=parent.information_id AND parent.audit_job_id=origin.audit_job_id
                        AND parent.origin_m01_seq<origin.origin_m01_seq) AS parent_verified
             FROM yichen_xingshi.formal_memory_m01_origins AS origin
             JOIN yichen_xingshi.formal_memory_m01_watermarks AS watermark
               ON watermark.workspace_id=origin.workspace_id
             WHERE origin.workspace_id=$1 AND origin.information_id=$2
               AND origin.destination_kind='audit_only' AND origin.memory_id IS NULL
               AND origin.destination_id=origin.information_id",
            &[&workspace_id, &entry.information_id, parent_id, parent_hash],
        ).map_err(storage)?;
        if rows.is_empty() { return Ok(None); }
        if rows.len() != 1 { return Err(integrity()); }
        let row = &rows[0];
        let mut receipt = AuditOnlyConsumptionReadbackReceipt {
            receipt_schema_version: 1,
            workspace_id: workspace_id.to_owned(),
            information_id: row_value(row, "information_id")?,
            origin_m01_seq: to_u64(row_value(row, "origin_m01_seq")?)?,
            final_hash: row_value(row, "final_hash")?,
            journal_content_hash: row_value(row, "journal_content_hash")?,
            audit_job_id: row_value(row, "audit_job_id")?,
            ingested_at_unix_ms: to_u64(row_value(row, "ingested_at_unix_ms")?)?,
            highest_contiguous_origin_m01_seq: to_u64(row_value(row, "highest_contiguous_origin_m01_seq")?)?,
            readback_sha256: String::new(),
        };
        if receipt.information_id != entry.information_id || receipt.origin_m01_seq != entry.origin_m01_seq
            || receipt.final_hash != entry.final_hash || receipt.journal_content_hash != entry.journal_content_hash
            || receipt.audit_job_id != audit.job_id || receipt.ingested_at_unix_ms == 0
            || receipt.highest_contiguous_origin_m01_seq < entry.origin_m01_seq
            || !row_value::<bool>(row, "parent_verified")? {
            return Err(integrity());
        }
        receipt.readback_sha256 = canonical_sha256_without_field(&receipt, "readback_sha256")?;
        Ok(Some(receipt))
    }

    /// Atomically persists one M01 page into formal memory. Every legal M01
    /// category is already a Beichen-visible experience. Pure runtime trace,
    /// lease, retry, and telemetry records never cross the M01 boundary and
    /// remain owned by the independent system-log ingress.
    /// A page retry is a no-op only when the sequence, information ID, final
    /// hash, journal envelope hash, destination, and timestamp all match.
    /// Any binding drift fails closed. No partial page can move the contiguous
    /// watermark.
    pub fn ingest_formal_memory_page(
        &self,
        request: FormalMemoryM01PageRequest,
    ) -> Result<FormalMemoryM01IngestResult, XingshiFormalError> {
        request.validate()?;
        let ingested_at = to_i64(request.ingested_at_unix_ms)?;
        let prepared = request
            .entries
            .iter()
            .map(prepare_m01_formal_memory_entry)
            .collect::<Result<Vec<_>, _>>()?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        organizer_advisory_lock(&mut transaction, &request.workspace_id)?;
        assert_active_write_lease(
            &mut transaction,
            &request.workspace_id,
            &request.write_lease_id,
            OrganizerWriteScope::FormalMemory,
            ingested_at,
        )?;
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.formal_memory_m01_watermarks
                    (workspace_id, highest_contiguous_origin_m01_seq, updated_at_unix_ms)
                 VALUES ($1, 0, $2)
                 ON CONFLICT (workspace_id) DO NOTHING",
                &[&request.workspace_id, &ingested_at],
            )
            .map_err(database)?;
        let watermark_row = transaction
            .query_one(
                "SELECT highest_contiguous_origin_m01_seq
                 FROM yichen_xingshi.formal_memory_m01_watermarks
                 WHERE workspace_id = $1 FOR UPDATE",
                &[&request.workspace_id],
            )
            .map_err(storage)?;
        let mut watermark = to_u64(
            watermark_row
                .try_get::<_, i64>(0)
                .map_err(|_| row_decode_integrity())?,
        )?;
        if request.source_cursor > watermark || request.source_high_watermark < watermark {
            return Err(conflict());
        }
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.formal_memory_organizer_commit_heads
                    (workspace_id, highest_contiguous_organizer_input_seq, updated_at_unix_ms)
                 VALUES ($1, 0, $2)
                 ON CONFLICT (workspace_id) DO NOTHING",
                &[&request.workspace_id, &ingested_at],
            )
            .map_err(database)?;
        let organizer_head = transaction
            .query_one(
                "SELECT highest_contiguous_organizer_input_seq
                 FROM yichen_xingshi.formal_memory_organizer_commit_heads
                 WHERE workspace_id = $1 FOR UPDATE",
                &[&request.workspace_id],
            )
            .map_err(storage)?;
        let mut organizer_input_seq = to_u64(organizer_head.get(0))?;

        let mut inserted_count = 0_u32;
        let mut formal_memory_inserted_count = 0_u32;
        let mut duplicate_count = 0_u32;
        let mut canonical_memory_ids = Vec::with_capacity(prepared.len());
        for entry in &prepared {
            if let Some(audit) = &entry.audit_source {
                assert_m01_task_boundary_owner(&mut transaction, &request.workspace_id, audit)?;
            }
            let origin_seq = to_i64(entry.origin_m01_seq)?;
            let existing = transaction
                .query_opt(
                    "SELECT information_id, final_hash, journal_content_hash, memory_id,
                            destination_kind, destination_id, experienced_at_unix_ms, audit_job_id
                     FROM yichen_xingshi.formal_memory_m01_origins
                     WHERE workspace_id = $1 AND origin_m01_seq = $2 FOR UPDATE",
                    &[&request.workspace_id, &origin_seq],
                )
                .map_err(storage)?;
            if let Some(existing) = existing {
                if !m01_origin_matches(&existing, entry) {
                    return Err(conflict());
                }
                if entry.origin_m01_seq > watermark {
                    // A committed origin beyond the committed watermark cannot
                    // occur through this transaction protocol.
                    return Err(integrity());
                }
                if let Some(memory_id) = existing.get::<_, Option<String>>("memory_id") {
                    transaction
                        .query_one(
                            "SELECT yichen_xingshi.assert_current_formal_memory_payload($1, $2)",
                            &[&request.workspace_id, &memory_id],
                        )
                        .map_err(storage)?;
                    canonical_memory_ids.push(memory_id);
                }
                duplicate_count = duplicate_count.checked_add(1).ok_or_else(integrity)?;
                continue;
            }

            let existing_information = transaction
                .query_opt(
                    "SELECT origin_m01_seq, final_hash
                     FROM yichen_xingshi.formal_memory_m01_origins
                     WHERE workspace_id = $1 AND information_id = $2 FOR UPDATE",
                    &[&request.workspace_id, &entry.information_id],
                )
                .map_err(storage)?;
            if existing_information.is_some() {
                return Err(conflict());
            }
            let expected = watermark.checked_add(1).ok_or_else(integrity)?;
            if entry.origin_m01_seq != expected {
                return Err(conflict());
            }

            if let Some(audit) = &entry.audit_source {
                let parent_matches = match &audit.required_parent {
                    None => true,
                    Some((information_id, final_hash)) => transaction
                        .query_opt(
                            "SELECT 1 FROM yichen_xingshi.formal_memory_m01_origins
                             WHERE workspace_id = $1 AND information_id = $2 AND final_hash = $3
                               AND destination_kind = 'audit_only' AND audit_job_id = $4",
                            &[
                                &request.workspace_id,
                                information_id,
                                final_hash,
                                &audit.job_id,
                            ],
                        )
                        .map_err(storage)?
                        .is_some(),
                };
                if parent_matches {
                    transaction
                        .execute(
                            "INSERT INTO yichen_xingshi.formal_memory_m01_origins
                         (workspace_id, origin_m01_seq, information_id, final_hash,
                          journal_content_hash, memory_id, experienced_at_unix_ms,
                          ingested_at_unix_ms, destination_kind, destination_id, audit_job_id)
                         VALUES ($1, $2, $3, $4, $5, NULL, $6, $7, 'audit_only', $3, $8)",
                            &[
                                &request.workspace_id,
                                &origin_seq,
                                &entry.information_id,
                                &entry.final_hash,
                                &entry.journal_content_hash,
                                &entry.experienced_at_unix_ms,
                                &ingested_at,
                                &audit.job_id,
                            ],
                        )
                        .map_err(database)?;
                    watermark = entry.origin_m01_seq;
                    inserted_count = inserted_count.checked_add(1).ok_or_else(integrity)?;
                    continue;
                }
            }

            let PreparedM01Destination::FormalMemory {
                sequence_alias,
                source_path_ref,
                content,
                context_json,
                source_refs_json,
                source_thread_id,
                source_run_id,
                source_event_id,
            } = &entry.destination;
            let (canonical_memory_id, workspace_local_date, local_date_ordinal) =
                allocate_canonical_memory_identity(
                    &mut transaction,
                    &request.workspace_id,
                    to_u64(entry.experienced_at_unix_ms)?,
                    request.ingested_at_unix_ms,
                )?;
            let source_entry = FormalMemoryM01PageEntry {
                origin_m01_seq: entry.origin_m01_seq,
                information_id: entry.information_id.clone(),
                final_hash: entry.final_hash.clone(),
                journal_content_hash: entry.journal_content_hash.clone(),
                inline_snapshot: entry.inline_snapshot.clone(),
            };
            let history_generation = crate::migration_memory::migration_generation_for_entry(
                &mut transaction, &request.workspace_id, &source_entry)?;
            let zones = formal_memory_zones_from_m01(&canonical_memory_id, &source_entry)?;
            let (source_receipt, organizer_input, initial_revision) = build_m01_memory_closure(
                &request.workspace_id,
                &canonical_memory_id,
                &source_entry,
                zones.clone(),
                request.ingested_at_unix_ms,
            )?;
            let path_json = serde_json::to_string(&zones.path).map_err(|_| integrity())?;
            let source_identity_json =
                serde_json::to_string(&zones.source_identity).map_err(|_| integrity())?;
            let body_parts_json =
                serde_json::to_string(&zones.body_parts).map_err(|_| integrity())?;
            let relations_json =
                serde_json::to_string(&zones.relations).map_err(|_| integrity())?;
            let status_report_json = zones
                .memory_status
                .objective_report
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|_| integrity())?;
            let inline_snapshot_json =
                serde_json::to_string(&entry.inline_snapshot).map_err(|_| integrity())?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.formal_memory_identity_registry
                        (workspace_id, canonical_memory_id, identity_kind,
                         physical_memory_id, experienced_at_unix_ms,
                         workspace_local_date, local_date_ordinal,
                         origin_m01_information_id, origin_m01_final_hash,
                         created_at_unix_ms)
                     VALUES ($1, $2, 'current', $2, $3, $4, $5, $6, $7, $8)",
                    &[
                        &request.workspace_id,
                        &canonical_memory_id,
                        &entry.experienced_at_unix_ms,
                        &workspace_local_date,
                        &to_i64(local_date_ordinal)?,
                        &entry.information_id,
                        &entry.final_hash,
                        &ingested_at,
                    ],
                )
                .map_err(database)?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.formal_memory_identity_aliases
                        (workspace_id, alias_id, canonical_memory_id, alias_kind,
                         created_at_unix_ms)
                     VALUES ($1, $2, $3, 'm01_sequence', $4)",
                    &[
                        &request.workspace_id,
                        sequence_alias,
                        &canonical_memory_id,
                        &ingested_at,
                    ],
                )
                .map_err(database)?;
            transaction
                .query_one(
                    "SELECT yichen_xingshi.ensure_formal_memory_partition($1)",
                    &[&entry.experienced_at_unix_ms],
                )
                .map_err(storage)?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.formal_memory_records
                                (workspace_id, experienced_at_unix_ms, memory_id, memory_channel_scope_id,
                                 memory_kind, content, context_json, source_refs_json, importance, is_core,
                                 source_thread_id, source_run_id, source_event_id, write_lease_id, revision,
                                 created_at_unix_ms, updated_at_unix_ms, origin_m01_seq,
                                 origin_m01_information_id, origin_m01_final_hash,
                                 origin_m01_journal_content_hash, final_standard_information_json,
                                 canonical_memory_id, zone_schema_version, path_json, memory_type,
                                 source_identity_json, body_parts_json, relations_json,
                                 memory_status, status_report_json, history_generation)
                             VALUES ($1, $2, $3, $4, 'm01.final_standard_information', $5,
                                     ($6::text)::jsonb, ($7::text)::jsonb, 50, false, $8, $9, $10,
                                     $11, $12, $12, $12, $13, $14, $15, $16, ($17::text)::jsonb,
                                     $18, $19, ($20::text)::jsonb, $21,
                                     ($22::text)::jsonb, ($23::text)::jsonb,
                                     ($24::text)::jsonb, $25, ($26::text)::jsonb, $27)",
                    &[
                        &request.workspace_id,
                        &entry.experienced_at_unix_ms,
                        &canonical_memory_id,
                        source_path_ref,
                        content,
                        context_json,
                        source_refs_json,
                        source_thread_id,
                        source_run_id,
                        source_event_id,
                        &request.write_lease_id,
                        &ingested_at,
                        &origin_seq,
                        &entry.information_id,
                        &entry.final_hash,
                        &entry.journal_content_hash,
                        &inline_snapshot_json,
                        &canonical_memory_id,
                        &(FORMAL_MEMORY_ZONE_SCHEMA_VERSION as i32),
                        &path_json,
                        &zones.memory_type,
                        &source_identity_json,
                        &body_parts_json,
                        &relations_json,
                        &zones.memory_status.state.as_str(),
                        &status_report_json,
                        &history_generation,
                    ],
                )
                .map_err(database)?;
            let source_receipt_json =
                serde_json::to_string(&source_receipt).map_err(|_| integrity())?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.formal_memory_source_receipts
                        (workspace_id, canonical_memory_id, origin_m01_seq,
                         information_id, final_hash, journal_content_hash,
                         receipt_json, receipt_sha256, received_at_unix_ms)
                     VALUES ($1, $2, $3, $4, $5, $6, ($7::text)::jsonb, $8, $9)",
                    &[
                        &request.workspace_id,
                        &canonical_memory_id,
                        &origin_seq,
                        &entry.information_id,
                        &entry.final_hash,
                        &entry.journal_content_hash,
                        &source_receipt_json,
                        &source_receipt.receipt_sha256,
                        &ingested_at,
                    ],
                )
                .map_err(database)?;
            let organizer_input_json =
                serde_json::to_string(&organizer_input_storage_value(&organizer_input)?)
                    .map_err(|_| integrity())?;
            organizer_input_seq = organizer_input_seq.checked_add(1).ok_or_else(integrity)?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.formal_memory_organizer_inputs
                        (workspace_id, canonical_memory_id, input_revision,
                         organizer_input_seq, origin_kind, origin_m01_seq, memory_revision,
                         organizer_input_json,
                         organizer_input_sha256, created_at_unix_ms)
                     VALUES ($1, $2, $3, $4, 'initial', $5, $3,
                             ($6::text)::jsonb, $7, $8)",
                    &[
                        &request.workspace_id,
                        &canonical_memory_id,
                        &ingested_at,
                        &to_i64(organizer_input_seq)?,
                        &origin_seq,
                        &organizer_input_json,
                        &organizer_input.input_sha256,
                        &ingested_at,
                    ],
                )
                .map_err(database)?;
            let initial_revision_json =
                serde_json::to_string(&initial_revision).map_err(|_| integrity())?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.formal_memory_revisions
                        (workspace_id, canonical_memory_id, revision,
                         organizer_input_revision, organizer_input_sha256,
                         zones_sha256, revision_json, created_at_unix_ms)
                     VALUES ($1, $2, $3, $3, $4, $5, ($6::text)::jsonb, $7)",
                    &[
                        &request.workspace_id,
                        &canonical_memory_id,
                        &ingested_at,
                        &initial_revision.organizer_input_sha256,
                        &initial_revision.zones_sha256,
                        &initial_revision_json,
                        &ingested_at,
                    ],
                )
                .map_err(database)?;
            formal_memory_inserted_count = formal_memory_inserted_count
                .checked_add(1)
                .ok_or_else(integrity)?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.formal_memory_m01_origins
                        (workspace_id, origin_m01_seq, information_id, final_hash,
                         journal_content_hash, memory_id, experienced_at_unix_ms,
                         ingested_at_unix_ms, destination_kind, destination_id)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                    &[
                        &request.workspace_id,
                        &origin_seq,
                        &entry.information_id,
                        &entry.final_hash,
                        &entry.journal_content_hash,
                        &canonical_memory_id,
                        &entry.experienced_at_unix_ms,
                        &ingested_at,
                        &entry.destination.kind().as_str(),
                        &canonical_memory_id,
                    ],
                )
                .map_err(database)?;
            watermark = entry.origin_m01_seq;
            inserted_count = inserted_count.checked_add(1).ok_or_else(integrity)?;
            canonical_memory_ids.push(canonical_memory_id);
        }

        if inserted_count > 0 {
            let watermark_i64 = to_i64(watermark)?;
            transaction
                .execute(
                    "UPDATE yichen_xingshi.formal_memory_m01_watermarks
                     SET highest_contiguous_origin_m01_seq = $2, updated_at_unix_ms = $3
                     WHERE workspace_id = $1",
                    &[&request.workspace_id, &watermark_i64, &ingested_at],
                )
                .map_err(database)?;
            transaction
                .execute(
                    "UPDATE yichen_xingshi.formal_memory_organizer_commit_heads
                     SET highest_contiguous_organizer_input_seq = $2,
                         updated_at_unix_ms = $3
                     WHERE workspace_id = $1",
                    &[
                        &request.workspace_id,
                        &to_i64(organizer_input_seq)?,
                        &ingested_at,
                    ],
                )
                .map_err(database)?;
        }
        transaction.commit().map_err(storage)?;
        Ok(FormalMemoryM01IngestResult {
            inserted_count,
            formal_memory_inserted_count,
            duplicate_count,
            canonical_memory_ids,
            highest_contiguous_origin_m01_seq: watermark,
            source_high_watermark: request.source_high_watermark,
        })
    }

    pub fn append_temporary_knowledge(
        &self,
        request: TemporaryKnowledgeWriteRequest,
    ) -> Result<bool, XingshiFormalError> {
        request.validate()?;
        let recorded = to_i64(request.recorded_at_unix_ms)?;
        let created = to_i64(request.created_at_unix_ms)?;
        let refs = serde_json::to_string(&request.source_refs).map_err(|_| invalid_error())?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        assert_active_write_lease(
            &mut transaction,
            &request.workspace_id,
            &request.write_lease_id,
            OrganizerWriteScope::TemporaryKnowledge,
            created,
        )?;
        let inserted = transaction
            .execute(
                "INSERT INTO yichen_xingshi.temporary_knowledge_records
                    (workspace_id, knowledge_id, content, source_refs_json, recorded_at_unix_ms,
                     write_lease_id, revision, created_at_unix_ms, updated_at_unix_ms)
                 VALUES ($1, $2, $3, ($4::text)::jsonb, $5, $6, $7, $7, $7)
                 ON CONFLICT (workspace_id, knowledge_id) DO NOTHING",
                &[
                    &request.workspace_id,
                    &request.knowledge_id,
                    &request.content,
                    &refs,
                    &recorded,
                    &request.write_lease_id,
                    &created,
                ],
            )
            .map_err(database)?;
        transaction.commit().map_err(storage)?;
        Ok(inserted == 1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum M01DestinationKind {
    FormalMemory,
}

impl M01DestinationKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::FormalMemory => "formal_memory",
        }
    }
}

#[derive(Clone, Debug)]
enum PreparedM01Destination {
    FormalMemory {
        sequence_alias: String,
        source_path_ref: String,
        content: String,
        context_json: String,
        source_refs_json: String,
        source_thread_id: Option<String>,
        source_run_id: Option<String>,
        source_event_id: Option<String>,
    },
}

impl PreparedM01Destination {
    const fn kind(&self) -> M01DestinationKind {
        match self {
            Self::FormalMemory { .. } => M01DestinationKind::FormalMemory,
        }
    }
}

#[derive(Debug)]
struct PreparedM01FormalMemoryEntry {
    origin_m01_seq: u64,
    information_id: String,
    final_hash: String,
    journal_content_hash: String,
    experienced_at_unix_ms: i64,
    inline_snapshot: Value,
    destination: PreparedM01Destination,
    audit_source: Option<M01AuditSource>,
}

#[derive(Debug)]
struct M01AuditSource {
    job_id: String,
    required_parent: Option<(String, String)>,
    task_boundary_owner: Option<M01TaskBoundaryOwner>,
}

#[derive(Debug)]
struct M01TaskBoundaryOwner {
    database_workspace_id: String,
    formal_run_id: String,
    generation: u64,
    task_kind: FormalTaskKind,
}

struct ReadingIncrementFenceReleaseGuard<'a> {
    store: &'a PostgresXingshiFormalStore,
    request: ReleaseReadingIncrementFenceRequest,
    armed: bool,
}

impl ReadingIncrementFenceReleaseGuard<'_> {
    fn release(&mut self) -> Result<(), XingshiFormalError> {
        if !self.armed {
            return Ok(());
        }
        self.store
            .release_reading_increment_fence(self.request.clone())?;
        self.armed = false;
        Ok(())
    }
}

impl Drop for ReadingIncrementFenceReleaseGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self
                .store
                .release_reading_increment_fence(self.request.clone());
        }
    }
}

/// Formats the immutable public memory identity in the workspace's local
/// civil time. The ordinal is allocated separately under the workspace/date
/// PostgreSQL lock; it is deliberately independent of wall-clock ordering.
pub fn format_canonical_memory_id(
    experienced_at_unix_ms: u64,
    timezone_name: &str,
    local_date_ordinal: u64,
) -> Result<String, XingshiFormalError> {
    if experienced_at_unix_ms == 0
        || !(1..=FORMAL_MEMORY_MAX_LOCAL_DATE_ORDINAL).contains(&local_date_ordinal)
    {
        return invalid();
    }
    let timezone = timezone_name.parse::<Tz>().map_err(|_| invalid_error())?;
    let instant = Utc
        .timestamp_millis_opt(to_i64(experienced_at_unix_ms)?)
        .single()
        .ok_or_else(invalid_error)?;
    let local = instant.with_timezone(&timezone);
    let offset_seconds = local.offset().fix().local_minus_utc();
    if offset_seconds % 60 != 0 {
        return invalid();
    }
    let sign = if offset_seconds < 0 { '-' } else { '+' };
    let absolute_minutes = offset_seconds.unsigned_abs() / 60;
    let offset_hours = absolute_minutes / 60;
    let offset_minutes = absolute_minutes % 60;
    if offset_hours > 23 {
        return invalid();
    }
    let id = format!(
        "{}{}{:02}{:02}-{}",
        local.format("%Y%m%d-%H%M%S%3f"),
        sign,
        offset_hours,
        offset_minutes,
        encode_memory_ordinal(local_date_ordinal)?,
    );
    validate_canonical_memory_id(&id)?;
    Ok(id)
}

pub fn validate_canonical_memory_id(value: &str) -> Result<(), XingshiFormalError> {
    if value.len() != 24 + FORMAL_MEMORY_ORDINAL_WIDTH
        || value.as_bytes().get(8) != Some(&b'-')
        || !matches!(value.as_bytes().get(18), Some(b'+') | Some(b'-'))
        || value.as_bytes().get(23) != Some(&b'-')
        || !value[..8].bytes().all(|byte| byte.is_ascii_digit())
        || !value[9..18].bytes().all(|byte| byte.is_ascii_digit())
        || !value[19..23].bytes().all(|byte| byte.is_ascii_digit())
        || !value[24..]
            .bytes()
            .all(|byte| FORMAL_MEMORY_ORDINAL_ALPHABET.contains(&byte))
    {
        return invalid();
    }
    let ordinal = decode_memory_ordinal(&value[24..])?;
    if ordinal == 0 || chrono::DateTime::parse_from_str(&value[..23], "%Y%m%d-%H%M%S%3f%z").is_err()
    {
        return invalid();
    }
    Ok(())
}

fn encode_memory_ordinal(mut ordinal: u64) -> Result<String, XingshiFormalError> {
    if !(1..=FORMAL_MEMORY_MAX_LOCAL_DATE_ORDINAL).contains(&ordinal) {
        return invalid();
    }
    let mut encoded = [b'0'; FORMAL_MEMORY_ORDINAL_WIDTH];
    for slot in encoded.iter_mut().rev() {
        *slot = FORMAL_MEMORY_ORDINAL_ALPHABET[(ordinal & 31) as usize];
        ordinal >>= 5;
    }
    if ordinal != 0 {
        return invalid();
    }
    String::from_utf8(encoded.to_vec()).map_err(|_| integrity())
}

fn decode_memory_ordinal(value: &str) -> Result<u64, XingshiFormalError> {
    if value.len() != FORMAL_MEMORY_ORDINAL_WIDTH {
        return invalid();
    }
    let mut ordinal = 0_u64;
    for byte in value.bytes() {
        let digit = FORMAL_MEMORY_ORDINAL_ALPHABET
            .iter()
            .position(|candidate| *candidate == byte)
            .ok_or_else(invalid_error)? as u64;
        ordinal = ordinal
            .checked_mul(32)
            .and_then(|current| current.checked_add(digit))
            .ok_or_else(invalid_error)?;
    }
    if ordinal == 0 || ordinal > FORMAL_MEMORY_MAX_LOCAL_DATE_ORDINAL {
        return invalid();
    }
    Ok(ordinal)
}

pub fn validate_memory_id_or_alias(value: &str) -> Result<(), XingshiFormalError> {
    if validate_canonical_memory_id(value).is_ok() {
        return Ok(());
    }
    validate_identifier(value)
}

pub fn render_formal_memory_zones(zones: &FormalMemoryZones) -> Result<String, XingshiFormalError> {
    zones.validate()?;
    let value = serde_json::to_value(zones).map_err(|_| invalid_error())?;
    String::from_utf8(canonical_value_bytes(&value)?).map_err(|_| integrity())
}

fn formal_memory_zones_from_m01(
    canonical_memory_id: &str,
    entry: &FormalMemoryM01PageEntry,
) -> Result<FormalMemoryZones, XingshiFormalError> {
    validate_canonical_memory_id(canonical_memory_id)?;
    let snapshot = entry
        .inline_snapshot
        .as_object()
        .ok_or_else(invalid_error)?;
    let path = snapshot
        .get("path")
        .and_then(Value::as_object)
        .ok_or_else(invalid_error)?;
    let path = FormalMemoryPathZone {
        ingress_domain: required_m01_text(path, "ingress_domain")?.to_owned(),
        stable_endpoint: required_m01_text(path, "stable_endpoint")?.to_owned(),
        activity_scope: required_m01_text(path, "activity_scope")?.to_owned(),
    };
    let memory_type = format!(
        "{}.{}",
        required_m01_text(snapshot, "direction")?,
        required_m01_text(snapshot, "category")?,
    );
    let actor = snapshot.get("actor").cloned().ok_or_else(invalid_error)?;
    if !actor.is_object() {
        return invalid();
    }
    let mut missing_fields = BTreeSet::new();
    let source_proof = snapshot.get("source_proof").cloned().unwrap_or_else(|| {
        missing_fields.insert("source_proof");
        Value::Null
    });
    let raw_evidence = snapshot.get("raw_evidence").cloned().unwrap_or_else(|| {
        missing_fields.insert("raw_evidence");
        Value::Null
    });
    let source_revision = snapshot.get("source_revision").cloned().unwrap_or_else(|| {
        missing_fields.insert("source_revision");
        Value::Null
    });
    let identity_snapshot = snapshot.get("identity").cloned().unwrap_or_else(|| {
        missing_fields.insert("identity");
        Value::Null
    });
    let processing_annotations = m01_processing_annotations(snapshot)?;
    let source_identity = FormalMemorySourceIdentityZone {
        actor,
        source: serde_json::json!({
            "information_id": entry.information_id,
            "final_hash": entry.final_hash,
            "source_revision": source_revision,
            "source_proof": source_proof,
            "raw_evidence": raw_evidence,
            "runtime": snapshot.get("runtime").cloned().unwrap_or(Value::Null),
            "processing_annotations": processing_annotations,
        }),
        identity_snapshot,
    };
    let body_parts = snapshot
        .get("content")
        .and_then(Value::as_array)
        .filter(|parts| !parts.is_empty())
        .ok_or_else(invalid_error)?
        .clone();
    if body_parts.iter().any(|part| !part.is_object()) {
        return invalid();
    }
    let mut relations = match snapshot.get("relations") {
        Some(Value::Array(relations)) if relations.iter().all(Value::is_object) => {
            relations.clone()
        }
        None => {
            missing_fields.insert("relations");
            Vec::new()
        }
        _ => return invalid(),
    };
    if let Some(runtime) = snapshot.get("runtime").and_then(Value::as_object) {
        for correlation_kind in [
            "automation_id",
            "interaction_id",
            "responsibility_id",
            "run_id",
            "step_id",
            "tool_call_id",
            "workbench_id",
        ] {
            if let Some(target_id) = runtime
                .get(correlation_kind)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
            {
                relations.push(serde_json::json!({
                    "relation_type": "runtime_correlation",
                    "correlation_kind": correlation_kind,
                    "target_id": target_id,
                }));
            }
        }
    }
    let (source_status, reasons) = match snapshot.get("completeness") {
        Some(Value::Object(completeness)) => {
            let status = required_m01_text(completeness, "status")?;
            let reasons = completeness
                .get("reasons")
                .and_then(Value::as_array)
                .ok_or_else(invalid_error)?
                .clone();
            if reasons.iter().any(|reason| !reason.is_string()) {
                return invalid();
            }
            (Some(status), reasons)
        }
        None => {
            missing_fields.insert("completeness");
            (None, Vec::new())
        }
        _ => return invalid(),
    };
    let source_state = match source_status {
        Some("complete") => FormalMemoryStatusState::Complete,
        Some("degraded") => FormalMemoryStatusState::Partial,
        Some("conflict") => FormalMemoryStatusState::Conflict,
        Some("damaged_placeholder") => FormalMemoryStatusState::Damaged,
        Some(_) => return invalid(),
        None => FormalMemoryStatusState::Partial,
    };
    let state = if source_state == FormalMemoryStatusState::Complete && !missing_fields.is_empty() {
        FormalMemoryStatusState::Partial
    } else {
        source_state
    };
    let objective_report = (state != FormalMemoryStatusState::Complete).then(|| {
        serde_json::json!({
            "source_completeness_status": source_status,
            "reasons": reasons,
            "missing_fields": missing_fields.into_iter().collect::<Vec<_>>(),
        })
    });
    let zones = FormalMemoryZones {
        zone_schema_version: FORMAL_MEMORY_ZONE_SCHEMA_VERSION,
        canonical_memory_id: canonical_memory_id.to_owned(),
        path,
        memory_type,
        source_identity,
        body_parts,
        relations,
        memory_status: FormalMemoryStatusZone {
            state,
            objective_report,
        },
    };
    zones.validate()?;
    Ok(zones)
}

pub(crate) fn validate_m01_memory_import(entry: &FormalMemoryM01PageEntry) -> Result<(), XingshiFormalError> {
    prepare_m01_formal_memory_entry(entry)?;
    let canonical_id = format_canonical_memory_id(to_u64(m01_boundary_at_unix_ms(&entry.inline_snapshot)?)?, "UTC", 1)?;
    formal_memory_zones_from_m01(&canonical_id, entry)?;
    Ok(())
}

fn m01_processing_annotations(
    snapshot: &serde_json::Map<String, Value>,
) -> Result<Vec<Value>, XingshiFormalError> {
    let Some(extensions) = snapshot.get("extensions") else {
        return Ok(Vec::new());
    };
    let extensions = extensions.as_array().ok_or_else(invalid_error)?;
    let mut annotations = Vec::new();
    for extension in extensions {
        let extension = extension.as_object().ok_or_else(invalid_error)?;
        if extension.get("namespace").and_then(Value::as_str) != Some("beichen.connector")
            || extension.get("type_name").and_then(Value::as_str) != Some("inbound_handling")
        {
            continue;
        }
        if extension.get("version").and_then(Value::as_str) != Some("1")
            || extension.get("visibility").and_then(Value::as_str) != Some("model_eligible")
        {
            return invalid();
        }
        let value = extension
            .get("value")
            .and_then(Value::as_object)
            .ok_or_else(invalid_error)?;
        if value.len() != 2
            || value
                .keys()
                .any(|key| !matches!(key.as_str(), "main_prompt_eligible" | "annotations"))
        {
            return invalid();
        }
        value
            .get("main_prompt_eligible")
            .and_then(Value::as_bool)
            .ok_or_else(invalid_error)?;
        let values = value
            .get("annotations")
            .and_then(Value::as_array)
            .ok_or_else(invalid_error)?;
        if values.len() > 8 {
            return invalid();
        }
        for annotation in values {
            let annotation = annotation.as_object().ok_or_else(invalid_error)?;
            let allowed = ["code", "note", "reason", "policy_revision"];
            if annotation.len() != allowed.len()
                || annotation
                    .keys()
                    .any(|key| !allowed.contains(&key.as_str()))
            {
                return invalid();
            }
            annotations.push(serde_json::json!({
                "code": bounded_annotation_token(annotation, "code", 64)?,
                "note": bounded_annotation_text(annotation, "note", 64)?,
                "reason": bounded_annotation_token(annotation, "reason", 64)?,
                "policy_revision": bounded_annotation_token(
                    annotation,
                    "policy_revision",
                    128,
                )?,
            }));
        }
    }
    Ok(annotations)
}

fn bounded_annotation_token(
    value: &serde_json::Map<String, Value>,
    key: &str,
    max_bytes: usize,
) -> Result<String, XingshiFormalError> {
    let text = bounded_annotation_text(value, key, max_bytes)?;
    if !text.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-' | b'@' | b'/')
    }) {
        return invalid();
    }
    Ok(text)
}

fn bounded_annotation_text(
    value: &serde_json::Map<String, Value>,
    key: &str,
    max_bytes: usize,
) -> Result<String, XingshiFormalError> {
    let text = value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| {
            !text.is_empty() && text.len() <= max_bytes && !text.chars().any(char::is_control)
        })
        .ok_or_else(invalid_error)?;
    Ok(text.to_owned())
}

fn required_m01_text<'a>(
    object: &'a serde_json::Map<String, Value>,
    field: &str,
) -> Result<&'a str, XingshiFormalError> {
    object
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(invalid_error)
}

fn allocate_canonical_memory_identity(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    experienced_at_unix_ms: u64,
    allocated_at_unix_ms: u64,
) -> Result<(String, String, u64), XingshiFormalError> {
    let timezone_name = transaction
        .query_opt(
            "SELECT timezone_name FROM yichen_xingshi.formal_settings
             WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(storage)?
        .map(|row| {
            row.try_get::<_, String>(0)
                .map_err(|_| row_decode_integrity())
        })
        .transpose()?
        .ok_or_else(integrity)?;
    let probe = format_canonical_memory_id(experienced_at_unix_ms, &timezone_name, 1)?;
    let workspace_local_date = probe[..8].to_owned();
    let allocated_at = to_i64(allocated_at_unix_ms)?;
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.formal_memory_local_date_ordinals
                (workspace_id, workspace_local_date, last_allocated_ordinal,
                 updated_at_unix_ms)
             VALUES ($1, $2, 0, $3)
             ON CONFLICT (workspace_id, workspace_local_date) DO NOTHING",
            &[&workspace_id, &workspace_local_date, &allocated_at],
        )
        .map_err(database)?;
    let prior = transaction
        .query_one(
            "SELECT last_allocated_ordinal
             FROM yichen_xingshi.formal_memory_local_date_ordinals
             WHERE workspace_id = $1 AND workspace_local_date = $2
             FOR UPDATE",
            &[&workspace_id, &workspace_local_date],
        )
        .map_err(storage)?
        .get::<_, i64>(0);
    let ordinal = to_u64(prior)?
        .checked_add(1)
        .filter(|value| *value <= FORMAL_MEMORY_MAX_LOCAL_DATE_ORDINAL)
        .ok_or_else(integrity)?;
    transaction
        .execute(
            "UPDATE yichen_xingshi.formal_memory_local_date_ordinals
             SET last_allocated_ordinal = $3, updated_at_unix_ms = $4
             WHERE workspace_id = $1 AND workspace_local_date = $2",
            &[
                &workspace_id,
                &workspace_local_date,
                &to_i64(ordinal)?,
                &allocated_at,
            ],
        )
        .map_err(database)?;
    let canonical_memory_id =
        format_canonical_memory_id(experienced_at_unix_ms, &timezone_name, ordinal)?;
    Ok((canonical_memory_id, workspace_local_date, ordinal))
}

fn build_m01_memory_closure(
    workspace_id: &str,
    canonical_memory_id: &str,
    entry: &FormalMemoryM01PageEntry,
    zones: FormalMemoryZones,
    received_at_unix_ms: u64,
) -> Result<
    (
        FormalMemorySourceReceipt,
        FormalMemoryOrganizerInput,
        FormalMemoryInitialRevision,
    ),
    XingshiFormalError,
> {
    let mut receipt = FormalMemorySourceReceipt {
        receipt_schema_version: 1,
        canonical_memory_id: canonical_memory_id.to_owned(),
        workspace_id: workspace_id.to_owned(),
        origin_m01_seq: entry.origin_m01_seq,
        information_id: entry.information_id.clone(),
        final_hash: entry.final_hash.clone(),
        journal_content_hash: entry.journal_content_hash.clone(),
        received_at_unix_ms,
        receipt_sha256: String::new(),
    };
    receipt.receipt_sha256 = canonical_sha256_without_field(&receipt, "receipt_sha256")?;
    let mut organizer_input = FormalMemoryOrganizerInput {
        input_schema_version: 1,
        input_revision: received_at_unix_ms,
        canonical_memory_id: canonical_memory_id.to_owned(),
        origin_m01_seq: entry.origin_m01_seq,
        information_id: entry.information_id.clone(),
        final_hash: entry.final_hash.clone(),
        journal_content_hash: entry.journal_content_hash.clone(),
        final_standard_information: entry.inline_snapshot.clone(),
        zones: zones.clone(),
        renderer_version: FORMAL_MEMORY_RENDERER_VERSION.to_owned(),
        projection_version: FORMAL_MEMORY_PROJECTION_VERSION.to_owned(),
        input_sha256: String::new(),
    };
    organizer_input.input_sha256 =
        canonical_sha256_without_field(&organizer_input, "input_sha256")?;
    let initial_revision = FormalMemoryInitialRevision {
        revision_schema_version: 1,
        canonical_memory_id: canonical_memory_id.to_owned(),
        revision: received_at_unix_ms,
        organizer_input_revision: received_at_unix_ms,
        organizer_input_sha256: organizer_input.input_sha256.clone(),
        zones_sha256: sha256_bytes(&canonical_value_bytes(
            &serde_json::to_value(&zones).map_err(|_| invalid_error())?,
        )?),
        created_at_unix_ms: received_at_unix_ms,
        maintenance: None,
    };
    Ok((receipt, organizer_input, initial_revision))
}

fn canonical_sha256_without_field<T: Serialize>(
    value: &T,
    field: &str,
) -> Result<String, XingshiFormalError> {
    let mut value = serde_json::to_value(value).map_err(|_| invalid_error())?;
    value
        .as_object_mut()
        .ok_or_else(invalid_error)?
        .remove(field)
        .ok_or_else(invalid_error)?;
    Ok(sha256_bytes(&canonical_value_bytes(&value)?))
}

fn validate_m01_final_standard_information(
    entry: &FormalMemoryM01PageEntry,
) -> Result<(), XingshiFormalError> {
    let snapshot = entry
        .inline_snapshot
        .as_object()
        .ok_or_else(invalid_error)?;
    if snapshot.get("schema_name").and_then(Value::as_str)
        != Some("beichen.final_standard_information")
        || snapshot.get("schema_version").and_then(Value::as_str) != Some("1.0")
        || snapshot.get("information_id").and_then(Value::as_str) != Some(&entry.information_id)
        || snapshot.get("final_hash").and_then(Value::as_str) != Some(&entry.final_hash)
        || !snapshot.get("content").is_some_and(Value::is_array)
        || !snapshot.get("path").is_some_and(Value::is_object)
    {
        return invalid();
    }
    let category = snapshot
        .get("category")
        .and_then(Value::as_str)
        .ok_or_else(invalid_error)?;
    classify_m01_destination_kind(category)?;
    // M01 validates `final_hash` over its typed Python representation before
    // journaling. Its JSON projection may normalize timestamp precision, so
    // recomputing it over `inline_snapshot` here would reject a valid durable
    // source. We retain the supplied immutable hash as the cross-runtime
    // identity and only accept exact source-field equality.
    if canonical_value_bytes(&entry.inline_snapshot)
        .map_err(|_| invalid_error())?
        .len()
        > MAX_FORMAL_MEMORY_LOGICAL_BYTES
    {
        return Err(XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::InvalidRequest,
            "xingshi.formal_memory.logical_budget_exceeded",
        ));
    }
    m01_boundary_at_unix_ms(&entry.inline_snapshot)?;
    Ok(())
}

fn m01_formal_audit_source(snapshot: &Value) -> Option<M01AuditSource> {
    let path = snapshot.get("path")?;
    if path.get("ingress_domain")?.as_str()? != "system_internal"
        || path.get("stable_endpoint")?.as_str()? != "module:xingshi_graph"
    {
        return None;
    }
    let job_id = path
        .get("activity_scope")?
        .as_str()?
        .strip_prefix("activity:")?;
    let suffix = job_id.strip_prefix("xjob_")?;
    if suffix.len() != 32
        || !suffix
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return None;
    }
    let mut markers = snapshot
        .get("extensions")?
        .as_array()?
        .iter()
        .filter(|item| {
            item["namespace"] == "beichen.xingshi" && item["type_name"] == "formal_audit"
        });
    let marker = markers.next()?;
    if markers.next().is_some() {
        return None;
    }
    let marker = marker.as_object()?;
    let value = marker.get("value")?.as_object()?;
    if marker.len() != 5
        || marker.get("namespace")?.as_str()? != "beichen.xingshi"
        || marker.get("type_name")?.as_str()? != "formal_audit"
        || marker.get("version")?.as_str()? != "1"
        || marker.get("visibility")?.as_str()? != "fact_only"
        || value.len() != 1
        || value.get("job_id")?.as_str()? != job_id
    {
        return None;
    }
    let proof = snapshot.get("source_proof")?;
    let binding = (
        snapshot.get("direction")?.as_str()?,
        snapshot.get("category")?.as_str()?,
        proof.get("adapter")?.as_str()?,
        proof.get("connector_id")?.as_str()?,
        proof.get("protocol")?.as_str()?,
    );
    if binding
        == (
            "inbound",
            "automation_wakeup",
            "xingshi_formal",
            "xingshi_graph",
            "xingshi_formal",
        )
    {
        let external = proof
            .get("external_message_id")?
            .as_str()?
            .split(':')
            .collect::<Vec<_>>();
        if external.len() != 5
            || external[0] != "xsf"
            || external[1] != job_id
            || external[2].is_empty()
            || external[2].len() > 128
            || !external[2].is_ascii()
            || external[3].strip_prefix('a')?.parse::<u32>().ok()? == 0
            || validate_hash(external[4]).is_err()
        {
            return None;
        }
        return Some(M01AuditSource {
            job_id: job_id.to_owned(),
            required_parent: None,
            task_boundary_owner: None,
        });
    }
    let derived = matches!(
        binding,
        (
            "outbound",
            "beichen_expression",
            "xingshi_formal",
            "xingshi_formal",
            "xingshi_formal",
        ) | (
            "internal",
            "system_notification",
            "beichen.runtime",
            "beichen.runtime.lifecycle",
            "runtime-lifecycle-v1",
        ) | (
            "internal",
            "beichen_thought",
            "beichen.model_output_adapter",
            "beichen.llm_gateway",
            "provider-reasoning-output-v1",
        ) | (
            "internal",
            "system_notification",
            "beichen.runtime.outbox",
            "beichen.response_delivery",
            "response-outbox-v1",
        )
    );
    if !derived {
        return None;
    }
    let mut parents = snapshot
        .get("relations")?
        .as_array()?
        .iter()
        .filter(|relation| relation["kind"] == "reply");
    let parent = parents.next()?;
    if parents.next().is_some() {
        return None;
    }
    let information_id = parent.get("reference_id")?.as_str()?;
    let final_hash = parent.get("reference_revision")?.as_str()?;
    if information_id.is_empty() || information_id.len() > 512 || validate_hash(final_hash).is_err()
    {
        return None;
    }
    Some(M01AuditSource {
        job_id: job_id.to_owned(),
        required_parent: Some((information_id.to_owned(), final_hash.to_owned())),
        task_boundary_owner: None,
    })
}

fn archive_reasoning_audit_source(snapshot: &Value) -> Option<M01AuditSource> {
    if snapshot.get("category")?.as_str()? != "beichen_thought"
        || snapshot.get("direction")?.as_str()? != "internal"
        || snapshot.pointer("/source_proof/adapter")?.as_str()? != "beichen.model_output_adapter"
        || snapshot.pointer("/source_proof/connector_id")?.as_str()? != "beichen.llm_gateway"
        || snapshot.pointer("/source_proof/protocol")?.as_str()? != "provider-reasoning-output-v1" {
        return None;
    }
    let source = m01_formal_audit_source(snapshot)?;
    source.required_parent.as_ref()?;
    Some(source)
}

fn m01_task_boundary_audit_source(snapshot: &Value) -> Result<Option<M01AuditSource>, XingshiFormalError> {
    let markers = snapshot.get("extensions").and_then(Value::as_array).into_iter().flatten()
        .filter(|extension| extension.get("namespace").and_then(Value::as_str) == Some("beichen.xingshi")
            && extension.get("type_name").and_then(Value::as_str) == Some("task_boundary_audit"))
        .collect::<Vec<_>>();
    let rejected = || XingshiFormalError::with_diagnostic_code(
        XingshiFormalErrorKind::InvalidRequest, "xingshi.formal_memory.task_boundary_proof_invalid",
    );
    if markers.is_empty() {
        let boundary_notice = snapshot.get("content").and_then(Value::as_array).into_iter().flatten()
            .any(|part| part.get("content_type").and_then(Value::as_str) == Some("legacy.system.beichen.xingshi.notice")
                && matches!(part.pointer("/data/data/notice/kind").and_then(Value::as_str),
                    Some("task_boundary_start" | "task_boundary_end")));
        if boundary_notice && snapshot.pointer("/path/stable_endpoint").and_then(Value::as_str)
            == Some("module:beichen.xingshi.notice") {
            return Err(rejected());
        }
        return Ok(None);
    }
    if markers.len() != 1 { return Err(rejected()); }
    let marker = markers[0];
    if marker.get("version").and_then(Value::as_str) != Some("1")
        || marker.get("visibility").and_then(Value::as_str) != Some("fact_only") {
        return Err(rejected());
    }
    let value = marker.get("value").and_then(Value::as_object).ok_or_else(rejected)?;
    let fields = ["schema_version", "notice_id", "source_id", "actor_id", "workspace_id",
        "database_workspace_id", "formal_run_id", "generation", "task_kind", "phase", "phase_version",
        "outcome_id", "frozen_boundary_text_sha256", "trusted_host_scope"];
    if value.len() != fields.len() || fields.iter().any(|field| !value.contains_key(*field))
        || value["schema_version"].as_u64() != Some(1) || value["phase_version"].as_u64() != Some(1) {
        return Err(rejected());
    }
    let string = |field: &str| -> Result<&str, XingshiFormalError> {
        value.get(field).and_then(Value::as_str).filter(|text| !text.is_empty()).ok_or_else(rejected)
    };
    let notice_id = string("notice_id")?;
    let source_id = string("source_id")?;
    let actor_id = string("actor_id")?;
    let workspace_id = string("workspace_id")?;
    let database_workspace_id = string("database_workspace_id")?;
    let formal_run_id = string("formal_run_id")?;
    let phase = string("phase")?;
    let generation = value["generation"].as_u64().filter(|number| *number > 0).ok_or_else(rejected)?;
    let task_kind = FormalTaskKind::parse(string("task_kind")?).map_err(|_| rejected())?;
    validate_identifier(database_workspace_id).map_err(|_| rejected())?;
    validate_identifier(formal_run_id).map_err(|_| rejected())?;
    validate_hash(notice_id).map_err(|_| rejected())?;
    let suffix = match phase {
        "start" if value["outcome_id"].is_null() => "1",
        "end" => {
            let outcome = string("outcome_id")?;
            validate_hash(outcome).map_err(|_| rejected())?;
            outcome
        }
        _ => return Err(rejected()),
    };
    let kind = format!("task_boundary_{phase}");
    let expected_source = format!("{formal_run_id}:{generation}:{phase}:{suffix}");
    let expected_notice_id = sha256_bytes(format!("{kind}\0{actor_id}\0{workspace_id}\0{source_id}").as_bytes());
    let activity = format!("xingshi-notice:{actor_id}:{workspace_id}");
    let scope = value["trusted_host_scope"].as_object().ok_or_else(rejected)?;
    let scope_fields = ["owner_id", "principal_id", "workspace_id", "desktop_session_id", "desktop_worker_generation"];
    if scope.len() != scope_fields.len() || scope_fields.iter().any(|field| !scope.contains_key(*field))
        || scope.get("owner_id").and_then(Value::as_str) != Some(actor_id)
        || scope.get("workspace_id").and_then(Value::as_str) != Some(workspace_id)
        || !scope.get("desktop_worker_generation").and_then(Value::as_u64).is_some_and(|number| number > 0)
        || ["principal_id", "desktop_session_id"].iter().any(|field|
            !scope.get(*field).and_then(Value::as_str).is_some_and(|text| !text.is_empty()))
        || source_id != expected_source || notice_id != expected_notice_id
        || snapshot.get("category").and_then(Value::as_str) != Some("system_notification")
        || snapshot.get("direction").and_then(Value::as_str) != Some("inbound")
        || snapshot.pointer("/path/ingress_domain").and_then(Value::as_str) != Some("system_internal")
        || snapshot.pointer("/path/stable_endpoint").and_then(Value::as_str) != Some("module:beichen.xingshi.notice")
        || snapshot.pointer("/path/activity_scope").and_then(Value::as_str) != Some(format!("activity:{activity}").as_str())
        || snapshot.pointer("/actor/kind").and_then(Value::as_str) != Some("service")
        || snapshot.pointer("/actor/channel_account_id").and_then(Value::as_str) != Some("beichen.xingshi.notice")
        || snapshot.pointer("/target/kind").and_then(Value::as_str) != Some("internal")
        || snapshot.pointer("/target/target_id").and_then(Value::as_str) != Some(activity.as_str())
        || snapshot.pointer("/target/thread_id").and_then(Value::as_str) != Some(notice_id) {
        return Err(rejected());
    }
    for (field, expected) in [("adapter", "beichen_internal"), ("connector_id", "beichen.xingshi.notice"),
        ("protocol", "beichen_internal"), ("normalization_version", "legacy-inbound-event-v1"),
        ("external_message_id", notice_id)] {
        if snapshot.get("source_proof").and_then(|proof| proof.get(field)).and_then(Value::as_str) != Some(expected) {
            return Err(rejected());
        }
    }
    let content = snapshot.get("content").and_then(Value::as_array).ok_or_else(rejected)?;
    if content.len() != 2 || content[0].get("kind").and_then(Value::as_str) != Some("text")
        || content[1].get("kind").and_then(Value::as_str) != Some("structured")
        || content[1].get("content_type").and_then(Value::as_str) != Some("legacy.system.beichen.xingshi.notice") {
        return Err(rejected());
    }
    let text = content[0].get("text").and_then(Value::as_str).ok_or_else(rejected)?;
    let body_sha256 = string("frozen_boundary_text_sha256")?;
    let data = content[1].pointer("/data/data").and_then(Value::as_object).ok_or_else(rejected)?;
    let notice = data.get("notice").and_then(Value::as_object).ok_or_else(rejected)?;
    let notice_data = notice.get("data").and_then(Value::as_object).ok_or_else(rejected)?;
    let frozen_data: Value = serde_json::from_str(text.rsplit('\n').next().ok_or_else(rejected)?)
        .map_err(|_| rejected())?;
    if text.len() > 32_768 || sha256_bytes(text.as_bytes()) != body_sha256
        || frozen_data.as_object() != Some(notice_data)
        || notice.get("schema_version").and_then(Value::as_u64) != Some(1)
        || notice_data.get("schema_version").and_then(Value::as_u64) != Some(1)
        || content[1].pointer("/data/event_name").and_then(Value::as_str) != Some("beichen.xingshi.notice")
        || data.get("frozen_boundary_text").and_then(Value::as_str) != Some(text)
        || data.get("frozen_boundary_text_sha256").and_then(Value::as_str) != Some(body_sha256)
        || notice.get("kind").and_then(Value::as_str) != Some(kind.as_str())
        || ["notice_id", "source_id", "actor_id", "workspace_id"].iter().any(|field| notice.get(*field) != value.get(*field))
        || ["database_workspace_id", "formal_run_id", "generation", "task_kind", "phase", "phase_version"]
            .iter().any(|field| notice_data.get(*field) != value.get(*field))
        || notice_data.get("outcome_id").unwrap_or(&Value::Null) != &value["outcome_id"] {
        return Err(rejected());
    }
    let job_id = notice_data.get("queue_job_id").and_then(Value::as_str).ok_or_else(rejected)?;
    if job_id.strip_prefix("xjob_").is_none_or(|suffix| suffix.len() != 32
        || !suffix.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())) {
        return Err(rejected());
    }
    Ok(Some(M01AuditSource {
        job_id: job_id.to_owned(), required_parent: None,
        task_boundary_owner: Some(M01TaskBoundaryOwner { database_workspace_id: database_workspace_id.to_owned(),
            formal_run_id: formal_run_id.to_owned(), generation, task_kind }),
    }))
}

fn assert_m01_task_boundary_owner(
    transaction: &mut Transaction<'_>, workspace_id: &str, audit: &M01AuditSource,
) -> Result<(), XingshiFormalError> {
    let Some(owner) = &audit.task_boundary_owner else { return Ok(()); };
    let unavailable = || XingshiFormalError::with_diagnostic_code(
        XingshiFormalErrorKind::InvalidTransition, "xingshi.formal_memory.task_boundary_owner_unavailable",
    );
    if owner.database_workspace_id != workspace_id { return Err(unavailable()); }
    let run = transaction.query_opt("SELECT job_id, generation, task_kind FROM yichen_xingshi.formal_runs
        WHERE workspace_id=$1 AND run_id=$2", &[&workspace_id, &owner.formal_run_id])
        .map_err(storage)?.ok_or_else(unavailable)?;
    if run.get::<_, String>("job_id") != audit.job_id || to_u64(run.get("generation"))? != owner.generation
        || run.get::<_, String>("task_kind") != owner.task_kind.as_str() {
        return Err(unavailable());
    }
    Ok(())
}

fn prepare_m01_formal_memory_entry(
    entry: &FormalMemoryM01PageEntry,
) -> Result<PreparedM01FormalMemoryEntry, XingshiFormalError> {
    entry.validate()?;
    let snapshot = entry
        .inline_snapshot
        .as_object()
        .ok_or_else(invalid_error)?;
    let experienced_at_unix_ms = m01_boundary_at_unix_ms(&entry.inline_snapshot)?;
    let category = snapshot
        .get("category")
        .and_then(Value::as_str)
        .ok_or_else(invalid_error)?;
    classify_m01_destination_kind(category)?;
    let path = snapshot.get("path").ok_or_else(invalid_error)?;
    let path_hash = sha256_bytes(&canonical_value_bytes(path).map_err(|_| integrity())?);
    let context = serde_json::json!({
                "schema_version": 1,
                "source": FORMAL_MEMORY_M01_SOURCE,
                "origin_m01_seq": entry.origin_m01_seq,
                "information_id": entry.information_id,
                "final_hash": entry.final_hash,
                "category": snapshot.get("category"),
                "direction": snapshot.get("direction"),
                "boundary_at": m01_boundary_at_text(snapshot)?,
                "experience_order": snapshot.get("experience_order"),
                "path": path,
                "actor": snapshot.get("actor"),
                "target": snapshot.get("target"),
                "audience": snapshot.get("audience"),
                "runtime": snapshot.get("runtime"),
                "source_revision": snapshot.get("source_revision"),
    });
    // The short M01 sequence alias is the stable source reference used by
    // business rows; the typed source closure remains in source_identity.
    let source_refs = serde_json::json!([format!("m01:{}", entry.origin_m01_seq)]);
    let destination = PreparedM01Destination::FormalMemory {
        sequence_alias: format!("m01:{}", entry.origin_m01_seq),
        source_path_ref: format!("m01-path:{path_hash}"),
        content: m01_complete_content(snapshot)?,
        context_json: serde_json::to_string(&context).map_err(|_| invalid_error())?,
        source_refs_json: serde_json::to_string(&source_refs).map_err(|_| invalid_error())?,
        source_thread_id: snapshot
            .get("target")
            .and_then(Value::as_object)
            .and_then(|target| target.get("thread_id"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        source_run_id: snapshot
            .get("runtime")
            .and_then(Value::as_object)
            .and_then(|runtime| runtime.get("run_id"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        source_event_id: snapshot
            .get("source_proof")
            .and_then(Value::as_object)
            .and_then(|proof| proof.get("external_message_id"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
    };
    Ok(PreparedM01FormalMemoryEntry {
        origin_m01_seq: entry.origin_m01_seq,
        information_id: entry.information_id.clone(),
        final_hash: entry.final_hash.clone(),
        journal_content_hash: entry.journal_content_hash.clone(),
        experienced_at_unix_ms,
        inline_snapshot: entry.inline_snapshot.clone(),
        destination,
        audit_source: m01_formal_audit_source(&entry.inline_snapshot)
            .or(m01_task_boundary_audit_source(&entry.inline_snapshot)?),
    })
}

fn m01_origin_matches(existing: &Row, entry: &PreparedM01FormalMemoryEntry) -> bool {
    if existing.get::<_, String>("destination_kind") == "audit_only" {
        return existing.get::<_, String>("information_id") == entry.information_id
            && existing.get::<_, String>("final_hash") == entry.final_hash
            && existing.get::<_, String>("journal_content_hash") == entry.journal_content_hash
            && existing.get::<_, Option<String>>("memory_id").is_none()
            && existing.get::<_, String>("destination_id") == entry.information_id
            && existing.get::<_, i64>("experienced_at_unix_ms") == entry.experienced_at_unix_ms
            && entry.audit_source.as_ref().is_some_and(|audit| {
                existing.get::<_, Option<String>>("audit_job_id").as_deref()
                    == Some(audit.job_id.as_str())
            });
    }
    let Some(memory_id) = existing.get::<_, Option<String>>("memory_id") else {
        return false;
    };
    m01_origin_binding_matches(
        M01OriginBinding {
            information_id: existing.get("information_id"),
            final_hash: existing.get("final_hash"),
            journal_content_hash: existing.get("journal_content_hash"),
            memory_id,
            destination_kind: existing.get("destination_kind"),
            destination_id: existing.get("destination_id"),
            experienced_at_unix_ms: existing.get("experienced_at_unix_ms"),
        },
        entry,
    )
}

struct M01OriginBinding {
    information_id: String,
    final_hash: String,
    journal_content_hash: String,
    memory_id: String,
    destination_kind: String,
    destination_id: String,
    experienced_at_unix_ms: i64,
}

fn m01_origin_binding_matches(
    binding: M01OriginBinding,
    entry: &PreparedM01FormalMemoryEntry,
) -> bool {
    let M01OriginBinding {
        information_id,
        final_hash,
        journal_content_hash,
        memory_id,
        destination_kind,
        destination_id,
        experienced_at_unix_ms,
    } = binding;
    information_id == entry.information_id
        && final_hash == entry.final_hash
        && journal_content_hash == entry.journal_content_hash
        && memory_id == destination_id
        && destination_kind == entry.destination.kind().as_str()
        && experienced_at_unix_ms == entry.experienced_at_unix_ms
}

fn classify_m01_destination_kind(category: &str) -> Result<M01DestinationKind, XingshiFormalError> {
    match category {
        "human_message"
        | "beichen_expression"
        | "beichen_thought"
        | "interaction_response"
        | "automation_wakeup"
        | "workbench_callback"
        | "tool_event"
        | "repair_event"
        | "sensor_observation"
        | "system_notification" => Ok(M01DestinationKind::FormalMemory),
        _ => invalid(),
    }
}

fn m01_boundary_at_text(
    snapshot: &serde_json::Map<String, Value>,
) -> Result<&str, XingshiFormalError> {
    let values = ["received_at", "sent_at", "observed_at"]
        .into_iter()
        .filter_map(|field| snapshot.get(field).and_then(Value::as_str))
        .collect::<Vec<_>>();
    if values.len() == 1 {
        Ok(values[0])
    } else {
        invalid()
    }
}

pub(crate) fn m01_boundary_at_unix_ms(snapshot: &Value) -> Result<i64, XingshiFormalError> {
    let object = snapshot.as_object().ok_or_else(invalid_error)?;
    let text = m01_boundary_at_text(object)?;
    let millis = chrono::DateTime::parse_from_rfc3339(text)
        .map_err(|_| invalid_error())?
        .timestamp_millis();
    (millis > 0).then_some(millis).ok_or_else(invalid_error)
}

pub(crate) fn m01_complete_content(
    snapshot: &serde_json::Map<String, Value>,
) -> Result<String, XingshiFormalError> {
    let parts = snapshot
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(invalid_error)?;
    let mut fragments = Vec::new();
    for part in parts {
        let object = part.as_object().ok_or_else(invalid_error)?;
        let kind = object
            .get("kind")
            .and_then(Value::as_str)
            .ok_or_else(invalid_error)?;
        let fragment = match kind {
            "text" => object
                .get("text")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            "attachment" => object
                .get("filename")
                .and_then(Value::as_str)
                .map(|value| format!("[attachment:{value}]"))
                .or_else(|| {
                    object
                        .get("media_type")
                        .and_then(Value::as_str)
                        .map(|value| format!("[attachment:{value}]"))
                }),
            "mention" => object
                .get("display_name_snapshot")
                .and_then(Value::as_str)
                .map(|value| format!("[mention:{value}]"))
                .or_else(|| {
                    object
                        .get("channel_account_id")
                        .and_then(Value::as_str)
                        .map(|value| format!("[mention:{value}]"))
                }),
            "reference" => object
                .get("excerpt")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| {
                    object
                        .get("reference_kind")
                        .and_then(Value::as_str)
                        .map(|value| format!("[reference:{value}]"))
                }),
            "structured" => object
                .get("content_type")
                .and_then(Value::as_str)
                .map(|value| format!("[structured:{value}]")),
            _ => return invalid(),
        };
        if let Some(fragment) = fragment.filter(|value| !value.trim().is_empty()) {
            fragments.push(fragment);
        }
    }
    let fallback = format!(
        "[{}:{}]",
        snapshot
            .get("direction")
            .and_then(Value::as_str)
            .unwrap_or("unknown"),
        snapshot
            .get("category")
            .and_then(Value::as_str)
            .unwrap_or("information")
    );
    let content = if fragments.is_empty() {
        fallback
    } else {
        fragments.join("\n")
    };
    // Do not manufacture a pseudo-complete memory by silently cutting it.
    // The immutable `final_standard_information_json` remains the complete
    // record passed through the formal-memory source bundle; this textual
    // column is also stored in full or the M01 page is rejected atomically.
    validate_text(&content, false, MAX_FORMAL_MEMORY_LOGICAL_BYTES)?;
    Ok(content)
}

fn validate_organizer_period_key(
    task_kind: OrganizerTaskKind,
    period_key: &str,
) -> Result<(), XingshiFormalError> {
    match task_kind {
        OrganizerTaskKind::DailyEvent
        | OrganizerTaskKind::DailyCognitionAndTemporaryKnowledge
        | OrganizerTaskKind::DailyRelationshipAndOrganization => {
            if period_key.len() != 10
                || period_key.as_bytes().get(4) != Some(&b'-')
                || period_key.as_bytes().get(7) != Some(&b'-')
                || chrono::NaiveDate::parse_from_str(period_key, "%Y-%m-%d").is_err()
            {
                return invalid();
            }
        }
        OrganizerTaskKind::Weekly => {
            if period_key.len() != 8
                || period_key.get(4..6) != Some("-W")
                || chrono::NaiveDate::from_isoywd_opt(
                    period_key[..4].parse().map_err(|_| invalid_error())?,
                    period_key[6..].parse().map_err(|_| invalid_error())?,
                    chrono::Weekday::Mon,
                )
                .is_none()
            {
                return invalid();
            }
        }
        OrganizerTaskKind::Monthly | OrganizerTaskKind::MonthlyBackup => {
            if period_key.len() != 7
                || period_key.as_bytes().get(4) != Some(&b'-')
                || chrono::NaiveDate::parse_from_str(&format!("{period_key}-01"), "%Y-%m-%d")
                    .is_err()
            {
                return invalid();
            }
        }
        OrganizerTaskKind::Yearly => {
            if period_key.len() != 4
                || chrono::NaiveDate::parse_from_str(&format!("{period_key}-01-01"), "%Y-%m-%d")
                    .is_err()
            {
                return invalid();
            }
        }
    }
    Ok(())
}

fn cleanup_expired_organizer_state(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    now: i64,
) -> Result<(), XingshiFormalError> {
    transaction
        .execute(
            "UPDATE yichen_xingshi.organizer_maintenance_leases
             SET released_at_unix_ms = $2
             WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
               AND expires_at_unix_ms <= $2",
            &[&workspace_id, &now],
        )
        .map_err(storage)?;
    transaction
        .execute(
            "DELETE FROM yichen_xingshi.organizer_write_leases
             WHERE workspace_id = $1 AND expires_at_unix_ms <= $2",
            &[&workspace_id, &now],
        )
        .map_err(storage)?;
    transaction
        .execute(
            "DELETE FROM yichen_xingshi.reading_increment_fences
             WHERE workspace_id = $1 AND expires_at_unix_ms <= $2",
            &[&workspace_id, &now],
        )
        .map_err(storage)?;
    transaction
        .execute(
            RESET_UNBOUND_EXPIRED_ORGANIZER_PLANS_SQL,
            &[&workspace_id, &now],
        )
        .map_err(storage)?;
    Ok(())
}

fn organizer_quiet_until(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    plan_due_at_unix_ms: u64,
) -> Result<Option<u64>, XingshiFormalError> {
    let last_interaction = transaction
        .query_opt(
            "SELECT last_user_interaction_at_unix_ms
             FROM yichen_xingshi.organizer_user_activity WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(storage)?
        .map(|row| {
            row.try_get::<_, i64>(0)
                .map_err(|_| row_decode_integrity())
                .and_then(to_u64)
        })
        .transpose()?;
    organizer_quiet_until_from(plan_due_at_unix_ms, last_interaction).map(Some)
}

fn organizer_quiet_until_from(
    plan_due_at_unix_ms: u64,
    last_interaction_at_unix_ms: Option<u64>,
) -> Result<u64, XingshiFormalError> {
    last_interaction_at_unix_ms
        .map_or(plan_due_at_unix_ms, |last| last.max(plan_due_at_unix_ms))
        .checked_add(ORGANIZER_USER_QUIET_WINDOW_MS)
        .ok_or_else(integrity)
}

fn select_next_organizer_plan(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    now_unix_ms: i64,
) -> Result<Option<Row>, XingshiFormalError> {
    // Execution drains due task kinds before advancing to their dependants.
    // Reconciliation cursors remain cutoff-first so later catch-up is not skipped.
    let first = crate::first_formal_memory_at_unix_ms(transaction, workspace_id)?
        .map(to_i64).transpose()?;
    transaction
        .query_opt(
            SELECT_NEXT_ORGANIZER_PLAN_SQL,
            &[&workspace_id, &now_unix_ms, &first],
        )
        .map_err(storage)
}

fn reading_increment_busy(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    now_unix_ms: i64,
    include_reading_fences: bool,
) -> Result<bool, XingshiFormalError> {
    let first = crate::first_formal_memory_at_unix_ms(transaction, workspace_id)?
        .map(to_i64)
        .transpose()?;
    transaction
        .query_one(
            READING_INCREMENT_BUSY_SQL,
            &[&workspace_id, &now_unix_ms, &first, &include_reading_fences],
        )
        .map(|row| row.get("busy"))
        .map_err(storage)
}

fn organizer_formal_receipt_id(plan_id: &str, claim_lease_id: &str, run_id: &str) -> String {
    format!(
        "xorgformal_{}",
        sha256_bytes(
            format!(
                "xingshi.organizer.formal-receipt.v1\u{0}{plan_id}\u{0}{claim_lease_id}\u{0}{run_id}"
            )
            .as_bytes(),
        )
    )
}

/// Shared workspace-wide organizer mutation lock.  Other components that
/// freeze a stable input view must use this exact key before they take a
/// repeatable-read snapshot, otherwise retention cleanup could remove an old
/// input between the snapshot and manifest persistence.
pub(crate) fn organizer_advisory_lock_key(workspace_id: &str) -> String {
    format!("xingshi-organizer:{workspace_id}")
}

pub(crate) fn organizer_advisory_lock(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    let lock_key = organizer_advisory_lock_key(workspace_id);
    transaction
        .query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))",
            &[&lock_key],
        )
        .map_err(storage)?;
    Ok(())
}

fn release_organizer_plan_lease(
    transaction: &mut postgres::Transaction<'_>,
    task_kind: OrganizerTaskKind,
    workspace_id: &str,
    holder_id: &str,
    lease_id: &str,
    now: i64,
) -> Result<(), XingshiFormalError> {
    if task_kind != OrganizerTaskKind::MonthlyBackup {
        return release_workspace_lease(transaction, workspace_id, holder_id, lease_id, now);
    }
    let affected = transaction
        .execute(
            "UPDATE yichen_xingshi.organizer_maintenance_leases
             SET released_at_unix_ms = COALESCE(released_at_unix_ms, $4)
             WHERE workspace_id = $1 AND holder_id = $2 AND lease_id = $3",
            &[&workspace_id, &holder_id, &lease_id, &now],
        )
        .map_err(storage)?;
    if affected == 0 {
        return Err(conflict());
    }
    Ok(())
}

// Formal failure settlement is allowed after lease expiry. A maintenance
// lease may already have been released by expiry cleanup, so that release is
// deliberately idempotent here instead of reopening the terminal transition.
fn release_formal_terminal_organizer_plan_lease(
    transaction: &mut postgres::Transaction<'_>,
    task_kind: OrganizerTaskKind,
    workspace_id: &str,
    holder_id: &str,
    lease_id: &str,
    now: i64,
) -> Result<(), XingshiFormalError> {
    if task_kind != OrganizerTaskKind::MonthlyBackup {
        return release_workspace_lease(transaction, workspace_id, holder_id, lease_id, now);
    }
    transaction
        .execute(
            "UPDATE yichen_xingshi.organizer_maintenance_leases
             SET released_at_unix_ms = COALESCE(released_at_unix_ms, $4)
             WHERE workspace_id = $1 AND holder_id = $2 AND lease_id = $3",
            &[&workspace_id, &holder_id, &lease_id, &now],
        )
        .map_err(storage)?;
    Ok(())
}

fn release_workspace_lease(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    worker_id: &str,
    lease_id: &str,
    now: i64,
) -> Result<(), XingshiFormalError> {
    transaction
        .execute(
            "UPDATE yichen_xingshi.organizer_workspace_leases
             SET released_at_unix_ms = $4, revision = revision + 1
             WHERE workspace_id = $1 AND holder_id = $2 AND lease_id = $3",
            &[&workspace_id, &worker_id, &lease_id, &now],
        )
        .map_err(storage)?;
    Ok(())
}

fn ensure_plan_lease(
    plan: &OrganizerPlanRecord,
    worker_id: &str,
    lease_id: &str,
    now_unix_ms: u64,
) -> Result<(), XingshiFormalError> {
    if plan.status != OrganizerPlanStatus::Running
        || plan.claimed_by.as_deref() != Some(worker_id)
        || plan.lease_id.as_deref() != Some(lease_id)
        || plan
            .lease_expires_at_unix_ms
            .is_none_or(|expires| expires < now_unix_ms)
    {
        return Err(conflict());
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum OrganizerFailureLeaseRelease {
    Required,
    FormalTerminal,
}

#[derive(Clone, Copy)]
struct OrganizerFailureReceipt<'a> {
    receipt_id: &'a str,
    lease_id: &'a str,
    holder_id: Option<&'a str>,
    release: OrganizerFailureLeaseRelease,
}

fn settle_failed_organizer_plan_locked(
    transaction: &mut Transaction<'_>,
    current: &OrganizerPlanRecord,
    receipt: Option<OrganizerFailureReceipt<'_>>,
    error_code: &str,
    now: i64,
) -> Result<OrganizerPlanRecord, XingshiFormalError> {
    let existing_receipt = match receipt {
        Some(receipt) => transaction
            .query_opt(
                "SELECT receipt_id, status
                 FROM yichen_xingshi.organizer_receipts
                 WHERE workspace_id = $1 AND plan_id = $2 AND claim_lease_id = $3
                 FOR UPDATE",
                &[&current.workspace_id, &current.plan_id, &receipt.lease_id],
            )
            .map_err(storage)?,
        None => None,
    };
    if current.status == OrganizerPlanStatus::Failed {
        if receipt.is_some_and(|expected| {
            existing_receipt.as_ref().is_some_and(|actual| {
                actual.get::<_, String>("receipt_id") == expected.receipt_id
                    && actual.get::<_, String>("status") == "failed"
            })
        }) {
            return Ok(current.clone());
        }
        return Err(conflict());
    }

    match receipt {
        Some(receipt) => {
            if current.status != OrganizerPlanStatus::Running
                || current.lease_id.as_deref() != Some(receipt.lease_id)
                || current.claimed_by.as_deref() != receipt.holder_id
                || receipt.holder_id.is_none()
                || existing_receipt.is_some()
            {
                return Err(conflict());
            }
        }
        None => {
            if current.status != OrganizerPlanStatus::Pending
                || current.claimed_by.is_some()
                || current.lease_id.is_some()
                || current.lease_expires_at_unix_ms.is_some()
            {
                return Err(conflict());
            }
        }
    }

    let updated = transaction
        .execute(
            "UPDATE yichen_xingshi.organizer_plans
             SET status = 'failed', claimed_by = NULL, lease_id = NULL,
                 lease_expires_at_unix_ms = NULL, error_code = $2,
                 updated_at_unix_ms = $3
             WHERE plan_id = $1 AND status = $4",
            &[
                &current.plan_id,
                &error_code,
                &now,
                &current.status.as_str(),
            ],
        )
        .map_err(storage)?;
    if updated != 1 {
        return Err(conflict());
    }
    if let Some(receipt) = receipt {
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.organizer_receipts
                    (receipt_id, plan_id, workspace_id, claim_lease_id, task_kind,
                     period_key, status, result_json, result_sha256, completed_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, 'failed', '{}'::jsonb,
                         repeat('0', 64), $7)",
                &[
                    &receipt.receipt_id,
                    &current.plan_id,
                    &current.workspace_id,
                    &receipt.lease_id,
                    &current.task_kind.as_str(),
                    &current.period_key,
                    &now,
                ],
            )
            .map_err(database)?;
        let holder_id = receipt.holder_id.ok_or_else(integrity)?;
        match receipt.release {
            OrganizerFailureLeaseRelease::Required => release_organizer_plan_lease(
                transaction,
                current.task_kind,
                &current.workspace_id,
                holder_id,
                receipt.lease_id,
                now,
            )?,
            OrganizerFailureLeaseRelease::FormalTerminal => {
                release_formal_terminal_organizer_plan_lease(
                    transaction,
                    current.task_kind,
                    &current.workspace_id,
                    holder_id,
                    receipt.lease_id,
                    now,
                )?
            }
        }
    }
    let row = transaction
        .query_one(
            "SELECT plan_id, workspace_id, task_kind, period_key, cutoff_end_unix_ms,
                    due_at_unix_ms, priority, status, claimed_by, lease_id,
                    lease_expires_at_unix_ms, error_code, created_at_unix_ms, updated_at_unix_ms
             FROM yichen_xingshi.organizer_plans WHERE plan_id = $1",
            &[&current.plan_id],
        )
        .map_err(storage)?;
    row_to_plan(&row)
}

pub(crate) fn settle_offline_repair_organizer_plans(
    transaction: &mut Transaction<'_>,
    cancelled_runs: &[FormalRunRecord],
    error_code: &str,
    now: i64,
) -> Result<u64, XingshiFormalError> {
    let mut affected = BTreeMap::<(String, &'static str, String), Vec<&FormalRunRecord>>::new();
    for run in cancelled_runs {
        let organizer_kind = organizer_task_kind_for_formal(run.task_kind);
        let key = (
            run.workspace_id.clone(),
            organizer_kind,
            run.period_key.clone(),
        );
        let runs = affected.entry(key).or_default();
        if runs
            .iter()
            .any(|current| current.generation == run.generation && current.run_id != run.run_id)
        {
            return Err(conflict());
        }
        runs.push(run);
    }

    let mut settled = 0_u64;
    for ((workspace_id, task_kind, period_key), runs) in affected {
        let row = transaction
            .query_opt(
                "SELECT plan_id, workspace_id, task_kind, period_key, cutoff_end_unix_ms,
                        due_at_unix_ms, priority, status, claimed_by, lease_id,
                        lease_expires_at_unix_ms, error_code, created_at_unix_ms,
                        updated_at_unix_ms
                 FROM yichen_xingshi.organizer_plans
                 WHERE workspace_id = $1 AND task_kind = $2 AND period_key = $3
                 FOR UPDATE",
                &[&workspace_id, &task_kind, &period_key],
            )
            .map_err(storage)?;
        let Some(row) = row else {
            continue;
        };
        let plan = row_to_plan(&row)?;
        if matches!(
            plan.status,
            OrganizerPlanStatus::Completed
                | OrganizerPlanStatus::CompletedNoop
                | OrganizerPlanStatus::Failed
                | OrganizerPlanStatus::Blocked
        ) {
            continue;
        }

        let bindings = transaction
            .query(
                "SELECT binding.run_id, binding.claim_lease_id, run.generation
                 FROM yichen_xingshi.organizer_plan_run_bindings AS binding
                 JOIN yichen_xingshi.formal_runs AS run ON run.run_id = binding.run_id
                 WHERE binding.plan_id = $1
                 ORDER BY run.generation, binding.run_id FOR UPDATE OF run",
                &[&plan.plan_id],
            )
            .map_err(storage)?;
        let current_binding = match plan.lease_id.as_deref() {
            Some(lease_id) => bindings
                .iter()
                .find(|binding| binding.get::<_, String>("claim_lease_id") == lease_id),
            None => None,
        };
        let (run, binding_lease_id) = if let Some(binding) = current_binding {
            let bound_run_id = binding.get::<_, String>("run_id");
            let Some(run) = runs.iter().copied().find(|run| run.run_id == bound_run_id) else {
                // The current claim belongs to a different formal generation;
                // repairing another run in the period must not terminate it.
                continue;
            };
            (run, Some(binding.get::<_, String>("claim_lease_id")))
        } else {
            // Without an immutable plan/run binding, only the exact current
            // period owner proves that this pending or unbound running plan
            // would resubmit the just-cancelled task. A newer head belongs to
            // a different generation and must remain eligible.
            let head = transaction
                .query_opt(
                    "SELECT head_run_id, head_generation
                     FROM yichen_xingshi.formal_period_heads
                     WHERE workspace_id = $1 AND task_kind = $2 AND period_key = $3
                     FOR UPDATE",
                    &[&workspace_id, &runs[0].task_kind.as_str(), &period_key],
                )
                .map_err(storage)?
                .ok_or_else(integrity)?;
            let head_run_id = head.get::<_, String>("head_run_id");
            let head_generation = head.get::<_, i64>("head_generation");
            let latest_cancelled_generation = runs
                .iter()
                .map(|run| to_i64(run.generation))
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .max()
                .ok_or_else(integrity)?;
            if head_generation > latest_cancelled_generation {
                continue;
            }
            let Some(run) = runs.iter().copied().find(|run| run.run_id == head_run_id) else {
                return Err(conflict());
            };
            if head_generation != to_i64(run.generation)? {
                return Err(conflict());
            }
            (run, None)
        };
        let run_generation = to_i64(run.generation)?;
        if bindings.iter().any(|binding| {
            let generation = binding.get::<_, i64>("generation");
            let bound_run_id = binding.get::<_, String>("run_id");
            generation > run_generation
                || (generation == run_generation && bound_run_id != run.run_id)
        }) {
            return Err(conflict());
        }
        let plan_now = now
            .max(to_i64(plan.updated_at_unix_ms)?)
            .max(to_i64(run.updated_at_unix_ms)?);
        let holder_id = plan.claimed_by.as_deref();
        let lease_id = plan.lease_id.as_deref();
        let receipt_id;
        let receipt = match (plan.status, binding_lease_id.as_deref()) {
            (OrganizerPlanStatus::Pending, None) => None,
            (OrganizerPlanStatus::Pending, Some(_)) => return Err(conflict()),
            (OrganizerPlanStatus::Running, Some(binding_lease_id)) => {
                receipt_id =
                    organizer_formal_receipt_id(&plan.plan_id, binding_lease_id, &run.run_id);
                Some(OrganizerFailureReceipt {
                    receipt_id: &receipt_id,
                    lease_id: binding_lease_id,
                    holder_id,
                    release: OrganizerFailureLeaseRelease::FormalTerminal,
                })
            }
            (OrganizerPlanStatus::Running, None) => {
                let lease_id = lease_id.ok_or_else(integrity)?;
                receipt_id = format!(
                    "xorgfail_{}",
                    sha256_parts(&["xingshi.organizer.failure.v2", &plan.plan_id, lease_id])
                );
                Some(OrganizerFailureReceipt {
                    receipt_id: &receipt_id,
                    lease_id,
                    holder_id,
                    release: OrganizerFailureLeaseRelease::Required,
                })
            }
            _ => return Err(conflict()),
        };
        settle_failed_organizer_plan_locked(transaction, &plan, receipt, error_code, plan_now)?;
        settled = settled.saturating_add(1);
    }
    Ok(settled)
}

fn organizer_task_kind_for_formal(task_kind: FormalTaskKind) -> &'static str {
    match task_kind {
        FormalTaskKind::DailyEvent => "daily_event",
        FormalTaskKind::DailyCognitionAndTemporaryKnowledge => {
            "daily_cognition_and_temporary_knowledge"
        }
        FormalTaskKind::DailyRelationshipAndOrganization => "daily_relationship_and_organization",
        FormalTaskKind::WeeklyJournal => "weekly",
        FormalTaskKind::MonthlyJournal => "monthly",
        FormalTaskKind::YearlyJournal => "yearly",
        FormalTaskKind::MonthlyBackup => "monthly_backup",
    }
}

fn terminal_organizer_plan_status(
    status: FormalRunStatus,
) -> Result<&'static str, XingshiFormalError> {
    match status {
        FormalRunStatus::Blocked | FormalRunStatus::Failed | FormalRunStatus::Cancelled => {
            Ok("failed")
        }
        FormalRunStatus::Pending
        | FormalRunStatus::Running
        | FormalRunStatus::Completed
        | FormalRunStatus::CompletedNoop => invalid(),
    }
}

fn organizer_task_matches_formal(organizer: OrganizerTaskKind, formal: FormalTaskKind) -> bool {
    matches!(
        (organizer, formal),
        (OrganizerTaskKind::DailyEvent, FormalTaskKind::DailyEvent)
            | (
                OrganizerTaskKind::DailyCognitionAndTemporaryKnowledge,
                FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            )
            | (
                OrganizerTaskKind::DailyRelationshipAndOrganization,
                FormalTaskKind::DailyRelationshipAndOrganization
            )
            | (OrganizerTaskKind::Weekly, FormalTaskKind::WeeklyJournal)
            | (OrganizerTaskKind::Monthly, FormalTaskKind::MonthlyJournal)
            | (OrganizerTaskKind::Yearly, FormalTaskKind::YearlyJournal)
            | (
                OrganizerTaskKind::MonthlyBackup,
                FormalTaskKind::MonthlyBackup
            )
    )
}

fn assert_active_write_lease(
    transaction: &mut postgres::Transaction<'_>,
    workspace_id: &str,
    lease_id: &str,
    scope: OrganizerWriteScope,
    now_unix_ms: i64,
) -> Result<(), XingshiFormalError> {
    let valid = transaction
        .query_opt(
            "SELECT 1 FROM yichen_xingshi.organizer_write_leases
             WHERE workspace_id = $1 AND lease_id = $2 AND scope = $3
               AND released_at_unix_ms IS NULL AND expires_at_unix_ms > $4",
            &[&workspace_id, &lease_id, &scope.as_str(), &now_unix_ms],
        )
        .map_err(storage)?
        .is_some();
    if !valid {
        return Err(XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::Conflict,
            "xingshi.organizer.write_lease_contended",
        ));
    }
    if scope == OrganizerWriteScope::FormalMemory {
        let fenced = transaction
            .query_opt(
                "SELECT 1 FROM yichen_xingshi.reading_increment_fences
                 WHERE workspace_id = $1 AND released_at_unix_ms IS NULL
                   AND expires_at_unix_ms > $2",
                &[&workspace_id, &now_unix_ms],
            )
            .map_err(storage)?
            .is_some();
        if fenced {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::Conflict,
                "xingshi.organizer.write_lease_contended",
            ));
        }
    }
    Ok(())
}

fn row_to_plan(row: &Row) -> Result<OrganizerPlanRecord, XingshiFormalError> {
    let priority = row_value::<i16>(row, "priority")?;
    Ok(OrganizerPlanRecord {
        plan_id: row_value(row, "plan_id")?,
        workspace_id: row_value(row, "workspace_id")?,
        task_kind: OrganizerTaskKind::parse(&row_value::<String>(row, "task_kind")?)?,
        period_key: row_value(row, "period_key")?,
        cutoff_end_unix_ms: to_u64(row_value(row, "cutoff_end_unix_ms")?)?,
        due_at_unix_ms: to_u64(row_value(row, "due_at_unix_ms")?)?,
        priority: u8::try_from(priority).map_err(|_| integrity())?,
        status: OrganizerPlanStatus::parse(&row_value::<String>(row, "status")?)?,
        claimed_by: row_value(row, "claimed_by")?,
        lease_id: row_value(row, "lease_id")?,
        lease_expires_at_unix_ms: row_value::<Option<i64>>(row, "lease_expires_at_unix_ms")?
            .map(to_u64)
            .transpose()?,
        error_code: row_value(row, "error_code")?,
        created_at_unix_ms: to_u64(row_value(row, "created_at_unix_ms")?)?,
        updated_at_unix_ms: to_u64(row_value(row, "updated_at_unix_ms")?)?,
    })
}

fn row_to_write_lease(row: &Row) -> Result<OrganizerWriteLeaseRecord, XingshiFormalError> {
    let scope = match row_value::<String>(row, "scope")?.as_str() {
        "formal_memory" => OrganizerWriteScope::FormalMemory,
        "event" => OrganizerWriteScope::Event,
        "cognition" => OrganizerWriteScope::Cognition,
        "temporary_knowledge" => OrganizerWriteScope::TemporaryKnowledge,
        "relationship" => OrganizerWriteScope::Relationship,
        "organization" => OrganizerWriteScope::Organization,
        "journal" => OrganizerWriteScope::Journal,
        "system_log" => OrganizerWriteScope::SystemLog,
        _ => return Err(integrity()),
    };
    Ok(OrganizerWriteLeaseRecord {
        workspace_id: row_value(row, "workspace_id")?,
        lease_id: row_value(row, "lease_id")?,
        holder_id: row_value(row, "holder_id")?,
        scope,
        acquired_at_unix_ms: to_u64(row_value(row, "acquired_at_unix_ms")?)?,
        expires_at_unix_ms: to_u64(row_value(row, "expires_at_unix_ms")?)?,
        released_at_unix_ms: row_value::<Option<i64>>(row, "released_at_unix_ms")?
            .map(to_u64)
            .transpose()?,
    })
}

fn row_value<T: FromSqlOwned>(row: &Row, column: &'static str) -> Result<T, XingshiFormalError> {
    row.try_get(column).map_err(|_| row_decode_integrity())
}

fn row_decode_integrity() -> XingshiFormalError {
    XingshiFormalError::with_diagnostic_code(
        XingshiFormalErrorKind::StorageIntegrity,
        "xingshi.formal.organizer_row_decode_failed",
    )
}

fn validate_sha256(value: &str) -> Result<(), XingshiFormalError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return invalid();
    }
    Ok(())
}

fn json_len(value: &Value) -> Result<usize, XingshiFormalError> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|_| invalid_error())
}

fn invalid<T>() -> Result<T, XingshiFormalError> {
    Err(invalid_error())
}

fn invalid_error() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)
}

fn conflict() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::Conflict)
}

fn integrity() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity)
}

fn storage(error: postgres::Error) -> XingshiFormalError {
    if let Some(error) = crate::model::formal_payload_storage_error(&error) {
        return error;
    }
    let diagnostic_code = if error.is_closed() {
        "xingshi.formal.storage_connection_closed"
    } else if error.as_db_error().is_some() {
        "xingshi.formal.storage_database_rejected"
    } else {
        "xingshi.formal.storage_transport_failed"
    };
    XingshiFormalError::with_diagnostic_code(
        XingshiFormalErrorKind::StorageUnavailable,
        diagnostic_code,
    )
}

fn database(error: postgres::Error) -> XingshiFormalError {
    if error.code() == Some(&postgres::error::SqlState::CHECK_VIOLATION)
        && error.as_db_error().and_then(|error| error.constraint())
            == Some("formal_memory_records_content_check")
    {
        return XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::Conflict,
            "xingshi.formal_memory_content_invalid",
        );
    }
    if error.code() == Some(&postgres::error::SqlState::UNIQUE_VIOLATION)
        || error.code() == Some(&postgres::error::SqlState::FOREIGN_KEY_VIOLATION)
        || error.code() == Some(&postgres::error::SqlState::CHECK_VIOLATION)
    {
        XingshiFormalError::new(XingshiFormalErrorKind::Conflict)
    } else {
        storage(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn m01_entry(sequence: u64) -> FormalMemoryM01PageEntry {
        let mut snapshot = serde_json::json!({
            "schema_name": "beichen.final_standard_information",
            "schema_version": "1.0",
            "information_id": format!("information-{sequence}"),
            "category": "human_message",
            "direction": "inbound",
            "received_at": "2026-08-27T00:00:00Z",
            "sent_at": null,
            "observed_at": null,
            "experience_order": sequence,
            "path": {
                "ingress_domain": "external_channel",
                "stable_endpoint": "test.endpoint",
                "activity_scope": "test.scope"
            },
            "actor": { "kind": "human", "channel_account_id": "person-test" },
            "target": { "kind": "direct_session", "target_id": "target-test", "thread_id": "thread-test" },
            "audience": { "visibility": "direct", "channel_account_ids": ["person-test"] },
            "content": [{ "kind": "text", "part_id": "part-1", "text": "hello" }],
            "relations": [{ "relation_type": "reply_to", "target_id": "prior-information" }],
            "identity": {
                "status": "resolved",
                "revision": "identity-revision-1",
                "evidence": [{ "provider": "test", "evidence_id": "identity-proof-1" }],
                "canonical_subject_id": "person-canonical"
            },
            "governance": {
                "status": "resolved",
                "revision": "governance-revision-1",
                "evidence": [{ "provider": "test", "evidence_id": "governance-proof-1" }],
                "administrative_identity": false
            },
            "completeness": { "status": "complete", "reasons": [] },
            "runtime": { "run_id": "run-test" },
            "source_proof": {
                "adapter": "test",
                "connector_id": "test-connector",
                "external_message_id": "event-test"
            },
            "raw_evidence": {
                "status": "durable",
                "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "reference": "test-evidence"
            },
            "source_revision": "revision-test"
        });
        let final_hash =
            sha256_bytes(&canonical_value_bytes(&snapshot).expect("canonical final information"));
        snapshot
            .as_object_mut()
            .expect("snapshot object")
            .insert("final_hash".to_owned(), Value::String(final_hash.clone()));
        FormalMemoryM01PageEntry {
            origin_m01_seq: sequence,
            information_id: format!("information-{sequence}"),
            final_hash,
            journal_content_hash: "a".repeat(64),
            inline_snapshot: snapshot,
        }
    }

    fn formal_audit_snapshot() -> Value {
        let job_id = format!("xjob_{}", "a".repeat(32));
        serde_json::json!({
            "direction": "inbound",
            "category": "automation_wakeup",
            "path": {
                "ingress_domain": "system_internal",
                "stable_endpoint": "module:xingshi_graph",
                "activity_scope": format!("activity:{job_id}"),
            },
            "source_proof": {
                "adapter": "xingshi_formal",
                "connector_id": "xingshi_graph",
                "protocol": "xingshi_formal",
                "external_message_id": format!(
                    "xsf:{job_id}:analysis-l01-0001:a1:{}",
                    "b".repeat(64)
                ),
                "normalization_version": "current-adapter-release",
            },
            "relations": [],
            "extensions": [{
                "namespace": "beichen.xingshi",
                "type_name": "formal_audit",
                "version": "1",
                "visibility": "fact_only",
                "value": {"job_id": job_id},
            }],
        })
    }

    #[test]
    fn organizer_priority_is_the_approved_order() {
        let values = [
            OrganizerTaskKind::DailyEvent,
            OrganizerTaskKind::DailyCognitionAndTemporaryKnowledge,
            OrganizerTaskKind::DailyRelationshipAndOrganization,
            OrganizerTaskKind::Weekly,
            OrganizerTaskKind::Monthly,
            OrganizerTaskKind::Yearly,
        ];
        assert!(
            values
                .windows(2)
                .all(|pair| pair[0].priority() < pair[1].priority())
        );
        assert!(!OrganizerTaskKind::MonthlyBackup.requires_model());
    }

    #[test]
    fn organizer_period_keys_are_strict() {
        assert!(validate_organizer_period_key(OrganizerTaskKind::DailyEvent, "2026-08-27").is_ok());
        assert!(validate_organizer_period_key(OrganizerTaskKind::Weekly, "2026-W35").is_ok());
        assert!(validate_organizer_period_key(OrganizerTaskKind::Monthly, "2026-08").is_ok());
        assert!(validate_organizer_period_key(OrganizerTaskKind::Yearly, "2026").is_ok());
        assert!(validate_organizer_period_key(OrganizerTaskKind::DailyEvent, "2026-8-27").is_err());
        assert!(validate_organizer_period_key(OrganizerTaskKind::Weekly, "2026-W99").is_err());
        assert!(validate_organizer_period_key(OrganizerTaskKind::Monthly, "2026-13").is_err());
        assert!(validate_organizer_period_key(OrganizerTaskKind::Yearly, "026").is_err());
    }

    #[test]
    fn m01_page_requires_source_continuity_and_exact_source_identity() {
        let first = m01_entry(1);
        let second = m01_entry(2);
        let request = FormalMemoryM01PageRequest {
            workspace_id: "workspace-test".to_owned(),
            write_lease_id: "lease-test".to_owned(),
            source_cursor: 0,
            next_source_cursor: 2,
            source_high_watermark: 2,
            entries: vec![first.clone(), second],
            ingested_at_unix_ms: 1_777_249_600_000,
        };
        assert!(request.validate().is_ok());

        let mut skipped = request.clone();
        skipped.entries.remove(0);
        skipped.next_source_cursor = 2;
        assert!(skipped.validate().is_err());

        let mut tampered = first;
        tampered
            .inline_snapshot
            .as_object_mut()
            .expect("snapshot object")
            .insert(
                "information_id".to_owned(),
                Value::String("other-information".to_owned()),
            );
        assert!(tampered.validate().is_err());
    }

    #[test]
    fn m01_memory_content_is_never_silently_truncated() {
        let mut entry = m01_entry(1);
        entry.inline_snapshot["content"][0]["text"] = Value::String("x".repeat(70_000));
        let mut unsigned = entry.inline_snapshot.clone();
        unsigned
            .as_object_mut()
            .expect("snapshot object")
            .remove("final_hash");
        entry.final_hash =
            sha256_bytes(&canonical_value_bytes(&unsigned).expect("canonical final information"));
        entry.inline_snapshot["final_hash"] = Value::String(entry.final_hash.clone());
        let prepared = prepare_m01_formal_memory_entry(&entry).expect("prepared memory entry");
        let PreparedM01Destination::FormalMemory { content, .. } = &prepared.destination;
        assert_eq!(content.len(), 70_000);
        assert!(!content.contains("[truncated]"));
        assert!(
            serde_json::to_vec(&prepared.inline_snapshot)
                .expect("serialize prepared snapshot")
                .len()
                > content.len()
        );
    }

    #[test]
    fn formal_memory_accepts_character_boundaries_independent_of_record_byte_budget() {
        for character in ["x", "\u{6613}", "\u{1f642}"] {
            for character_count in [65_535, 65_536, 65_537] {
                let text = character.repeat(character_count);
                let mut entry = m01_entry(1);
                entry.inline_snapshot["content"][0]["text"] = Value::String(text.clone());
                let prepared = prepare_m01_formal_memory_entry(&entry)
                    .expect("logical text remains legal across character/byte boundaries");
                let PreparedM01Destination::FormalMemory { content, .. } = prepared.destination;
                assert_eq!(content, text);
                let zones = formal_memory_zones_from_m01(
                    "20260827-080000000+0800-0000000001", &entry,
                ).expect("full zones");
                assert_eq!(zones.body_parts[0]["text"], text);
            }
        }
    }

    #[test]
    fn formal_memory_retains_an_independent_logical_envelope_cap() {
        let mut entry = m01_entry(1);
        entry.inline_snapshot["content"][0]["text"] = Value::String(
            "x".repeat(MAX_FORMAL_MEMORY_LOGICAL_BYTES),
        );
        let error = prepare_m01_formal_memory_entry(&entry).expect_err("source plus envelope exceeds cap");
        assert_eq!(error.kind(), XingshiFormalErrorKind::InvalidRequest);
        assert_eq!(error.diagnostic_code(), "xingshi.formal_memory.logical_budget_exceeded");
    }

    #[test]
    fn task_boundary_source_uses_verified_distinct_proof_not_formal_memory_body() {
        let fixture: Value = serde_json::from_str(include_str!("fixtures/task_boundary_source_v1.json"))
            .expect("real Python factory and normalizer projection");
        let audit = m01_task_boundary_audit_source(&fixture).expect("complete new proof").expect("nonformal audit source");
        assert_eq!(audit.job_id, format!("xjob_{}", "e".repeat(32)));
        assert!(audit.required_parent.is_none());
        let owner = audit.task_boundary_owner.expect("explicit actual-run binding");
        assert_eq!(owner.database_workspace_id, "database-workspace");
        assert_eq!(owner.formal_run_id, format!("xrun_{}", "d".repeat(32)));
        assert!(m01_formal_audit_source(&fixture).is_none(), "not a forged legacy xingshi job path");

        let mut corrupted = fixture.clone();
        corrupted["content"][0]["text"] = json!("short counterfeit boundary");
        assert!(m01_task_boundary_audit_source(&corrupted).is_err());
        corrupted = fixture.clone();
        corrupted["content"][1]["data"]["data"]["notice"]["data"]["queue_job_id"]
            = json!(format!("xjob_{}", "f".repeat(32)));
        assert!(m01_task_boundary_audit_source(&corrupted).is_err(), "embedded job cannot disagree with frozen body");
        corrupted = fixture.clone();
        let marker = corrupted["extensions"].as_array_mut().expect("extensions").iter_mut()
            .find(|marker| marker["type_name"] == "task_boundary_audit").expect("new marker");
        marker["value"]["trusted_host_scope"] = json!(true);
        assert!(m01_task_boundary_audit_source(&corrupted).is_err(), "a bool is not owner evidence");
        corrupted = fixture;
        corrupted["extensions"] = json!([]);
        assert!(m01_task_boundary_audit_source(&corrupted).is_err(), "missing proof does not import a known boundary as personality text");
    }

    #[test]
    fn m01_current_formal_inbound_uses_trusted_marker_and_source_binding() {
        let snapshot = formal_audit_snapshot();
        let source = m01_formal_audit_source(&snapshot).expect("current formal audit source");
        assert_eq!(source.job_id, format!("xjob_{}", "a".repeat(32)));
        assert_eq!(source.required_parent, None);

        let mut wrong_source = snapshot;
        wrong_source["source_proof"]["adapter"] = Value::String("other".to_owned());
        assert!(m01_formal_audit_source(&wrong_source).is_none());
    }

    #[test]
    fn m01_derived_formal_audit_requires_exact_parent_binding() {
        let mut snapshot = formal_audit_snapshot();
        snapshot["direction"] = Value::String("outbound".to_owned());
        snapshot["category"] = Value::String("beichen_expression".to_owned());
        snapshot["source_proof"]["connector_id"] = Value::String("xingshi_formal".to_owned());
        snapshot["source_proof"]["normalization_version"] =
            Value::String("another-current-release".to_owned());
        let parent_hash = "c".repeat(64);
        snapshot["relations"] = serde_json::json!([{
            "kind": "reply",
            "reference_id": "formal-root-information",
            "reference_revision": parent_hash,
        }]);

        let source = m01_formal_audit_source(&snapshot).expect("derived formal audit source");
        assert_eq!(
            source.required_parent,
            Some(("formal-root-information".to_owned(), parent_hash))
        );

        snapshot["relations"][0]
            .as_object_mut()
            .expect("relation object")
            .remove("reference_revision");
        assert!(m01_formal_audit_source(&snapshot).is_none());
    }

    #[test]
    fn m01_formal_shape_without_exact_marker_is_not_audit_only() {
        let mut missing = formal_audit_snapshot();
        missing["extensions"] = Value::Array(Vec::new());
        assert!(m01_formal_audit_source(&missing).is_none());

        let mut imprecise = formal_audit_snapshot();
        imprecise["extensions"][0]["value"]["untrusted"] = Value::Bool(true);
        assert!(m01_formal_audit_source(&imprecise).is_none());
    }

    #[test]
    fn reading_increment_snapshot_requires_a_whole_record_safe_budget() {
        let request = ReadingIncrementSnapshotRequest {
            workspace_id: "workspace-test".to_owned(),
            fence_id: "fence-test".to_owned(),
            holder_id: "reader-test".to_owned(),
            lease_duration_ms: MIN_ORGANIZER_LEASE_MS,
            history_generation: None,
            after_origin_m01_seq: 0,
            max_records: 1,
            max_output_bytes: MAX_TEXT_BYTES as u32,
            now_unix_ms: 1,
        };
        assert!(request.validate().is_ok());
        let mut too_small = request.clone();
        too_small.max_output_bytes = MAX_TEXT_BYTES as u32 - 1;
        assert!(too_small.validate().is_err());
        let mut too_many = request;
        too_many.max_records = 51;
        assert!(too_many.validate().is_err());
    }

    #[test]
    fn every_legal_m01_category_is_a_formal_memory_experience() {
        let categories = [
            "human_message",
            "beichen_expression",
            "beichen_thought",
            "interaction_response",
            "automation_wakeup",
            "workbench_callback",
            "tool_event",
            "repair_event",
            "sensor_observation",
            "system_notification",
        ];
        for (index, category) in categories.into_iter().enumerate() {
            let sequence = u64::try_from(index + 1).expect("sequence");
            let mut entry = m01_entry(sequence);
            entry.inline_snapshot["category"] = Value::String(category.to_owned());
            let mut unsigned = entry.inline_snapshot.clone();
            unsigned
                .as_object_mut()
                .expect("snapshot object")
                .remove("final_hash");
            entry.final_hash = sha256_bytes(
                &canonical_value_bytes(&unsigned).expect("canonical final information"),
            );
            entry.inline_snapshot["final_hash"] = Value::String(entry.final_hash.clone());

            let prepared =
                prepare_m01_formal_memory_entry(&entry).expect("prepared M01 experience");
            let PreparedM01Destination::FormalMemory {
                sequence_alias,
                source_path_ref,
                content,
                ..
            } = &prepared.destination;
            assert_eq!(sequence_alias, &format!("m01:{sequence}"));
            assert!(source_path_ref.starts_with("m01-path:"));
            assert!(
                !content.is_empty(),
                "{category} must retain complete content"
            );
            assert_eq!(prepared.destination.kind().as_str(), "formal_memory");
        }
    }

    #[test]
    fn m01_retry_binding_includes_the_journal_envelope_hash() {
        let entry = prepare_m01_formal_memory_entry(&m01_entry(1)).expect("prepared entry");
        assert!(m01_origin_binding_matches(
            M01OriginBinding {
                information_id: entry.information_id.clone(),
                final_hash: entry.final_hash.clone(),
                journal_content_hash: entry.journal_content_hash.clone(),
                memory_id: "memory-1".to_owned(),
                destination_kind: "formal_memory".to_owned(),
                destination_id: "memory-1".to_owned(),
                experienced_at_unix_ms: entry.experienced_at_unix_ms,
            },
            &entry,
        ));
        assert!(!m01_origin_binding_matches(
            M01OriginBinding {
                information_id: entry.information_id.clone(),
                final_hash: entry.final_hash.clone(),
                journal_content_hash: "f".repeat(64),
                memory_id: "memory-1".to_owned(),
                destination_kind: "formal_memory".to_owned(),
                destination_id: "memory-1".to_owned(),
                experienced_at_unix_ms: entry.experienced_at_unix_ms,
            },
            &entry,
        ));
    }

    #[test]
    fn m01_existing_formal_binding_survives_audit_classification() {
        let mut entry = prepare_m01_formal_memory_entry(&m01_entry(1))
            .expect("valid audit M01 entry should prepare");
        entry.audit_source = Some(M01AuditSource {
            job_id: format!("xjob_{}", "a".repeat(32)),
            required_parent: None,
            task_boundary_owner: None,
        });
        assert!(m01_origin_binding_matches(
            M01OriginBinding {
                information_id: entry.information_id.clone(),
                final_hash: entry.final_hash.clone(),
                journal_content_hash: entry.journal_content_hash.clone(),
                memory_id: "memory-1".to_owned(),
                destination_kind: "formal_memory".to_owned(),
                destination_id: "memory-1".to_owned(),
                experienced_at_unix_ms: entry.experienced_at_unix_ms,
            },
            &entry,
        ));
        assert!(!m01_origin_binding_matches(
            M01OriginBinding {
                information_id: entry.information_id.clone(),
                final_hash: "f".repeat(64),
                journal_content_hash: entry.journal_content_hash.clone(),
                memory_id: "memory-1".to_owned(),
                destination_kind: "formal_memory".to_owned(),
                destination_id: "memory-1".to_owned(),
                experienced_at_unix_ms: entry.experienced_at_unix_ms,
            },
            &entry,
        ));
    }

    #[test]
    fn canonical_memory_id_uses_workspace_local_time_and_locked_ordinal() {
        let instant = chrono::DateTime::parse_from_rfc3339("2026-08-26T16:00:00.123Z")
            .expect("instant")
            .timestamp_millis() as u64;
        assert_eq!(
            format_canonical_memory_id(instant, "Asia/Hong_Kong", 1).expect("Hong Kong identity"),
            "20260827-000000123+0800-0000000001"
        );
        assert_eq!(
            format_canonical_memory_id(instant, "UTC", 1).expect("UTC identity"),
            "20260826-160000123+0000-0000000001"
        );
    }

    #[test]
    fn same_millisecond_ordinals_are_distinct_and_fixed_width() {
        let instant = chrono::DateTime::parse_from_rfc3339("2026-08-27T01:02:03.004+08:00")
            .expect("instant")
            .timestamp_millis() as u64;
        let first =
            format_canonical_memory_id(instant, "Asia/Hong_Kong", 41).expect("first identity");
        let second =
            format_canonical_memory_id(instant, "Asia/Hong_Kong", 42).expect("second identity");
        assert_eq!(first, "20260827-010203004+0800-0000000019");
        assert_eq!(second, "20260827-010203004+0800-000000001A");
        assert_ne!(first, second);
        assert!(validate_canonical_memory_id(&first).is_ok());
        assert!(validate_canonical_memory_id("20260827-010203004+0800-0000000000").is_err());
        assert_eq!(
            format_canonical_memory_id(instant, "Asia/Hong_Kong", 10).expect("alphabetic ordinal"),
            "20260827-010203004+0800-000000000A"
        );
        assert_eq!(
            decode_memory_ordinal("ZZZZZZZZZZ").expect("maximum ordinal"),
            FORMAL_MEMORY_MAX_LOCAL_DATE_ORDINAL
        );
    }

    #[test]
    fn organizer_quiet_window_starts_at_later_of_due_time_and_user_activity() {
        let due = 10_000_000;
        assert_eq!(
            organizer_quiet_until_from(due, None).expect("due-only quiet window"),
            due + ORGANIZER_USER_QUIET_WINDOW_MS
        );
        assert_eq!(
            organizer_quiet_until_from(due, Some(due - 1)).expect("due wins"),
            due + ORGANIZER_USER_QUIET_WINDOW_MS
        );
        assert_eq!(
            organizer_quiet_until_from(due, Some(due + 123)).expect("activity wins"),
            due + 123 + ORGANIZER_USER_QUIET_WINDOW_MS
        );
    }

    #[test]
    fn bound_in_flight_plan_survives_lease_expiry_and_receipt_reconciliation() {
        assert!(RESET_UNBOUND_EXPIRED_ORGANIZER_PLANS_SQL.contains(
            "NOT EXISTS (\n           SELECT 1 FROM yichen_xingshi.organizer_plan_run_bindings"
        ));
        assert!(
            RESET_UNBOUND_EXPIRED_ORGANIZER_PLANS_SQL
                .contains("binding.claim_lease_id = plan.lease_id")
        );
        assert!(
            RECONCILABLE_FORMAL_ORGANIZER_RECEIPTS_SQL
                .contains("JOIN yichen_xingshi.organizer_plan_run_bindings AS binding")
        );
        assert!(
            RECONCILABLE_FORMAL_ORGANIZER_RECEIPTS_SQL
                .contains("binding.claim_lease_id = plan.lease_id")
        );
        assert!(!RECONCILABLE_FORMAL_ORGANIZER_RECEIPTS_SQL.contains("formal_period_heads"));
        assert!(!RECONCILABLE_FORMAL_ORGANIZER_RECEIPTS_SQL.contains("lease_expires_at_unix_ms"));
    }

    #[test]
    fn automatic_selector_only_claims_explicitly_pending_plans() {
        assert!(SELECT_NEXT_ORGANIZER_PLAN_SQL.contains("candidate.status = 'pending'"));
        assert!(!SELECT_NEXT_ORGANIZER_PLAN_SQL.contains("'failed'"));
        assert!(!SELECT_NEXT_ORGANIZER_PLAN_SQL.contains("'blocked'"));
        assert!(!SELECT_NEXT_ORGANIZER_PLAN_SQL.contains("'cancelled'"));
    }

    #[test]
    fn failed_plan_recovery_requires_a_stable_failure_identity() {
        let request = RecoverFailedOrganizerPlanRequest {
            plan_id: "plan-test".to_owned(),
            workspace_id: "workspace-test".to_owned(),
            expected_error_code: "formal.failed".to_owned(),
            expected_updated_at_unix_ms: 10,
            recovered_at_unix_ms: 11,
        };
        assert!(request.validate().is_ok());
        assert!(
            RecoverFailedOrganizerPlanRequest {
                recovered_at_unix_ms: 10,
                ..request
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn schedule_pending_source_only_reports_in_flight_formal_runs() {
        assert_eq!(
            ORGANIZER_SCHEDULE_PENDING_SOURCE_STATUS_FILTER,
            "run.status IN ('pending', 'running')"
        );
        for terminal_status in [
            "blocked",
            "failed",
            "cancelled",
            "completed",
            "completed_noop",
        ] {
            assert!(
                !ORGANIZER_SCHEDULE_PENDING_SOURCE_STATUS_FILTER.contains(terminal_status),
                "terminal formal status must not become pending source: {terminal_status}"
            );
        }
    }

    #[test]
    fn formal_terminal_failure_settlement_uses_existing_failed_plan_state() {
        assert_eq!(
            terminal_organizer_plan_status(FormalRunStatus::Failed).expect("failed status"),
            "failed"
        );
        assert_eq!(
            terminal_organizer_plan_status(FormalRunStatus::Cancelled).expect("cancelled status"),
            "failed"
        );
        assert_eq!(
            terminal_organizer_plan_status(FormalRunStatus::Blocked).expect("blocked status"),
            "failed"
        );
        for non_terminal_status in [
            FormalRunStatus::Pending,
            FormalRunStatus::Running,
            FormalRunStatus::Completed,
            FormalRunStatus::CompletedNoop,
        ] {
            assert!(terminal_organizer_plan_status(non_terminal_status).is_err());
        }
        let request = SettleFormalOrganizerPlanRequest {
            workspace_id: "workspace-test".to_owned(),
            run_id: "run-test".to_owned(),
            status: FormalRunStatus::Cancelled,
            error_code: "formal.cancelled".to_owned(),
            settled_at_unix_ms: 1,
        };
        assert!(request.validate().is_ok());
    }

    #[test]
    fn m01_projects_exactly_seven_zones_and_renders_deterministically() {
        let entry = m01_entry(1);
        let canonical_memory_id = "20260827-080000000+0800-0000000001";
        let zones = formal_memory_zones_from_m01(canonical_memory_id, &entry)
            .expect("seven-zone projection");
        assert_eq!(zones.canonical_memory_id, canonical_memory_id);
        assert_eq!(zones.path.ingress_domain, "external_channel");
        assert_eq!(zones.memory_type, "inbound.human_message");
        assert_eq!(
            zones.body_parts,
            entry.inline_snapshot["content"]
                .as_array()
                .expect("content parts")
                .clone()
        );
        assert_eq!(zones.relations[0], entry.inline_snapshot["relations"][0]);
        assert_eq!(
            zones.relations[1],
            serde_json::json!({
                "relation_type": "runtime_correlation",
                "correlation_kind": "run_id",
                "target_id": "run-test",
            })
        );
        assert_eq!(zones.memory_status.state, FormalMemoryStatusState::Complete);
        assert!(zones.memory_status.objective_report.is_none());
        let first = render_formal_memory_zones(&zones).expect("first render");
        let second = render_formal_memory_zones(&zones).expect("second render");
        assert_eq!(first, second);
        assert_eq!(
            sha256_bytes(first.as_bytes()),
            sha256_bytes(second.as_bytes())
        );
    }

    #[test]
    fn organizer_input_storage_omits_duplicate_immutable_source_and_hydrates_it() {
        let entry = m01_entry(1);
        let canonical_memory_id = "20260827-080000000+0800-0000000001";
        let zones = formal_memory_zones_from_m01(canonical_memory_id, &entry)
            .expect("project formal memory zones");
        let (_, input, _) = build_m01_memory_closure(
            "workspace-test",
            canonical_memory_id,
            &entry,
            zones,
            1_777_777_777_777,
        )
        .expect("build organizer input");

        let stored = organizer_input_storage_value(&input).expect("compact storage value");
        assert!(stored.get("final_standard_information").is_none());
        assert_eq!(
            organizer_input_from_storage(stored, entry.inline_snapshot)
                .expect("hydrate organizer input"),
            input
        );
    }

    #[test]
    fn m01_projects_only_allowlisted_connector_handling_annotations() {
        let mut entry = m01_entry(1);
        entry.inline_snapshot["extensions"] = serde_json::json!([
            {
                "namespace": "beichen.connector",
                "type_name": "inbound_handling",
                "version": "1",
                "visibility": "model_eligible",
                "value": {
                    "main_prompt_eligible": false,
                    "annotations": [{
                        "code": "reply_trigger_suppressed",
                        "note": "已拒收",
                        "reason": "qq_refused_id",
                        "policy_revision": "napcat.reply-decision@1"
                    }]
                }
            },
            {
                "namespace": "vendor.private",
                "type_name": "raw_settings",
                "version": "1",
                "visibility": "fact_only",
                "value": {"secret": "must-not-project"}
            }
        ]);

        let zones = formal_memory_zones_from_m01("20260827-080000000+0800-0000000001", &entry)
            .expect("allowlisted processing annotation");

        assert_eq!(
            zones.source_identity.source["processing_annotations"],
            serde_json::json!([{
                "code": "reply_trigger_suppressed",
                "note": "已拒收",
                "reason": "qq_refused_id",
                "policy_revision": "napcat.reply-decision@1"
            }])
        );
        assert!(
            !zones
                .source_identity
                .source
                .to_string()
                .contains("must-not-project")
        );
    }

    #[test]
    fn incomplete_m01_source_is_partial_with_an_objective_report() {
        let mut entry = m01_entry(1);
        for field in ["identity", "relations", "completeness"] {
            entry
                .inline_snapshot
                .as_object_mut()
                .expect("snapshot")
                .remove(field);
        }
        let zones = formal_memory_zones_from_m01("20260827-080000000+0800-0000000001", &entry)
            .expect("partial M01 projection");
        assert_eq!(zones.memory_status.state, FormalMemoryStatusState::Partial);
        let report = zones
            .memory_status
            .objective_report
            .expect("objective report");
        assert_eq!(
            report["missing_fields"],
            serde_json::json!(["completeness", "identity", "relations"])
        );
    }

    #[test]
    fn m01_rejects_unknown_categories_before_a_page_can_advance() {
        let mut entry = m01_entry(1);
        entry.inline_snapshot["category"] = Value::String("unclassified_external_event".to_owned());
        let mut unsigned = entry.inline_snapshot.clone();
        unsigned
            .as_object_mut()
            .expect("snapshot object")
            .remove("final_hash");
        entry.final_hash =
            sha256_bytes(&canonical_value_bytes(&unsigned).expect("canonical final information"));
        entry.inline_snapshot["final_hash"] = Value::String(entry.final_hash.clone());
        assert!(prepare_m01_formal_memory_entry(&entry).is_err());
    }
}
