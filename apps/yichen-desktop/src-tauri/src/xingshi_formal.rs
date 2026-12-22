use std::any::Any;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::{
    Datelike, Duration as ChronoDuration, LocalResult, NaiveDate, Offset, SecondsFormat, TimeZone,
    Utc, Weekday,
};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, Runtime, State};
use yichen_contracts::{
    CommandEnvelope, CommandOutcome, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope,
    ErrorSeverity, JobCancellation, JobQueueLimits, JobRecord, JobState, Retryability,
    TaskProgress, TraceContext,
};
use yichen_jobs::{
    JobControl, JobExecutionContext, JobExecutionLeaseGuard, JobExecutor, JobHandlerRegistry,
    JobQueueErrorKind, JobStepDiagnostic, JobStepHandler, JobStepOutcome, JobWorkerPool,
    PostgresJobQueue,
};
use yichen_xingshi_runtime::{
    AcceptedFormalMemoryBundleReceipt, AcceptedFormalPrepareRequest, BackupRequest, BarrierStatus,
    BindFormalSourceRequest, BindOrganizerPlanRunRequest, BusinessMutationRequest,
    ClaimNextOrganizerPlanRequest, ClaimPeriodDisposition, ClaimPeriodRequest,
    CognitionSemanticHit, CognitionSemanticSearch, CognitionSemanticSearchError,
    CognitionSemanticSearchRequest, CommitReceipt, CompleteOrganizerPlanRequest,
    DailySelfReflectionEvidenceSnapshot, EnsureOrganizerPlanRequest, FailOrganizerPlanRequest,
    FinishStepRequest, FormalBarrierKind, FormalBusinessSaveRequest, FormalExecutionLeaseFence,
    FormalMemoryBundleReceipt, FormalMemoryM01PageEntry, FormalMemoryM01PageRequest,
    FormalMemoryMaintenanceAction, FormalMemoryMaintenanceRequest, FormalMemoryMaintenanceResult,
    FormalMemoryMaintenanceTarget, FormalMemoryRecoveryReadbackReceipt, FormalMemoryZones,
    FormalPeriodHeadResult, FormalPrepareRequest, FormalPrepareResponse, FormalRunRecord,
    FormalRunSourceActivation, FormalRunStatus, FormalRunSupersessionKind, FormalRuntimeHealth,
    FormalSettingsRecord, FormalSourceBindingReceipt, FormalSourceSelection, FormalStepKind,
    FormalStepStatus, FormalTaskKind, HardPermission, HostBusinessBundleFreezeRequest, JournalKind,
    MAX_FORMAL_BATCH_STORED_BYTES, OfflineRepairFormalSettlement,
    OfflineRepairFormalSettlementRequest, OrganizerClaimDisposition, OrganizerClaimResult,
    OrganizerPlanRecord, OrganizerPlanStatus, OrganizerScheduleStatus, OrganizerTaskKind,
    OrganizerTaskScheduleStatus, OrganizerUserActivityRequest, OrganizerWriteLeaseRequest,
    OrganizerWriteScope, P0_READING_VIEW_POLICY_ID, PostgresXingshiFormalStore, ProposalEnvelope,
    ReadingIncrementFenceDisposition, ReadingIncrementFenceRequest, ReadingIncrementFenceResult,
    ReadingIncrementSnapshotRequest, ReadingIncrementSnapshotResult, RecordBarrierRequest,
    RecoverFailedOrganizerPlanRequest, ReleaseOrganizerWriteLeaseRequest,
    ReleaseReadingIncrementFenceRequest, RuntimeBusinessGetRequest, RuntimeBusinessQueryRequest,
    RuntimeReadProjection, RuntimeRelationshipHit, SettleFormalOrganizerPlanRequest,
    StagedProposalNode, StartStepRequest, TaskBoundCognitionPrepareRequest,
    TaskBoundReflectionDisposition, TaskBoundReflectionDraft, UpsertFormalSettingsRequest,
    XINGSHI_FORMAL_BINDING_PROFILE_ID, XingshiFormalError, XingshiFormalErrorKind,
    XingshiIncrementalBackupReceipt, XingshiRowRestoreReceipt, XingshiRowRestoreRequest,
    XingshiTargetJournalBinding, enqueue_formal_job, formal_business_save_candidate_sha256,
    formal_memory_maintenance_candidate_sha256, host_business_source_coverage_sha256,
    host_business_source_coverage_sha256_for_version, yearly_journal_period_basis,
    yearly_journal_source_window, yearly_journal_plan_window, YearlyJournalPeriodBasis,
    staged_proposal_aggregate_sha256, validate_proposal_envelope, validate_restricted_reading_view,
    validate_sidecar_manifest_receipt_for_accepted_request,
};

use crate::auth::DesktopIdentityState;
use crate::beichen::{
    DesktopBeichenState, XingshiFormalComponentStatus, XingshiFormalDebugChannelRequest,
    XingshiFormalDebugEvent, XingshiFormalDebugSettings, XingshiFormalHealthUpdateRequest,
    XingshiFormalHostGateway, XingshiFormalNotebookBackupRequest,
    XingshiFormalNotebookBackupResponse, XingshiFormalNotebookBackupStatus,
    XingshiFormalSidecarFailure, XingshiFormalTimeUpdateRequest,
};
use crate::cognition_chain_diagnostics::{
    FormalCommitAppliedObservation, FormalCommitFinishedObservation, RecoveryFinishedObservation,
};
use crate::diagnostics::support_log::{PeriodicSchedulerObserver, SchedulerOperation, process_log};
use crate::ipc;
use crate::mode::DesktopModeState;
use crate::postgres::DesktopPostgresState;
use crate::xingshi_recovery::DesktopXingshiRecoveryState;

#[path = "xingshi_manual.rs"]
pub(crate) mod manual;

#[path = "xingshi_external_access.rs"]
pub(crate) mod external_access;

#[path = "xingshi_memory_source.rs"]
mod memory_source;

#[path = "xingshi_formal_maintenance.rs"]
mod maintenance;

#[path = "xingshi_model_dispatch.rs"]
mod model_dispatch;

#[cfg(test)]
#[path = "xingshi_formal_supervisor_shutdown_tests.rs"]
mod supervisor_shutdown_regression;

pub(crate) fn hydrate_migration_memory_source_page(response: Value, cursor: u64,
    read: impl FnMut(&Value) -> Result<Value, &'static str>) -> Result<Value, &'static str> {
    memory_source::hydrate_source_page(response, cursor, read)
}

pub(crate) const XINGSHI_FORMAL_TASK_GROUP_ID: &str = "xingshi_graph";
pub(crate) const XINGSHI_FORMAL_TASK_GROUP_TITLE: &str = "星识云图";
const STARTUP_IDENTITY_TRANSITION_GENERATION: u64 = u64::MAX;
const SUPERVISOR_INTERVAL: Duration = Duration::from_secs(15);
const SUPERVISOR_HEARTBEAT_STALE_AFTER_MS: u64 = 120_000;
const SIDECAR_POLL_INTERVAL: Duration = Duration::from_millis(250);
const MAX_FORMAL_DIAGNOSTIC_CHECKPOINT_BYTES: u64 = 16 * 1024 * 1024;
const HUB_AGENT_MODEL_INVOCATION_UNCERTAIN: &str = "HUB-AGENT-MODEL-INVOCATION-UNCERTAIN";
const ORGANIZER_PLAN_CATCH_UP_LIMIT: usize = 4_096;
const ORGANIZER_DESKTOP_WORKER_ID: &str = "desktop-xingshi-organizer";
const ORGANIZER_FORMAL_LEASE_MS: u64 = 6 * 60 * 60 * 1_000;
const FORMAL_MEMORY_SOURCE_PAGE_LIMIT: u64 = 50;
const FORMAL_MEMORY_SOURCE_CATCH_UP_PAGE_LIMIT: usize = 4;
const FORMAL_MEMORY_WRITE_LEASE_MS: u64 = 30_000;
const XINGSHI_FORMAL_WORKER_OPERATIONS: [&str; 11] = [
    "xingshi.formal.preflight",
    "xingshi.formal.source_manifest",
    "xingshi.formal.daily_event",
    "xingshi.formal.daily_cognition_and_temporary_knowledge",
    "xingshi.formal.daily_relationship_and_organization",
    "xingshi.formal.weekly_journal_write",
    "xingshi.formal.monthly_journal_write",
    "xingshi.formal.yearly_journal_write",
    "xingshi.formal.commit",
    "xingshi.formal.backup",
    "xingshi.formal.finalize",
];
static ARTIFACT_STAGING_SEQUENCE: AtomicU64 = AtomicU64::new(1);
static FORMAL_HEALTH_OBSERVATION_SEQUENCE: AtomicU64 = AtomicU64::new(1);
#[cfg(test)]
static FORMAL_TEST_FAIL_AFTER_SIDECAR_SUCCESS: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static FORMAL_TEST_PENDING_POLL_OBSERVED: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static FORMAL_TEST_MODEL_CHECKPOINT_SAFE_POINT_OBSERVED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SidecarFormalStepKind {
    Preflight,
    SourceManifest,
    DailyEvent,
    DailyCognitionAndTemporaryKnowledge,
    DailyRelationshipAndOrganization,
    WeeklyJournalWrite,
    MonthlyJournalWrite,
    YearlyJournalWrite,
    ContributionCommit,
    Backup,
    Finalize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SidecarFormalSubmitRequest {
    pub run_id: String,
    pub job_id: String,
    pub step_id: String,
    pub attempt: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continuation_source_beichen_run_id: Option<String>,
    pub workspace_id: String,
    pub actor_id: String,
    pub task_kind: String,
    pub period_key: String,
    pub timezone_name: String,
    pub window_start_unix_ms: u64,
    pub window_end_exclusive_unix_ms: u64,
    pub generation: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes_run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersession_kind: Option<yichen_xingshi_runtime::FormalRunSupersessionKind>,
    pub source_fingerprint_sha256: String,
    pub target_journal_binding: XingshiTargetJournalBinding,
    pub step_kind: SidecarFormalStepKind,
    pub graph_hash: String,
    pub binding_version: u32,
    pub prompt_bundle_hash: String,
    pub output_contract_version: String,
    pub source_manifest_sha256: String,
    pub p0_policy_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p0_receipt_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_manifest_ref: Option<String>,
    pub source_batch_refs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub business_source_bundle: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formal_table_rows: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relationship_subjects: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reflection_task_context: Option<XingshiReflectionTaskContext>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reflection_evidence_bundle: Option<Value>,
    pub channel_id: String,
    pub model_id: String,
    pub route_generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SidecarFormalJobRef {
    pub run_id: String,
    pub job_id: String,
    pub step_id: String,
    pub attempt: u32,
    pub timezone_name: String,
    pub window_start_unix_ms: u64,
    pub window_end_exclusive_unix_ms: u64,
    pub generation: u64,
    pub supersedes_run_id: Option<String>,
    pub supersession_kind: Option<yichen_xingshi_runtime::FormalRunSupersessionKind>,
    pub source_fingerprint_sha256: String,
    pub target_journal_binding_sha256: String,
    pub beichen_run_id: String,
    pub input_sha256: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SidecarFormalSubmitResult {
    pub run_id: String,
    pub job_id: String,
    pub step_id: String,
    pub attempt: u32,
    pub timezone_name: String,
    pub window_start_unix_ms: u64,
    pub window_end_exclusive_unix_ms: u64,
    pub generation: u64,
    pub supersedes_run_id: Option<String>,
    pub supersession_kind: Option<yichen_xingshi_runtime::FormalRunSupersessionKind>,
    pub source_fingerprint_sha256: String,
    pub target_journal_binding_sha256: String,
    pub beichen_run_id: String,
    pub input_sha256: String,
}

impl From<SidecarFormalSubmitResult> for SidecarFormalJobRef {
    fn from(value: SidecarFormalSubmitResult) -> Self {
        Self {
            run_id: value.run_id,
            job_id: value.job_id,
            step_id: value.step_id,
            attempt: value.attempt,
            timezone_name: value.timezone_name,
            window_start_unix_ms: value.window_start_unix_ms,
            window_end_exclusive_unix_ms: value.window_end_exclusive_unix_ms,
            generation: value.generation,
            supersedes_run_id: value.supersedes_run_id,
            supersession_kind: value.supersession_kind,
            source_fingerprint_sha256: value.source_fingerprint_sha256,
            target_journal_binding_sha256: value.target_journal_binding_sha256,
            beichen_run_id: value.beichen_run_id,
            input_sha256: value.input_sha256,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SidecarFormalPollError {
    pub code: String,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default)]
    pub retry_after_ms: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SidecarFormalPollResult {
    pub state: String,
    #[serde(default)]
    pub beichen_status: Option<String>,
    #[serde(default)]
    pub output_kind: Option<String>,
    #[serde(default)]
    pub output_contract_version: Option<String>,
    #[serde(default)]
    pub output: Option<Value>,
    #[serde(default)]
    pub output_artifact: Option<SidecarFormalArtifactDescriptor>,
    #[serde(default)]
    pub output_ref: Option<String>,
    #[serde(default)]
    pub output_sha256: Option<String>,
    #[serde(default)]
    pub error: Option<SidecarFormalPollError>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SidecarFormalArtifactDescriptor {
    pub schema_version: u32,
    pub artifact_ref: String,
    pub artifact_kind: String,
    pub artifact_sha256: String,
    pub total_bytes: u64,
    pub content_type: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReflectionTargetRequest {
    pub schema_version: u32,
    pub formal_run_id: String,
    pub formal_step_id: String,
    pub daily_commit_receipt_sha256: String,
    pub daily_source_manifest_sha256: String,
    pub checked_at: String,
    pub daily_cutoff: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReflectionTargetSnapshot {
    pub field_key: String,
    pub revision: u64,
    pub content: String,
    pub modified_at: Option<String>,
    pub content_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReflectionTargetReceipt {
    pub schema_version: u32,
    pub formal_run_id: String,
    pub formal_step_id: String,
    pub daily_commit_receipt_sha256: String,
    pub daily_source_manifest_sha256: String,
    pub checked_at: String,
    pub daily_cutoff: String,
    pub target: XingshiReflectionTargetSnapshot,
    pub blank: bool,
    pub mature_strictly_over_7d: bool,
    pub input_sha256: String,
    pub target_receipt_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReflectionTaskPreviewRequest {
    pub schema_version: u32,
    pub formal_run_id: String,
    pub formal_step_id: String,
    pub daily_source_manifest_sha256: String,
    pub checked_at: String,
    pub daily_cutoff: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReflectionTaskPreviewReceipt {
    pub schema_version: u32,
    pub formal_run_id: String,
    pub formal_step_id: String,
    pub daily_source_manifest_sha256: String,
    pub checked_at: String,
    pub daily_cutoff: String,
    pub target: XingshiReflectionTargetSnapshot,
    pub blank: bool,
    pub mature_strictly_over_7d: bool,
    pub already_reviewed: bool,
    pub input_sha256: String,
    pub preview_receipt_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReflectionTaskContext {
    pub schema_version: u32,
    pub eligibility: String,
    pub preview: XingshiReflectionTaskPreviewReceipt,
    pub evidence_available: bool,
    pub evidence_coverage_sha256: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReflectionPrepareRequest {
    pub schema_version: u32,
    pub formal_run_id: String,
    pub formal_step_id: String,
    pub daily_commit_receipt_sha256: String,
    pub daily_source_manifest_sha256: String,
    pub checked_at: String,
    pub daily_cutoff: String,
    pub target_receipt: XingshiReflectionTargetReceipt,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_artifact: Option<SidecarFormalArtifactDescriptor>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReflectionEvidenceWindow {
    pub window_start: Option<String>,
    pub window_end_exclusive: Option<String>,
    pub record_count: Option<u64>,
    pub source_fingerprint_sha256: Option<String>,
    pub p0_batch_refs: Option<Vec<String>>,
    pub coverage_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReflectionPrepareReceipt {
    pub schema_version: u32,
    pub execution_id: String,
    pub formal_run_id: String,
    pub formal_step_id: String,
    pub daily_commit_receipt_sha256: String,
    pub daily_source_manifest_sha256: String,
    pub checked_at: String,
    pub daily_cutoff: String,
    pub eligibility: String,
    pub score_allowed: bool,
    pub target: XingshiReflectionTargetSnapshot,
    pub evidence_window: Option<XingshiReflectionEvidenceWindow>,
    pub review_id: Option<String>,
    pub input_sha256: String,
    pub receipt_sha256: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReflectionDraftSubmitRequest {
    pub schema_version: u32,
    pub beichen_run_id: String,
    pub prepare_receipt: XingshiReflectionPrepareReceipt,
    pub draft: TaskBoundReflectionDraft,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReflectionSubmitResponse {
    pub schema_version: u32,
    pub execution_id: String,
    pub review_id: Option<String>,
    pub score: Option<u8>,
    pub decision: String,
    pub state: String,
    pub governance_request_id: Option<String>,
    pub result_artifact_ref: String,
    pub result_artifact_sha256: String,
    pub receipt_sha256: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormalMemorySourcePageEnvelope {
    schema_version: u32,
    source: String,
    page: FormalMemorySourceExperiencePage,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormalMemorySourceExperiencePage {
    #[serde(default)]
    schema_version: Option<String>,
    items: Vec<Value>,
    cursor: u64,
    next_cursor: u64,
    has_more: bool,
    high_watermark: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FormalMemorySourceSyncStatus {
    CaughtUp,
    CatchUpPending,
    ReadingIncrementFenced,
}

#[derive(Clone, Copy)]
struct FormalMemoryConversationObservation<'a> {
    owner_person_id: &'a str,
    personal_workspace_id: &'a str,
    request_id: &'a str,
    trace_id: &'a str,
}

impl FormalMemoryConversationObservation<'_> {
    fn scope(
        &self,
        observed_at_unix_ms: u64,
    ) -> crate::cognition_chain_diagnostics::ObservationScope<'_> {
        crate::cognition_chain_diagnostics::ObservationScope {
            owner_person_id: self.owner_person_id,
            personal_workspace_id: self.personal_workspace_id,
            request_id: self.request_id,
            observed_at_unix_ms,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalRunOnceRequest {
    pub task_kind: FormalTaskKind,
    pub period_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_selection: Option<FormalSourceSelection>,
}

impl XingshiFormalRunOnceRequest {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        validate_formal_period_key(self.task_kind, &self.period_key)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct XingshiFormalRunOnceResult {
    pub task_group_id: String,
    pub run_id: String,
    pub job_id: String,
    pub duplicate: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiOrganizerActivityRecordRequest {
    pub occurred_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct XingshiOrganizerActivityHostRequest {
    schema_version: u32,
    occurred_at_unix_ms: u64,
}

impl XingshiOrganizerActivityHostRequest {
    fn validate(&self) -> Result<(), &'static str> {
        if self.schema_version != 1 || self.occurred_at_unix_ms == 0 {
            return Err("xingshi.organizer_activity_invalid_request");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiOrganizerPlanClaimRequest {
    pub worker_id: String,
    pub lease_id: String,
    pub lease_duration_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiOrganizerPlanCompleteRequest {
    pub plan_id: String,
    pub worker_id: String,
    pub lease_id: String,
    pub status: OrganizerPlanStatus,
    pub receipt_id: String,
    pub result: Value,
    pub result_sha256: String,
    pub completed_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiOrganizerPlanFailRequest {
    pub plan_id: String,
    pub worker_id: String,
    pub lease_id: String,
    pub receipt_id: String,
    pub error_code: String,
    pub failed_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiOrganizerPlanRecoverRequest {
    pub plan_id: String,
    pub expected_error_code: String,
    pub expected_updated_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReadingIncrementFenceAcquireRequest {
    pub fence_id: String,
    pub holder_id: String,
    pub lease_duration_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReadingIncrementFenceReleaseRequest {
    pub fence_id: String,
    pub holder_id: String,
    pub released_at_unix_ms: u64,
}

/// Read a bounded sequence of complete formal-memory records under a single
/// short-lived freeze. The caller never owns the fence and therefore cannot
/// accidentally leave memory ingestion blocked after a failed read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiReadingIncrementSnapshotRequest {
    pub fence_id: String,
    pub holder_id: String,
    pub lease_duration_ms: u64,
    #[serde(default)]
    pub history_generation: Option<u64>,
    pub after_origin_m01_seq: u64,
    pub max_records: u32,
    pub max_output_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredFormalHostInvocation {
    schema_version: u32,
    request_sha256: String,
    result: XingshiFormalRunOnceResult,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalGetRequest {
    pub run_id: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct XingshiFormalGetResult {
    pub run: FormalRunRecord,
    pub job: Option<JobRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SidecarFormalFailureDiagnosticRequest {
    job_ref: SidecarFormalJobRef,
    workspace_id: String,
    actor_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalFailureDiagnosticProjection {
    pub schema_version: u8,
    pub read_only: bool,
    pub beichen_status: String,
    pub outer_error_code: Option<String>,
    pub typed_terminal: Option<XingshiFormalTypedTerminalDiagnostic>,
    pub legacy_terminal_error_code: Option<String>,
    pub detail_source: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalTypedTerminalDiagnostic {
    pub schema_version: u8,
    pub source: String,
    pub error_code: String,
    pub error_module: String,
    pub llm_error_retryable: bool,
    pub llm_attempt: u32,
    pub timeout_subtype: Option<String>,
    pub queue_milliseconds: Option<u64>,
    pub total_milliseconds: Option<u64>,
    pub task_started_observed: bool,
    pub stream_started_observed: bool,
    pub stream_delta_observed: bool,
    pub stream_reset_observed: bool,
    pub task_progress_observed: bool,
    pub task_failed_observed: bool,
    pub event_history_truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalIntegrityProjection {
    pub schema_version: u32,
    pub read_only: bool,
    pub observed_at_unix_ms: u64,
    pub run_id: String,
    pub task_kind: FormalTaskKind,
    pub period_key: String,
    pub route: Value,
    pub source_manifest_sha256: Option<String>,
    pub source_fingerprint_sha256: Option<String>,
    pub current_m01_watermark: u64,
    pub period_head: FormalPeriodHeadResult,
    pub commit_receipts: Vec<CommitReceipt>,
    pub source_activation: Option<FormalRunSourceActivation>,
    pub organizer_marker: OrganizerTaskScheduleStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiM01WatermarkProjection {
    pub schema_version: u8,
    pub read_only: bool,
    pub observed_at_unix_ms: u64,
    pub watermark: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalEmptyRequest {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum XingshiBasicStoreProbeState {
    Healthy,
    NeedsAttention,
    Quarantined,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiBasicStoreProbeResult {
    pub unit_id: String,
    pub state: XingshiBasicStoreProbeState,
    pub diagnostic_code: Option<String>,
    pub quarantine_reason: Option<String>,
    pub storage_failure_confirmed: bool,
    pub connection_replacement_available: bool,
    pub observed_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiBasicStoreRecoverRequest {
    pub effect_confirmed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiBasicStoreRecoverResult {
    pub unit_id: String,
    pub action_ref: String,
    pub state: String,
    pub connection_replaced: bool,
    pub roundtrip_verified: bool,
    pub formal_memory_caught_up: bool,
    pub quarantine_cleared: bool,
    pub recovery_cache_closed: bool,
    pub recovery_cache_confirmed_watermark: u64,
    pub repair_evidence_imported_count: u64,
    pub repair_evidence_confirmed_through_sequence: u64,
    pub supervisor_restarted: bool,
    pub task_queue_settled: bool,
    pub cancelled_job_count: u64,
    pub cancelled_formal_run_count: u64,
    pub cancelled_organizer_run_count: u64,
    pub automatic_resume: bool,
    pub model_cancellation_confirmed_count: u64,
    pub model_cancellation_gap_count: u64,
    pub model_cancellation_gaps: Vec<XingshiRecoveryModelCancellationGap>,
    pub owner_receipt_ref: String,
    pub owner_receipt_sha256: String,
    pub completed_at_unix_ms: u64,
}

#[derive(Default)]
struct BasicStoreRecoveryAttempt {
    notification_notice_id: Option<String>,
    owner: Option<BasicStoreRecoveryOwner>,
    activation_id: Option<String>,
    task_settlement: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BasicStoreRecoveryOwner {
    person_id: String,
    personal_workspace_id: String,
    database_workspace_id: String,
}

fn basic_store_recovery_owner(app: &AppHandle) -> Result<BasicStoreRecoveryOwner, &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let personal_workspace_id = identity
        .authenticated_workspace_id()?
        .ok_or("identity.authentication_required")?;
    let database_workspace_id =
        crate::authenticated_workspace_database_key_for_person(app, &person_id)?;
    let owner = BasicStoreRecoveryOwner {
        person_id,
        personal_workspace_id,
        database_workspace_id,
    };
    ensure_basic_store_recovery_owner(app, &owner)?;
    Ok(owner)
}

fn ensure_basic_store_recovery_owner(
    app: &AppHandle,
    owner: &BasicStoreRecoveryOwner,
) -> Result<(), &'static str> {
    let identity = app.state::<DesktopIdentityState>();
    if identity.authenticated_person_id()?.as_deref() != Some(owner.person_id.as_str())
        || identity.authenticated_workspace_id()?.as_deref()
            != Some(owner.personal_workspace_id.as_str())
        || crate::authenticated_workspace_database_key_for_person(app, &owner.person_id)?
            != owner.database_workspace_id
    {
        return Err("xingshi.formal.basic_store.owner_changed");
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalCancelRequest {
    pub job_id: String,
    pub expected_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalSettingsUpdateRequest {
    pub enabled: bool,
    pub timezone_name: String,
    pub expected_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct XingshiFormalHealth {
    pub task_group_id: String,
    pub task_group_title: String,
    pub binding_profile_id: String,
    pub runtime_ready: bool,
    pub ready_node_ids: Vec<String>,
    pub worker_alive: bool,
    pub scheduler_alive: bool,
    pub postgres_ready: bool,
    pub beichen_analysis_ready: bool,
    pub backup_ready: bool,
    pub analysis_tasks_ready: bool,
    pub cognition_retrieval_mode: String,
    pub cognition_retrieval_degraded: bool,
    pub settings_revision: Option<u64>,
    pub last_heartbeat_unix_ms: Option<u64>,
    pub last_worker_heartbeat_unix_ms: Option<u64>,
    pub last_success_unix_ms: Option<u64>,
    pub last_error_code: Option<String>,
    pub current_run_id: Option<String>,
    pub current_job_id: Option<String>,
    pub current_lease_observed_unix_ms: Option<u64>,
    pub next_due_at_unix_ms: Option<u64>,
    pub pending_runs: u64,
    pub running_runs: u64,
    pub blocked_runs: u64,
    pub failed_runs: u64,
    pub oldest_active_updated_at_unix_ms: Option<u64>,
    pub blocked_reason: Option<String>,
}

#[derive(Default)]
struct FormalHealthState {
    runtime_ready: bool,
    ready_node_ids: Vec<String>,
    worker_alive: bool,
    scheduler_alive: bool,
    postgres_ready: bool,
    beichen_analysis_ready: bool,
    settings_revision: Option<u64>,
    supervisor_heartbeat_unix_ms: Option<u64>,
    worker_heartbeat_unix_ms: Option<u64>,
    last_success_unix_ms: Option<u64>,
    last_error_code: Option<String>,
    current_run_id: Option<String>,
    current_job_id: Option<String>,
    current_lease_observed_unix_ms: Option<u64>,
    next_due_at_unix_ms: Option<u64>,
    pending_runs: u64,
    running_runs: u64,
    blocked_runs: u64,
    failed_runs: u64,
    oldest_active_updated_at_unix_ms: Option<u64>,
    blocked_reason: Option<String>,
}

fn formal_health_snapshot(
    health: &FormalHealthState,
    liveness: SupervisorLiveness,
) -> XingshiFormalHealth {
    let scheduler_alive = matches!(liveness, SupervisorLiveness::Fresh);
    let backup_ready =
        health.runtime_ready && health.worker_alive && scheduler_alive && health.postgres_ready;
    XingshiFormalHealth {
        task_group_id: XINGSHI_FORMAL_TASK_GROUP_ID.to_owned(),
        task_group_title: XINGSHI_FORMAL_TASK_GROUP_TITLE.to_owned(),
        binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
        runtime_ready: health.runtime_ready,
        ready_node_ids: health.ready_node_ids.clone(),
        worker_alive: health.worker_alive,
        scheduler_alive,
        postgres_ready: health.postgres_ready,
        beichen_analysis_ready: health.beichen_analysis_ready,
        backup_ready,
        analysis_tasks_ready: backup_ready && health.beichen_analysis_ready,
        cognition_retrieval_mode: "lexical_fallback".to_owned(),
        cognition_retrieval_degraded: true,
        settings_revision: health.settings_revision,
        last_heartbeat_unix_ms: health.supervisor_heartbeat_unix_ms,
        last_worker_heartbeat_unix_ms: health.worker_heartbeat_unix_ms,
        last_success_unix_ms: health.last_success_unix_ms,
        last_error_code: health.last_error_code.clone(),
        current_run_id: health.current_run_id.clone(),
        current_job_id: health.current_job_id.clone(),
        current_lease_observed_unix_ms: health.current_lease_observed_unix_ms,
        next_due_at_unix_ms: health.next_due_at_unix_ms,
        pending_runs: health.pending_runs,
        running_runs: health.running_runs,
        blocked_runs: health.blocked_runs,
        failed_runs: health.failed_runs,
        oldest_active_updated_at_unix_ms: health.oldest_active_updated_at_unix_ms,
        blocked_reason: health.blocked_reason.clone(),
    }
}

struct ActiveFormalRuntime {
    person_id: String,
    workspace_id: String,
    generation: u64,
    binding: FormalBindingSnapshot,
    stop: Arc<AtomicBool>,
    worker: JobWorkerPool,
    debug_sink: Arc<FormalDebugSink>,
}

const FORMAL_DEBUG_QUEUE_CAPACITY: usize = 128;
const FORMAL_DEBUG_QUEUE_MAX_BYTES: usize = 64 * 1_024;
const FORMAL_DEBUG_BATCH_CAPACITY: usize = 32;
// Four ASCII identifiers of at most 128 bytes plus fixed keys and counters.
// This bounds each event below 2 KiB and a 32-event channel below 64 KiB
// without serializing or allocating an intermediate payload on the worker.
const FORMAL_DEBUG_EVENT_MAX_BYTES: usize = 768;

#[derive(Default)]
struct FormalDebugBuffer {
    applied_revision: Option<u64>,
    events: VecDeque<XingshiFormalDebugEvent>,
}

struct FormalDebugSink {
    active: AtomicBool,
    enabled: AtomicBool,
    dropped: AtomicU64,
    buffer: Mutex<FormalDebugBuffer>,
}

impl FormalDebugSink {
    fn new() -> Self {
        Self {
            active: AtomicBool::new(true),
            enabled: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
            buffer: Mutex::new(FormalDebugBuffer::default()),
        }
    }

    fn enabled(&self) -> bool {
        self.active.load(Ordering::Acquire) && self.enabled.load(Ordering::Acquire)
    }

    fn deactivate(&self) {
        self.active.store(false, Ordering::Release);
        self.enabled.store(false, Ordering::Release);
        self.dropped.store(0, Ordering::Relaxed);
        if let Ok(mut buffer) = self.buffer.try_lock() {
            buffer.events.clear();
            buffer.applied_revision = None;
        }
    }

    fn apply_settings(&self, settings: Option<XingshiFormalDebugSettings>) {
        self.enabled.store(false, Ordering::Release);
        let Ok(mut buffer) = self.buffer.lock() else {
            return;
        };
        if !self.active.load(Ordering::Acquire) {
            buffer.events.clear();
            buffer.applied_revision = None;
            return;
        }
        let revision = settings.map(|settings| settings.settings_revision);
        let enabled = settings.is_some_and(|settings| settings.details_enabled);
        if !enabled || buffer.applied_revision != revision {
            buffer.events.clear();
            self.dropped.store(0, Ordering::Relaxed);
        }
        buffer.applied_revision = revision;
        self.enabled.store(enabled, Ordering::Release);
        // A concurrent stop wins even if it happened during this update.
        if !self.active.load(Ordering::Acquire) {
            self.enabled.store(false, Ordering::Release);
            buffer.events.clear();
            buffer.applied_revision = None;
        }
    }

    fn record(&self, stage: &str, event: Option<&JobStepDiagnostic<'_>>, reason_code: &str) {
        if !self.enabled() {
            return;
        }
        let Ok(mut buffer) = self.buffer.try_lock() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if !self.enabled() {
            return;
        }
        let valid_identifier = |value: &str| {
            !value.is_empty()
                && value.len() <= 128
                && value.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-')
                })
        };
        if !valid_identifier(stage)
            || event.is_some_and(|event| {
                !valid_identifier(event.job_id) || !valid_identifier(event.step_id)
            })
            || buffer.events.len() >= FORMAL_DEBUG_QUEUE_CAPACITY
            || (buffer.events.len() + 1) * FORMAL_DEBUG_EVENT_MAX_BYTES
                > FORMAL_DEBUG_QUEUE_MAX_BYTES
        {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        buffer.events.push_back(XingshiFormalDebugEvent {
            stage: stage.to_owned(),
            job_id: event.map(|event| event.job_id.to_owned()),
            step_id: event.map(|event| event.step_id.to_owned()),
            attempt: event.map(|event| event.attempt),
            reason_code: valid_identifier(reason_code).then(|| reason_code.to_owned()),
            count: None,
        });
    }

    fn take_channel(&self) -> Option<XingshiFormalDebugChannelRequest> {
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        let mut buffer = self.buffer.try_lock().ok()?;
        if !self.active.load(Ordering::Acquire) {
            return None;
        }
        let mut events = Vec::new();
        if self.enabled() {
            let dropped = self.dropped.swap(0, Ordering::Relaxed);
            if dropped > 0 {
                events.push(XingshiFormalDebugEvent {
                    stage: "debug_queue_dropped".to_owned(),
                    job_id: None,
                    step_id: None,
                    attempt: None,
                    reason_code: None,
                    count: Some(dropped),
                });
            }
            while events.len() < FORMAL_DEBUG_BATCH_CAPACITY {
                let Some(event) = buffer.events.pop_front() else {
                    break;
                };
                events.push(event);
            }
        }
        Some(XingshiFormalDebugChannelRequest {
            schema_version: 1,
            applied_revision: buffer.applied_revision,
            events,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FormalBindingSnapshot {
    graph_id: String,
    graph_hash: String,
    prompt_bundle_hash: String,
    binding_version: u32,
    output_contract_version: u32,
    analysis_route: Option<FormalAnalysisRoute>,
    ready_node_ids: Vec<String>,
}

const FORMAL_DEFAULT_BINDING_UNAVAILABLE: &str = "xingshi.formal.default_binding_unavailable";
const SCRIPT_ONLY_BACKUP_GRAPH_ID: &str = "xingshi.formal.script_only.monthly_backup.v1";

#[derive(Clone, Debug, PartialEq, Eq)]
struct FormalAnalysisRoute {
    channel_id: String,
    model_id: String,
    generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SidecarFormalBindingResult {
    pub profile_id: String,
    pub graph_id: String,
    pub graph_hash: String,
    pub binding_version: u32,
    pub prompt_bundle_hash: String,
    pub formal_system_prompt_revision: u32,
    pub formal_system_prompt_sha256: String,
    pub output_contract_version: u32,
    pub runtime_ready: bool,
    pub node_bindings: Vec<SidecarFormalNodeBinding>,
    pub display_graph: SidecarFormalDisplayGraph,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SidecarFormalNodeBinding {
    pub node_id: String,
    pub executor: String,
    pub operation: String,
    pub step_kind: Option<String>,
    pub runtime_ready: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SidecarFormalDisplayGraph {
    pub title: String,
    pub published_at: String,
    pub nodes: Vec<FormalGraphNodeProjection>,
    pub edges: Vec<FormalGraphEdgeProjection>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormalGraphPoint {
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormalGraphSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormalGraphNodeProjection {
    pub node_id: String,
    pub node_type: String,
    pub title: String,
    pub description: String,
    pub position: FormalGraphPoint,
    pub size: FormalGraphSize,
    pub executor: String,
    pub operation: String,
    pub step_kind: Option<String>,
    pub runtime_ready: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormalGraphEdgeProjection {
    pub edge_id: String,
    pub from_node: String,
    pub from_port: String,
    pub to_node: String,
    pub to_port: String,
    pub data_type: String,
    pub label: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct XingshiFormalGraphProjection {
    pub state: &'static str,
    pub reason: Option<&'static str>,
    pub binding_profile_id: Option<String>,
    pub graph_id: Option<String>,
    pub graph_hash: Option<String>,
    pub binding_version: Option<u32>,
    pub output_contract_version: Option<u32>,
    pub runtime_ready: bool,
    pub title: Option<String>,
    pub published_at: Option<String>,
    pub nodes: Vec<FormalGraphNodeProjection>,
    pub edges: Vec<FormalGraphEdgeProjection>,
}

struct FormalRuntimeInner {
    active: Option<ActiveFormalRuntime>,
    health: FormalHealthState,
    // This is deliberately owner-local and resets on process start: the
    // no-model retention pass must run once on every successful startup and
    // at most once per workspace-local calendar day while the supervisor lives.
    last_history_maintenance: Option<maintenance::HistorySweep>,
}

const FORMAL_SUPERVISOR_PANIC_PAYLOAD_MAX_CHARS: usize = 160;

fn formal_supervisor_panic_diagnostic(
    stage: Option<&'static str>,
    payload: &(dyn Any + Send),
) -> (String, String) {
    let allowed_stages = [
        "store_settings",
        "m01_ingest",
        "history_maintenance",
        "due_organizer",
        "backup_recovery",
        "runtime_health",
    ];
    let stage = stage
        .filter(|stage| allowed_stages.contains(stage))
        .unwrap_or("unknown");
    let error_code = format!("xingshi.formal_supervisor_panicked.{stage}");
    let blocked_reason = format!(
        "{error_code}:{}",
        formal_supervisor_panic_payload_summary(payload)
    );
    (error_code, blocked_reason)
}

fn formal_supervisor_panic_payload_summary(payload: &(dyn Any + Send)) -> String {
    let Some(raw) = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
    else {
        return "non_string_payload".to_owned();
    };
    let first_line = raw.lines().next().unwrap_or_default().trim();
    if first_line.is_empty() {
        return "empty_payload".to_owned();
    }
    let lower = first_line.to_ascii_lowercase();
    if [
        "password",
        "secret",
        "token",
        "api_key",
        "authorization",
        "bearer",
        "cookie",
        "credential",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return "payload_redacted".to_owned();
    }

    let mut summary = String::new();
    let mut previous_was_space = false;
    for character in first_line.chars() {
        if summary.chars().count() >= FORMAL_SUPERVISOR_PANIC_PAYLOAD_MAX_CHARS {
            break;
        }
        let sanitized = if character.is_ascii_alphanumeric()
            || matches!(
                character,
                ' ' | '.' | ',' | ':' | ';' | '_' | '-' | '/' | '(' | ')' | '[' | ']'
            ) {
            character
        } else {
            ' '
        };
        if sanitized == ' ' {
            if previous_was_space {
                continue;
            }
            previous_was_space = true;
        } else {
            previous_was_space = false;
        }
        summary.push(sanitized);
    }
    let summary = summary.trim();
    if summary.is_empty() {
        "payload_unavailable".to_owned()
    } else {
        summary.to_owned()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SupervisorLiveness {
    Missing,
    Starting,
    Fresh,
    Stale,
    Finished,
}

fn classify_supervisor_liveness(
    slot: &Option<JoinHandle<()>>,
    last_heartbeat_unix_ms: Option<u64>,
    now_unix_ms: u64,
) -> SupervisorLiveness {
    let Some(handle) = slot else {
        return SupervisorLiveness::Missing;
    };
    if handle.is_finished() {
        return SupervisorLiveness::Finished;
    }
    let Some(last_heartbeat) = last_heartbeat_unix_ms else {
        return SupervisorLiveness::Starting;
    };
    if now_unix_ms.saturating_sub(last_heartbeat) > SUPERVISOR_HEARTBEAT_STALE_AFTER_MS {
        SupervisorLiveness::Stale
    } else {
        SupervisorLiveness::Fresh
    }
}

pub struct DesktopXingshiFormalState {
    artifact_store: FormalHostArtifactStore,
    notice_outbox: Result<crate::xingshi_notice::XingshiNoticeOutbox, &'static str>,
    incomplete_run_cursor: Mutex<Option<(String, String)>>,
    boundary_followup_cursor: Mutex<Option<(String, String, String)>>,
    inner: Mutex<FormalRuntimeInner>,
    supervisor_signal: Arc<(Mutex<u64>, Condvar)>,
    supervisor_shutdown: AtomicBool,
    supervisor_stop_active_on_exit: AtomicBool,
    supervisor: Mutex<Option<JoinHandle<()>>>,
    supervisor_generation: AtomicU64,
    supervisor_stage: Mutex<Option<&'static str>>,
    self_identity_sync_diagnostics: Mutex<PeriodicSchedulerObserver<(u64, String, String)>>,
    hot_reload_generation: AtomicU64,
    offline_recovery_active: Arc<AtomicBool>,
    online_operations: Arc<XingshiOnlineOperationTracker>,
    identity_transition_active: Mutex<IdentityTransitionOwnership>,
    identity_transition_owner: Arc<()>,
    identity_transition_idle: Condvar,
    offline_recovery_transition: Mutex<()>,
    offline_recovery_generation: AtomicU64,
    basic_store_recovery_inflight: Arc<AtomicBool>,
}

struct BasicStoreRecoveryGuard {
    inflight: Arc<AtomicBool>,
}

impl BasicStoreRecoveryGuard {
    fn claim(inflight: &Arc<AtomicBool>) -> Result<Self, &'static str> {
        inflight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "xingshi.formal.basic_store.recovery_in_progress")?;
        Ok(Self {
            inflight: Arc::clone(inflight),
        })
    }
}

impl Drop for BasicStoreRecoveryGuard {
    fn drop(&mut self) {
        self.inflight.store(false, Ordering::Release);
    }
}

pub(crate) struct XingshiOnlineOperationTracker {
    active: Mutex<usize>,
    idle: Condvar,
}

pub(crate) struct XingshiOnlineOperationGuard {
    tracker: Arc<XingshiOnlineOperationTracker>,
}

impl XingshiOnlineOperationTracker {
    fn new() -> Self {
        Self {
            active: Mutex::new(0),
            idle: Condvar::new(),
        }
    }

    pub(crate) fn begin(
        self: &Arc<Self>,
        offline_recovery_active: &AtomicBool,
    ) -> Result<XingshiOnlineOperationGuard, &'static str> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?;
        if offline_recovery_active.load(Ordering::Acquire) {
            return Err("xingshi.offline_recovery_active");
        }
        *active = active
            .checked_add(1)
            .ok_or("xingshi.formal_state_unavailable")?;
        Ok(XingshiOnlineOperationGuard {
            tracker: Arc::clone(self),
        })
    }

    fn wait_idle(&self, timeout: Duration) -> Result<(), &'static str> {
        let started = Instant::now();
        let mut active = self
            .active
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?;
        while *active != 0 {
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err("xingshi.formal_online_operation_drain_timed_out");
            }
            let (next, outcome) = self
                .idle
                .wait_timeout(active, remaining)
                .map_err(|_| "xingshi.formal_state_unavailable")?;
            active = next;
            if outcome.timed_out() && *active != 0 {
                return Err("xingshi.formal_online_operation_drain_timed_out");
            }
        }
        Ok(())
    }
}

impl Drop for XingshiOnlineOperationGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.tracker.active.lock() {
            *active = active.saturating_sub(1);
            if *active == 0 {
                self.tracker.idle.notify_all();
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XingshiOfflineRecoveryToken {
    generation: u64,
}

#[derive(Default)]
struct IdentityTransitionOwnership {
    serial: u64,
    active: Option<u64>,
}

pub(crate) struct XingshiIdentityTransitionToken {
    owner: Arc<()>,
    serial: u64,
    recovery: IdentityTransitionRecovery,
}

enum IdentityTransitionRecovery {
    StartupFence,
    Online(XingshiOfflineRecoveryToken),
}

impl DesktopXingshiFormalState {
    pub(crate) fn terminal_notice_status(
        &self,
        actor_id: &str,
        workspace_id: &str,
    ) -> Result<Value, &'static str> {
        self.notice_outbox
            .as_ref()
            .map_err(|code| *code)?
            .snapshot(actor_id, workspace_id)
    }

    fn maintain_task_boundaries(&self, app: &AppHandle, actor: &str, workspace: &str) -> Result<(), &'static str> {
        let _operation = self.begin_online_operation()?;
        let outbox = self.notice_outbox.as_ref().map_err(|code| *code)?;
        let postgres = app.state::<DesktopPostgresState>();
        let database_workspace = crate::authenticated_workspace_database_key_for_person(app, actor)?;
        let store = postgres.xingshi_formal()?;
        let probe = postgres.xingshi_schedule_probe()?;
        let cursor = outbox.boundary_scan_cursor(actor, workspace)?;
        let candidates = probe.task_boundary_run_ids(
            &database_workspace, outbox.boundary_activation_unix_ms()?, cursor.as_ref(),
        )?;
        for (created_at, run_id) in &candidates {
            match self.enqueue_task_boundary_observation(&store, actor, workspace, &database_workspace, run_id) {
                Ok(()) => {}
                Err(crate::xingshi_task_boundary::TaskBoundaryObservationFailure::RunProof(code)) => {
                    outbox.record_boundary_observation_error(actor, workspace, run_id, code);
                }
                Err(crate::xingshi_task_boundary::TaskBoundaryObservationFailure::SharedStorage(code)) => return Err(code),
            }
            outbox.set_boundary_scan_cursor(actor, workspace, Some((*created_at, run_id.clone())))?;
        }
        if candidates.is_empty() {
            outbox.set_boundary_scan_cursor(actor, workspace, None)?;
        }
        // Previously active legacy runs stay eligible for their real end even
        // when a later scan no longer classifies them as active.
        let after = self.boundary_followup_cursor.lock().map_err(|_| "xingshi.formal_state_unavailable")?
            .as_ref().filter(|(owner, scope, _)| owner == actor && scope == workspace)
            .map(|(_, _, id)| id.clone());
        let unfinished = outbox.boundary_unfinished_run_ids(actor, workspace, after.as_deref(), 16)?;
        for run_id in &unfinished {
            match self.enqueue_task_boundary_observation(&store, actor, workspace, &database_workspace, run_id) {
                Ok(()) => {}
                Err(crate::xingshi_task_boundary::TaskBoundaryObservationFailure::RunProof(code)) => {
                    outbox.record_boundary_observation_error(actor, workspace, run_id, code);
                }
                Err(crate::xingshi_task_boundary::TaskBoundaryObservationFailure::SharedStorage(code)) => return Err(code),
            }
            *self.boundary_followup_cursor.lock().map_err(|_| "xingshi.formal_state_unavailable")? =
                Some((actor.to_owned(), workspace.to_owned(), run_id.clone()));
        }
        if unfinished.is_empty() {
            *self.boundary_followup_cursor.lock().map_err(|_| "xingshi.formal_state_unavailable")? = None;
        }
        Ok(())
    }

    fn enqueue_task_boundary_observation(
        &self, store: &PostgresXingshiFormalStore, actor: &str, workspace: &str,
        database_workspace: &str, run_id: &str,
    ) -> Result<(), crate::xingshi_task_boundary::TaskBoundaryObservationFailure> {
        use crate::xingshi_task_boundary::TaskBoundaryObservationFailure::{self, RunProof, SharedStorage};
        let Some((run, job, receipt)) = store.get_run_completion(database_workspace, actor, run_id)
            .map_err(|error| TaskBoundaryObservationFailure::from_run_read(error.kind(), error.diagnostic_code()))? else {
                return Err(RunProof("xingshi.notice_boundary_owner_unavailable"));
            };
        if run.task_kind == FormalTaskKind::MonthlyBackup { return Ok(()); }
        let outbox = self.notice_outbox.as_ref().map_err(|code| SharedStorage(*code))?;
        let start = crate::xingshi_task_boundary::task_boundary_start(&run, actor, workspace).map_err(RunProof)?;
        let confirmed_success = formal_chain_completion_ready(&run, &job, receipt.is_some());
        let confirmed_failure = run.status == FormalRunStatus::Failed && job.state == JobState::Failed;
        let confirmed_cancel = run.status == FormalRunStatus::Cancelled && job.state == JobState::Cancelled;
        let committed_task_tail = receipt.is_some()
            && matches!(run.status, FormalRunStatus::Completed | FormalRunStatus::CompletedNoop)
            && (job.state == JobState::Cancelled
                || (completed_cognition_run(&run) && job.state == JobState::Failed));
        let user_closed_failed_attempt = run.status == FormalRunStatus::Cancelled && job.state == JobState::Failed
            && run.error_code.as_deref() == Some(crate::xingshi_task_boundary::USER_CANCEL_REASON);
        let end = if confirmed_success || confirmed_failure || confirmed_cancel || user_closed_failed_attempt || committed_task_tail {
            let watermark = match store.formal_memory_m01_watermark(database_workspace) {
                Ok(cursor) => json!({"state": "available", "observation_kind": "current_source_ingest_cursor",
                    "origin_m01_seq": cursor, "observed_at_unix_ms": ipc::unix_time_ms().map_err(SharedStorage)?}),
                Err(error) => json!({"state": "unavailable", "observation_kind": "current_source_ingest_cursor",
                    "reason_code": error.diagnostic_code()}),
            };
            let attempt_error = job.error.as_ref().map(|error| error.code.as_str());
            let error_code = if confirmed_failure || user_closed_failed_attempt {
                Some((if user_closed_failed_attempt { attempt_error } else { run.error_code.as_deref().or(attempt_error) })
                    .filter(|code| !code.is_empty() && code.len() <= 160
                        && code.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte)))
                    .unwrap_or("xingshi.formal.failure_detail_unavailable"))
            } else { None };
            let stage = if confirmed_failure || user_closed_failed_attempt {
                Some(job.current_step_id.as_deref().unwrap_or("queue_terminal_stage_unavailable"))
            } else { None };
            let summary = if user_closed_failed_attempt { "失败任务的本期已由用户关闭，失败执行历史仍保留；这不表示执行曾成功取消，也不表示此前提交的结果已撤销。" }
                else if confirmed_success { "整理已完成，提交结果以原回执为准；此处水位是当前来源摄取观察，不代替任务提交证据。" }
                else if confirmed_failure { "整理失败，请按具体阶段和错误查询系统日志后决定是否重试；失败不表示此前没有副作用。" }
                else { "整理任务已取消，未提交的整理结果已撤回，不再发布；已有提交仍保留。取消不证明先前外部调用已经物理退出，未决恢复证据继续保留。" };
            Some(if committed_task_tail {
                let summary = if job.state == JobState::Cancelled {
                    if run.task_kind == FormalTaskKind::DailyCognitionAndTemporaryKnowledge {
                        "本次任务的反思后续已取消；认知已整理并保存，原提交、水位和回执仍保留。取消不证明先前外部调用已经物理退出，未决恢复证据继续保留。"
                    } else {
                        "本次整理结果已保存，后续收尾已取消；原提交、水位和回执仍保留。取消不撤销已经提交的结果，未决恢复证据继续保留。"
                    }
                } else {
                    "本次任务的反思后续失败；认知已整理并保存，原提交、水位和回执仍保留。可按原任务回执核对后续错误，不重新整理认知。"
                };
                crate::xingshi_task_boundary::task_boundary_committed_task_tail(
                    &run, actor, workspace, receipt.as_ref().ok_or(RunProof("xingshi.notice_boundary_receipt_missing"))?,
                    &job, summary, &watermark,
                ).map_err(RunProof)?
            } else if user_closed_failed_attempt {
                crate::xingshi_task_boundary::task_boundary_user_closed_failed_attempt(
                    &run, actor, workspace, job.revision, summary,
                    stage.ok_or(RunProof("xingshi.notice_boundary_error_missing"))?,
                    error_code.ok_or(RunProof("xingshi.notice_boundary_error_missing"))?, &watermark,
                ).map_err(RunProof)?
            } else {
                crate::xingshi_task_boundary::task_boundary_end(
                    &run, actor, workspace, receipt.as_ref(),
                    (!confirmed_success).then_some(job.revision), summary, stage, error_code, &watermark,
                ).map_err(RunProof)?
            })
        } else { None };
        crate::xingshi_task_boundary::enqueue_task_boundaries(outbox, start, end).map_err(SharedStorage)
    }

    pub(crate) fn maintain_terminal_notices(&self, app: &AppHandle) {
        let Ok(outbox) = self.notice_outbox.as_ref() else {
            return;
        };
        let Some((actor, workspace)) = app
            .state::<DesktopIdentityState>()
            .authenticated_component_context()
            .ok()
            .flatten()
        else {
            return;
        };
        if let Err(code) = self.maintain_task_boundaries(app, &actor, &workspace) {
            outbox.record_error(None, code);
        }
        let notice = match outbox.due(&actor, &workspace) {
            Ok(Some(notice)) => notice,
            Ok(None) => return,
            Err(code) => {
                outbox.record_error(None, code);
                return;
            }
        };
        let result = ipc::fresh_trace()
            .and_then(|trace| {
                app.state::<DesktopBeichenState>().notify_xingshi_terminal(
                    &DesktopXingshiFormalHostGateway { app: app.clone() },
                    &trace,
                    &notice,
                    &AtomicBool::new(false),
                )
            })
            .and_then(|run_id| outbox.acknowledge(&notice, &run_id));
        if let Err(code) = result {
            outbox.record_error(Some(&notice.notice_id), code);
        }
    }

    fn enqueue_terminal_notice(&self, notice: crate::xingshi_notice::XingshiNotice) {
        match self.notice_outbox.as_ref() {
            Ok(outbox) => {
                let result = if notice.kind == "repair_completed" {
                    outbox.complete_repair(notice)
                } else {
                    outbox.enqueue(notice)
                };
                if let Err(code) = result {
                    outbox.record_error(None, code);
                }
            }
            Err(code) => eprintln!("YICHEN-XINGSHI-NOTICE-UNAVAILABLE:{code}"),
        }
    }

    #[cfg(test)]
    pub fn new(root: PathBuf) -> Result<Self, &'static str> {
        Self::new_with_offline_recovery_gate(root, false)
    }

    pub fn new_with_offline_recovery_gate(
        root: PathBuf,
        offline_recovery_active: bool,
    ) -> Result<Self, &'static str> {
        Ok(Self {
            notice_outbox: crate::xingshi_notice::XingshiNoticeOutbox::open(&root.join("notices")),
            incomplete_run_cursor: Mutex::new(None),
            boundary_followup_cursor: Mutex::new(None),
            artifact_store: FormalHostArtifactStore::new(root)?,
            inner: Mutex::new(FormalRuntimeInner {
                active: None,
                health: FormalHealthState::default(),
                last_history_maintenance: None,
            }),
            supervisor_signal: Arc::new((Mutex::new(0), Condvar::new())),
            supervisor_shutdown: AtomicBool::new(false),
            supervisor_stop_active_on_exit: AtomicBool::new(false),
            supervisor: Mutex::new(None),
            supervisor_generation: AtomicU64::new(0),
            supervisor_stage: Mutex::new(None),
            self_identity_sync_diagnostics: Mutex::new(PeriodicSchedulerObserver::new()),
            hot_reload_generation: AtomicU64::new(1),
            offline_recovery_active: Arc::new(AtomicBool::new(offline_recovery_active)),
            online_operations: Arc::new(XingshiOnlineOperationTracker::new()),
            identity_transition_active: Mutex::new(IdentityTransitionOwnership::default()),
            identity_transition_owner: Arc::new(()),
            identity_transition_idle: Condvar::new(),
            offline_recovery_transition: Mutex::new(()),
            offline_recovery_generation: AtomicU64::new(0),
            basic_store_recovery_inflight: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn offline_recovery_active(&self) -> bool {
        self.offline_recovery_active.load(Ordering::Acquire)
    }

    pub fn ensure_online(&self) -> Result<(), &'static str> {
        if self.offline_recovery_active() {
            Err("xingshi.offline_recovery_active")
        } else {
            Ok(())
        }
    }

    fn offline_recovery_gate(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.offline_recovery_active)
    }

    pub(crate) fn online_operation_tracker(&self) -> Arc<XingshiOnlineOperationTracker> {
        Arc::clone(&self.online_operations)
    }

    pub(crate) fn begin_online_operation(
        &self,
    ) -> Result<XingshiOnlineOperationGuard, &'static str> {
        self.online_operations
            .begin(self.offline_recovery_active.as_ref())
    }

    pub(crate) fn begin_identity_transition(
        &self,
        app: &AppHandle,
        timeout: Duration,
    ) -> Result<XingshiIdentityTransitionToken, &'static str> {
        let serial = self.acquire_identity_transition()?;
        let result = (|| {
            let _transition = self
                .offline_recovery_transition
                .lock()
                .map_err(|_| "xingshi.formal_state_unavailable")?;
            if self.offline_recovery_active() {
                return self
                    .offline_recovery_generation
                    .compare_exchange(
                        0,
                        STARTUP_IDENTITY_TRANSITION_GENERATION,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .map(|_| IdentityTransitionRecovery::StartupFence)
                    .map_err(|_| "xingshi.offline_recovery_active");
            }
            self.enter_offline_recovery_locked(app, timeout, true)
                .map(IdentityTransitionRecovery::Online)
        })();
        if result.is_err() {
            let _ = self.release_identity_transition(serial);
        }
        result.map(|recovery| XingshiIdentityTransitionToken {
            owner: Arc::clone(&self.identity_transition_owner),
            serial,
            recovery,
        })
    }

    pub(crate) fn finish_identity_transition(
        &self,
        app: &AppHandle,
        token: XingshiIdentityTransitionToken,
    ) -> Result<(), &'static str> {
        self.finish_owned_identity_transition(token, |recovery| match recovery {
            IdentityTransitionRecovery::StartupFence => self.finish_startup_identity_transition(),
            IdentityTransitionRecovery::Online(token) => self
                .exit_offline_recovery_with_restart(token, false, || {
                    self.start_supervisor(app.clone())
                }),
        })
    }

    fn finish_startup_identity_transition(&self) -> Result<(), &'static str> {
        let _transition = self
            .offline_recovery_transition
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?;
        self.offline_recovery_generation
            .compare_exchange(
                STARTUP_IDENTITY_TRANSITION_GENERATION,
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .map(|_| self.wake())
            .map_err(|_| "xingshi.offline_recovery_token_invalid")
    }

    fn finish_owned_identity_transition(
        &self,
        token: XingshiIdentityTransitionToken,
        finish: impl FnOnce(IdentityTransitionRecovery) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        if !Arc::ptr_eq(&self.identity_transition_owner, &token.owner)
            || self
                .identity_transition_active
                .lock()
                .map_err(|_| "xingshi.formal_state_unavailable")?
                .active
                != Some(token.serial)
        {
            return Err("xingshi.identity_transition_token_invalid");
        }
        let result = finish(token.recovery);
        let released = self.release_identity_transition(token.serial);
        match result {
            Err(error) => Err(error),
            Ok(()) => released,
        }
    }

    fn acquire_identity_transition(&self) -> Result<u64, &'static str> {
        let mut active = self
            .identity_transition_active
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?;
        while active.active.is_some() {
            active = self
                .identity_transition_idle
                .wait(active)
                .map_err(|_| "xingshi.formal_state_unavailable")?;
        }
        let serial = active
            .serial
            .checked_add(1)
            .ok_or("xingshi.identity_transition_exhausted")?;
        active.serial = serial;
        active.active = Some(serial);
        Ok(serial)
    }

    fn release_identity_transition(&self, serial: u64) -> Result<(), &'static str> {
        let mut active = self
            .identity_transition_active
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?;
        if active.active != Some(serial) {
            return Err("xingshi.identity_transition_token_invalid");
        }
        active.active = None;
        self.identity_transition_idle.notify_all();
        Ok(())
    }

    pub fn health(&self, now_unix_ms: u64) -> Result<XingshiFormalHealth, &'static str> {
        let liveness = {
            let slot = self
                .supervisor
                .lock()
                .map_err(|_| "xingshi.formal_state_unavailable")?;
            let last_heartbeat = self
                .inner
                .lock()
                .map_err(|_| "xingshi.formal_state_unavailable")?
                .health
                .supervisor_heartbeat_unix_ms;
            classify_supervisor_liveness(&slot, last_heartbeat, now_unix_ms)
        };
        let inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?;
        Ok(formal_health_snapshot(&inner.health, liveness))
    }

    pub(crate) fn read_diagnostic_health(
        &self,
        person_id: &str,
        workspace_id: &str,
        now_unix_ms: u64,
    ) -> Result<XingshiFormalHealth, &'static str> {
        // Observe only the already-bound runtime. A diagnostic must not start a
        // supervisor, wait for a transition, or expose a previous owner's health.
        let transition = self
            .identity_transition_active
            .try_lock()
            .map_err(|_| "xingshi.formal.diagnostics_busy")?;
        if transition.active.is_some() {
            return Err("xingshi.formal.identity_transition_active");
        }
        let _recovery = self
            .offline_recovery_transition
            .try_lock()
            .map_err(|_| "xingshi.formal.diagnostics_busy")?;
        if self.offline_recovery_active() {
            return Err("xingshi.offline_recovery_active");
        }
        if self.supervisor_shutdown.load(Ordering::Acquire) {
            return Err("xingshi.formal.diagnostics_stopping");
        }
        let inner = self
            .inner
            .try_lock()
            .map_err(|_| "xingshi.formal.diagnostics_busy")?;
        if !inner.active.as_ref().is_some_and(|active| {
            active.person_id == person_id
                && active.workspace_id == workspace_id
                && !active.stop.load(Ordering::Acquire)
                && active.generation == self.hot_reload_generation.load(Ordering::Acquire)
        }) {
            return Err("xingshi.formal.diagnostics_not_bound");
        }
        let supervisor = self
            .supervisor
            .try_lock()
            .map_err(|_| "xingshi.formal.diagnostics_busy")?;
        let liveness = classify_supervisor_liveness(
            &supervisor,
            inner.health.supervisor_heartbeat_unix_ms,
            now_unix_ms,
        );
        Ok(formal_health_snapshot(&inner.health, liveness))
    }

    fn active_binding_for(
        &self,
        person_id: &str,
        workspace_id: &str,
    ) -> Result<FormalBindingSnapshot, &'static str> {
        if self.offline_recovery_active() {
            return Err("xingshi.offline_recovery_active");
        }
        let inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?;
        inner
            .active
            .as_ref()
            .filter(|active| {
                active.person_id == person_id
                    && active.workspace_id == workspace_id
                    && !active.stop.load(Ordering::Acquire)
            })
            .map(|active| active.binding.clone())
            .ok_or("xingshi.formal.gateway_unavailable")
    }

    pub fn wake(&self) {
        self.hot_reload_generation.fetch_add(1, Ordering::AcqRel);
        let (lock, wake) = &*self.supervisor_signal;
        if let Ok(mut generation) = lock.lock() {
            *generation = generation.wrapping_add(1);
            wake.notify_all();
        }
    }
    fn ensure_supervisor_generation(&self, generation: u64) -> Result<(), &'static str> {
        if self.supervisor_generation.load(Ordering::Acquire) == generation {
            Ok(())
        } else {
            Err("xingshi.formal_supervisor_superseded")
        }
    }

    fn ensure_supervisor_pass_current(&self, generation: u64) -> Result<(), &'static str> {
        self.ensure_supervisor_generation(generation)?;
        if self.supervisor_shutdown.load(Ordering::Acquire) {
            return Err("xingshi.formal_supervisor_stopped");
        }
        if self.offline_recovery_active() {
            return Err("xingshi.offline_recovery_active");
        }
        Ok(())
    }

    fn take_supervisor_exit_active_stop(&self, generation: u64) -> bool {
        self.ensure_supervisor_generation(generation).is_ok()
            && self.supervisor_stop_active_on_exit.swap(false, Ordering::AcqRel)
    }

    fn mark_supervisor_stage(&self, stage: &'static str) {
        *self
            .supervisor_stage
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(stage);
    }

    fn supervisor_stage(&self) -> Option<&'static str> {
        *self
            .supervisor_stage
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn clear_supervisor_stage(&self) {
        *self
            .supervisor_stage
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = None;
    }

    pub fn start_supervisor(&self, app: AppHandle) -> Result<(), &'static str> {
        self.start_supervisor_with_runner(app, |app, signal, generation| {
            run_formal_supervisor(app, signal, generation);
        })
    }

    fn start_supervisor_with_runner<R, F>(
        &self,
        app: AppHandle<R>,
        runner: F,
    ) -> Result<(), &'static str>
    where
        R: Runtime,
        F: FnOnce(&AppHandle<R>, &Arc<(Mutex<u64>, Condvar)>, u64) + Send + 'static,
    {
        if self.offline_recovery_active() {
            return Err("xingshi.offline_recovery_active");
        }
        let mut slot = self
            .supervisor
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?;
        let now = ipc::unix_time_ms().unwrap_or(1);
        let last_heartbeat = self
            .inner
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?
            .health
            .supervisor_heartbeat_unix_ms;
        match classify_supervisor_liveness(&slot, last_heartbeat, now) {
            SupervisorLiveness::Finished => {
                if let Some(handle) = slot.take() {
                    let _ = handle.join();
                }
            }
            SupervisorLiveness::Fresh | SupervisorLiveness::Starting => return Ok(()),
            SupervisorLiveness::Stale => {
                if let Ok(mut inner) = self.inner.lock() {
                    inner.health.scheduler_alive = false;
                    inner.health.last_error_code =
                        Some("xingshi.formal_supervisor_heartbeat_stale".to_owned());
                    inner.health.blocked_reason =
                        Some("xingshi.formal_supervisor_heartbeat_stale".to_owned());
                }
                // Rust cannot safely kill a thread blocked inside an external
                // side effect. Fence it for shutdown and retain the join
                // handle; a later start may replace it only after it exits.
                self.supervisor_stop_active_on_exit.store(true, Ordering::Release);
                self.supervisor_shutdown.store(true, Ordering::Release);
                self.wake();
                return Ok(());
            }
            SupervisorLiveness::Missing => {}
        }
        if slot.is_some() {
            return Ok(());
        }
        self.supervisor_shutdown.store(false, Ordering::Release);
        self.supervisor_stop_active_on_exit.store(false, Ordering::Release);
        let supervisor_generation = self
            .supervisor_generation
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1);
        let signal = Arc::clone(&self.supervisor_signal);
        let supervisor_app = app.clone();
        let handle = thread::Builder::new()
            .name("yichen-xingshi-formal-supervisor".to_owned())
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    runner(&supervisor_app, &signal, supervisor_generation);
                }));
                let state = supervisor_app.state::<DesktopXingshiFormalState>();
                let termination = match outcome {
                    Ok(()) => None,
                    Err(payload) => Some(formal_supervisor_panic_diagnostic(
                        state.supervisor_stage(),
                        payload.as_ref(),
                    )),
                };
                // Stale self-stop has no external worker-stop owner. Ordinary
                // transitions instead stop the worker after joining us.
                if state.take_supervisor_exit_active_stop(supervisor_generation) {
                    state.stop_active();
                }
                if state
                    .ensure_supervisor_generation(supervisor_generation)
                    .is_ok()
                    && let Ok(mut inner) = state.inner.lock()
                {
                    inner.health.scheduler_alive = false;
                    if !state.supervisor_shutdown.load(Ordering::Acquire) {
                        let (error, blocked_reason) = if let Some(diagnostic) = termination {
                            diagnostic
                        } else {
                            let error = "xingshi.formal_supervisor_exited".to_owned();
                            (error.clone(), error)
                        };
                        inner.health.last_error_code = Some(error);
                        inner.health.blocked_reason = Some(blocked_reason);
                    }
                }
                state.clear_supervisor_stage();
            })
            .map_err(|_| "xingshi.formal_supervisor_unavailable")?;
        if let Ok(mut inner) = self.inner.lock() {
            inner.health.scheduler_alive = false;
            inner.health.supervisor_heartbeat_unix_ms = None;
        }
        *slot = Some(handle);
        Ok(())
    }

    fn stop_active_with_timeout(&self, timeout: Duration) -> bool {
        let active = self
            .inner
            .lock()
            .ok()
            .and_then(|mut inner| inner.active.take());
        let mut retained_active = None;
        if let Some(mut active) = active {
            active.debug_sink.deactivate();
            active.stop.store(true, Ordering::Release);
            if !active.worker.shutdown_timeout(timeout) {
                retained_active = Some(active);
            }
        }
        let shutdown_timed_out = retained_active.is_some();
        if let Ok(mut inner) = self.inner.lock() {
            if inner.active.is_none() {
                inner.active = retained_active;
            }
            inner.health.runtime_ready = false;
            inner.health.ready_node_ids.clear();
            inner.health.worker_alive = shutdown_timed_out;
            inner.health.scheduler_alive = false;
            inner.health.postgres_ready = false;
            inner.health.beichen_analysis_ready = false;
            inner.health.current_run_id = None;
            inner.health.current_job_id = None;
            if shutdown_timed_out {
                inner.health.last_error_code =
                    Some("xingshi.formal_worker_shutdown_timed_out".to_owned());
                inner.health.blocked_reason =
                    Some("xingshi.formal_worker_shutdown_timed_out".to_owned());
            } else {
                inner.health.blocked_reason = Some("xingshi.formal_runtime_stopped".to_owned());
            }
        }
        !shutdown_timed_out
    }

    pub fn stop_active(&self) -> bool {
        self.stop_active_with_timeout(Duration::from_secs(5))
    }

    fn stop_supervisor_with_timeout(&self, timeout: Duration) -> bool {
        self.supervisor_shutdown.store(true, Ordering::Release);
        self.wake();
        let started = Instant::now();
        loop {
            let finished = self
                .supervisor
                .lock()
                .ok()
                .and_then(|slot| slot.as_ref().map(JoinHandle::is_finished))
                .unwrap_or(true);
            if finished {
                if let Ok(mut slot) = self.supervisor.lock()
                    && let Some(handle) = slot.take()
                {
                    let _ = handle.join();
                }
                return true;
            }
            if started.elapsed() >= timeout {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn enter_offline_recovery(
        &self,
        app: &AppHandle,
        timeout: Duration,
    ) -> Result<XingshiOfflineRecoveryToken, &'static str> {
        self.enter_offline_recovery_with_policy(app, timeout, true, None)
    }

    fn enter_offline_recovery_with_policy(
        &self,
        app: &AppHandle,
        timeout: Duration,
        restart_on_failure: bool,
        expected_owner: Option<&BasicStoreRecoveryOwner>,
    ) -> Result<XingshiOfflineRecoveryToken, &'static str> {
        let _transition = self
            .offline_recovery_transition
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?;
        if let Some(owner) = expected_owner {
            ensure_basic_store_recovery_owner(app, owner)?;
        }
        self.enter_offline_recovery_locked(app, timeout, restart_on_failure)
    }

    fn enter_offline_recovery_locked(
        &self,
        app: &AppHandle,
        timeout: Duration,
        restart_on_failure: bool,
    ) -> Result<XingshiOfflineRecoveryToken, &'static str> {
        if self
            .offline_recovery_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err("xingshi.offline_recovery_active");
        }
        let generation = self
            .offline_recovery_generation
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1);
        let started = Instant::now();
        let beichen = app.state::<DesktopBeichenState>();
        beichen.detach_xingshi_cognition_reader();
        // Keep the stateless gateway for owner-scoped diagnosis. Its online
        // operations remain fenced; unlike the reader, it holds no stale store.
        self.supervisor_shutdown.store(true, Ordering::Release);
        self.wake();
        let remaining = timeout.saturating_sub(started.elapsed());
        if !self.stop_supervisor_with_timeout(remaining) {
            self.abort_offline_recovery_attempt(app, generation, restart_on_failure)?;
            return Err("xingshi.formal_supervisor_shutdown_timed_out");
        }
        let remaining = timeout.saturating_sub(started.elapsed());
        if !self.stop_active_with_timeout(remaining) {
            self.abort_offline_recovery_attempt(app, generation, restart_on_failure)?;
            return Err("xingshi.formal_worker_shutdown_timed_out");
        }
        let remaining = timeout.saturating_sub(started.elapsed());
        if let Err(error) = self.online_operations.wait_idle(remaining) {
            self.abort_offline_recovery_attempt(app, generation, restart_on_failure)?;
            return Err(error);
        }
        Ok(XingshiOfflineRecoveryToken { generation })
    }

    pub fn adopt_startup_offline_recovery(
        &self,
    ) -> Result<XingshiOfflineRecoveryToken, &'static str> {
        let _transition = self
            .offline_recovery_transition
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?;
        if !self.offline_recovery_active() {
            return Err("xingshi.offline_recovery_not_active");
        }
        self.offline_recovery_generation
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| XingshiOfflineRecoveryToken { generation: 1 })
            .map_err(|observed| {
                if observed == STARTUP_IDENTITY_TRANSITION_GENERATION {
                    "xingshi.startup_identity_transition_active"
                } else {
                    "xingshi.offline_recovery_already_adopted"
                }
            })
    }

    fn abort_offline_recovery_attempt(
        &self,
        app: &AppHandle,
        generation: u64,
        restart_on_failure: bool,
    ) -> Result<(), &'static str> {
        self.abort_offline_recovery_with_restart(generation, restart_on_failure, || {
            self.start_supervisor(app.clone())
        })
    }

    fn abort_offline_recovery_with_restart(
        &self,
        generation: u64,
        restart_on_failure: bool,
        restart: impl FnOnce() -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        if self.offline_recovery_generation.load(Ordering::Acquire) == generation {
            self.supervisor_shutdown
                .store(!restart_on_failure, Ordering::Release);
            self.offline_recovery_active.store(false, Ordering::Release);
            self.wake();
            if !restart_on_failure && let Ok(mut inner) = self.inner.lock() {
                inner.health.scheduler_alive = false;
                inner.health.worker_alive = false;
                inner.health.runtime_ready = false;
                inner.health.blocked_reason =
                    Some("xingshi.formal.basic_store.offline_entry_failed".to_owned());
            }
            if restart_on_failure && restart().is_err() {
                return Err("xingshi.formal_supervisor_restart_failed");
            }
        }
        Ok(())
    }

    pub fn exit_offline_recovery_and_restart(
        &self,
        app: &AppHandle,
        token: XingshiOfflineRecoveryToken,
    ) -> Result<(), &'static str> {
        self.exit_offline_recovery_with_restart(token, true, || self.start_supervisor(app.clone()))
    }

    fn exit_failed_basic_store_recovery(
        &self,
        token: XingshiOfflineRecoveryToken,
        error: &'static str,
    ) -> Result<(), &'static str> {
        // Release admission for diagnosis and a later explicit repair, but do
        // not restart a worker against an incompletely settled task queue.
        self.exit_offline_recovery_with_restart(token, false, || Ok(()))?;
        if let Ok(mut inner) = self.inner.lock() {
            inner.health.scheduler_alive = false;
            inner.health.worker_alive = false;
            inner.health.runtime_ready = false;
            inner.health.last_error_code = Some(error.to_owned());
            inner.health.blocked_reason = Some(error.to_owned());
        }
        Ok(())
    }

    fn exit_offline_recovery_with_restart<F>(
        &self,
        token: XingshiOfflineRecoveryToken,
        restart_failure_is_fatal: bool,
        restart_supervisor: F,
    ) -> Result<(), &'static str>
    where
        F: FnOnce() -> Result<(), &'static str>,
    {
        let _transition = self
            .offline_recovery_transition
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?;
        if !self.offline_recovery_active()
            || self.offline_recovery_generation.load(Ordering::Acquire) != token.generation
        {
            return Err("xingshi.offline_recovery_token_invalid");
        }
        self.supervisor_shutdown.store(false, Ordering::Release);
        self.offline_recovery_active.store(false, Ordering::Release);
        self.wake();
        if let Err(error) = restart_supervisor() {
            if let Ok(mut inner) = self.inner.lock() {
                inner.health.scheduler_alive = false;
                inner.health.last_error_code = Some(error.to_owned());
                inner.health.blocked_reason = Some(error.to_owned());
            }
            if restart_failure_is_fatal {
                return Err(error);
            }
        }
        Ok(())
    }

    pub fn shutdown_timeout(&self, timeout: Duration) -> bool {
        let started = Instant::now();
        let supervisor_stopped = self.stop_supervisor_with_timeout(timeout);
        let remaining = timeout.saturating_sub(started.elapsed());
        self.stop_active_with_timeout(remaining) && supervisor_stopped
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_timeout(Duration::from_secs(5));
    }
}

struct DesktopXingshiFormalHostGateway {
    app: AppHandle,
}

pub(crate) fn install_gateway(app: &AppHandle) -> Result<(), &'static str> {
    // The adapter holds no owner/store snapshot. Every operation checks its
    // current scope; only the cognition reader follows supervisor readiness.
    app.state::<DesktopBeichenState>()
        .attach_xingshi_formal_gateway(Arc::new(DesktopXingshiFormalHostGateway {
            app: app.clone(),
        }))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct XingshiRowRestoreSelection {
    backup_id: String,
    table_name: String,
    target_key: Value,
}

impl XingshiFormalHostGateway for DesktopXingshiFormalHostGateway {
    fn local_scope_epoch(&self, actor_id:&str,workspace_id:&str)->Result<String,&'static str>{
        let scope=crate::xingshi_backup_reader::local_scope(&self.app)?;
        if scope.native.owner_person_id!=actor_id || scope.native.personal_workspace_id!=workspace_id{return Err("xingshi.repair.scope_mismatch");}
        Ok(scope.epoch)
    }

    fn backup_reference(&self,actor_id:&str,workspace_id:&str,payload:Value)->Result<Value,&'static str>{
        self.app.state::<crate::xingshi_backup_reader::DesktopBackupReaderState>().dispatch(&self.app,actor_id,workspace_id,payload)
    }

    fn repair_owner(&self,actor_id:&str,workspace_id:&str,payload:Value)->Result<Value,&'static str>{
        self.app.state::<crate::xingshi_repair::DesktopRepairState>().dispatch(&self.app,actor_id,workspace_id,payload)
    }

    fn repair_host_request(&self,binding:&crate::beichen::NativeRepairHostBinding,request:&yichen_contracts::SidecarHostRequest)->Result<Value,&'static str>{
        let beichen=self.app.state::<DesktopBeichenState>();
        beichen.validate_repair_host_binding(binding)?;
        let scope=crate::xingshi_backup_reader::local_scope(&self.app)?;
        if scope.epoch!=binding.native_epoch || scope.native.owner_person_id!=binding.owner_id
            || scope.native.personal_workspace_id!=binding.workspace_id || request.parent_request_id!=binding.operation_id {
            return Err("xingshi.repair.scope_changed");
        }
        let result=match request.operation.as_str(){
            "xingshi.backup.reference"=>self.backup_reference(&binding.owner_id,&binding.workspace_id,request.payload.clone()),
            "xingshi.repair.owner"=>self.repair_owner(&binding.owner_id,&binding.workspace_id,request.payload.clone()),
            _=>Err("xingshi.repair.operation_denied"),
        }?;
        self.app.state::<DesktopIdentityState>().check_interconnect_scope(&scope)?;
        beichen.validate_repair_host_binding(binding)?;
        Ok(result)
    }

    fn recovery_workspace_scope(&self, actor_id: &str) -> Result<String, &'static str> {
        if !self
            .app
            .state::<DesktopModeState>()
            .personal_beichen_available()?
        {
            return Err("beichen.personal_mode_required");
        }
        let identity = self.app.state::<DesktopIdentityState>();
        let person_id = identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?;
        if person_id != actor_id {
            return Err("xingshi.formal.gateway_scope_mismatch");
        }
        identity
            .authenticated_workspace_id()?
            .ok_or("identity.authentication_required")
    }

    fn run_once(
        &self,
        invocation_id: &str,
        actor_id: &str,
        workspace_id: &str,
        payload: Value,
    ) -> Result<Value, &'static str> {
        if payload.get("action").and_then(Value::as_str) == Some("status") {
            return formal_organizer_status_from_host_gateway(
                &self.app,
                actor_id,
                workspace_id,
                payload,
            );
        }
        let request = serde_json::from_value::<XingshiFormalRunOnceRequest>(payload)
            .map_err(|_| "xingshi.formal.invalid_request")?;
        request.validate()?;
        serde_json::to_value(run_formal_once_from_host_gateway(
            &self.app,
            invocation_id,
            actor_id,
            workspace_id,
            request,
        )?)
        .map_err(|_| "xingshi.formal.gateway_unavailable")
    }

    fn prepare_task_bound_cognition(
        &self,
        _invocation_id: &str,
        actor_id: &str,
        personal_workspace_id: &str,
        payload: Value,
    ) -> Result<Value, &'static str> {
        if self.recovery_workspace_scope(actor_id)? != personal_workspace_id {
            return Err("xingshi.formal.task_bound_cognition_scope_mismatch");
        }
        let database_workspace_id =
            crate::authenticated_workspace_database_key_for_person(&self.app, actor_id)?;
        let request = serde_json::from_value::<TaskBoundCognitionPrepareRequest>(payload)
            .map_err(|_| "xingshi.formal.task_bound_cognition_invalid_request")?;
        let postgres = self.app.state::<DesktopPostgresState>();
        let result = postgres
            .xingshi_cognition_query()?
            .prepare_task_bound_cognition_workspace(
                &database_workspace_id,
                &request,
                postgres.xingshi_semantic_search()?.as_ref(),
                ipc::unix_time_ms()?,
            )
            .map_err(|error| {
                if error.diagnostic_code() == "xingshi.formal.task_bound_cognition_query_too_broad"
                {
                    return "xingshi.formal.task_bound_cognition_query_too_broad";
                }
                match error.kind() {
                    XingshiFormalErrorKind::InvalidRequest => {
                        "xingshi.formal.task_bound_cognition_invalid_request"
                    }
                    XingshiFormalErrorKind::NotFound
                    | XingshiFormalErrorKind::InvalidTransition
                    | XingshiFormalErrorKind::Conflict => {
                        "xingshi.formal.task_bound_cognition_binding_mismatch"
                    }
                    XingshiFormalErrorKind::CognitionQueryUnavailable => {
                        "xingshi.formal.task_bound_cognition_query_unavailable"
                    }
                    _ => "xingshi.formal.task_bound_cognition_unavailable",
                }
            })?;
        serde_json::to_value(result).map_err(|_| "xingshi.formal.task_bound_cognition_unavailable")
    }

    fn record_organizer_activity(
        &self,
        invocation_id: &str,
        actor_id: &str,
        workspace_id: &str,
        payload: Value,
    ) -> Result<Value, &'static str> {
        let request = serde_json::from_value::<XingshiOrganizerActivityHostRequest>(payload)
            .map_err(|_| "xingshi.organizer_activity_invalid_request")?;
        record_organizer_activity_from_host_gateway(
            &self.app,
            invocation_id,
            actor_id,
            workspace_id,
            request,
        )
    }

    fn restore_backup_row(
        &self,
        actor_id: &str,
        workspace_id: &str,
        payload: Value,
    ) -> Result<Value, &'static str> {
        let selection = parse_row_restore_request(payload)?;
        serde_json::to_value(restore_backup_row_from_host_gateway(
            &self.app,
            actor_id,
            workspace_id,
            selection,
        )?)
        .map_err(|_| "xingshi.formal.row_restore_failed")
    }

    fn probe_basic_store(
        &self,
        invocation_id: &str,
        actor_id: &str,
        workspace_id: &str,
        payload: Value,
    ) -> Result<Value, &'static str> {
        ensure_basic_store_host_scope(&self.app, actor_id, workspace_id)?;
        let request = serde_json::from_value::<XingshiFormalEmptyRequest>(payload)
            .map_err(|_| "xingshi.formal.basic_store.invalid_request")?;
        let envelope = CommandEnvelope::new(
            ipc::fresh_trace()?,
            invocation_id,
            "xingshi.formal.basic_store.probe",
            request,
        )
        .map_err(|_| "xingshi.formal.basic_store.invalid_request")?;
        let response = xingshi_formal_basic_store_probe(
            self.app.clone(),
            self.app.state::<DesktopIdentityState>(),
            self.app.state::<DesktopXingshiFormalState>(),
            envelope,
        )?;
        basic_store_gateway_response(response)
    }

    fn recover_basic_store(
        &self,
        invocation_id: &str,
        actor_id: &str,
        workspace_id: &str,
        payload: Value,
    ) -> Result<Value, &'static str> {
        ensure_basic_store_host_scope(&self.app, actor_id, workspace_id)?;
        // Establish the durable notification owner before any asynchronous effect.
        self.app
            .state::<DesktopXingshiFormalState>()
            .notice_outbox
            .as_ref()
            .map_err(|code| *code)?;
        let request = serde_json::from_value::<XingshiBasicStoreRecoverRequest>(payload)
            .map_err(|_| "xingshi.formal.basic_store.invalid_request")?;
        if !request.effect_confirmed {
            return Err("xingshi.formal.basic_store.effect_confirmation_required");
        }
        let owner = basic_store_recovery_owner(&self.app)?;
        if owner.person_id != actor_id || owner.personal_workspace_id != workspace_id {
            return Err("xingshi.formal.basic_store.owner_changed");
        }
        let trace = ipc::fresh_trace()?;
        let envelope = CommandEnvelope::new(
            trace,
            invocation_id,
            "xingshi.formal.basic_store.recover",
            request,
        )
        .map_err(|_| "xingshi.formal.basic_store.invalid_request")?;
        let guard = BasicStoreRecoveryGuard::claim(
            &self
                .app
                .state::<DesktopXingshiFormalState>()
                .basic_store_recovery_inflight,
        )?;
        let app = self.app.clone();
        let actor_id = actor_id.to_owned();
        let workspace_id = workspace_id.to_owned();
        let task_id = format!("xingshi-basic-store-recovery-{invocation_id}");
        let worker_task_id = task_id.clone();
        let recorded_at = ipc::unix_time_ms()?;
        let mut interrupted_notice = crate::xingshi_notice::XingshiNotice::new(
            "repair_completed",
            task_id.clone(),
            actor_id.clone(),
            workspace_id.clone(),
            recorded_at,
            json!({
                "schema_version": 1, "evidence_kind": "xingshi_basic_store_async_recovery",
                "task_id": task_id, "actor_id": actor_id, "workspace_id": workspace_id,
                "activation_id": null, "task_settlement": null, "state": "failed", "result": null,
                "error_code": "xingshi.formal.basic_store.recovery_interrupted_before_effects",
                "effect_state": "not_started", "recorded_at_unix_ms": recorded_at,
            }),
        )?;
        self.app
            .state::<DesktopXingshiFormalState>()
            .notice_outbox
            .as_ref()
            .map_err(|code| *code)?
            .reserve_repair(interrupted_notice.clone())?;
        let notification_notice_id = interrupted_notice.notice_id.clone();
        thread::Builder::new()
            .name("xingshi-basic-store-recovery".to_owned())
            .spawn(move || {
                let _guard = guard;
                let mut attempt = BasicStoreRecoveryAttempt {
                    notification_notice_id: Some(notification_notice_id),
                    owner: Some(owner),
                    ..BasicStoreRecoveryAttempt::default()
                };
                let outcome = ensure_basic_store_host_scope(&app, &actor_id, &workspace_id)
                    .and_then(|()| {
                        recover_basic_store_after_admission(
                            app.clone(),
                            app.state::<DesktopIdentityState>(),
                            app.state::<DesktopXingshiFormalState>(),
                            envelope,
                            &mut attempt,
                        )
                    });
                let (state, result, error_code) = match outcome {
                    Ok(response) => match serde_json::to_value(response) {
                        Ok(result) => ("completed", Some(result), None),
                        Err(_) => (
                            "failed",
                            None,
                            Some("xingshi.formal.basic_store.response_unavailable"),
                        ),
                    },
                    Err(code) => ("failed", None, Some(code)),
                };
                let completed_at = ipc::unix_time_ms();
                let mut evidence = json!({
                    "schema_version": 1,
                    "evidence_kind": "xingshi_basic_store_async_recovery",
                    "task_id": worker_task_id,
                    "activation_id": attempt.activation_id,
                    "task_settlement": attempt.task_settlement,
                    "actor_id": actor_id,
                    "workspace_id": workspace_id,
                    "state": state,
                    "result": result,
                    "error_code": error_code,
                    "effect_state": "observed",
                    "recorded_at_unix_ms": completed_at.unwrap_or(recorded_at),
                });
                if completed_at.is_err() {
                    evidence["evidence_error_code"] = json!("xingshi.notice_clock_unavailable");
                }
                let artifact = app
                    .state::<DesktopXingshiFormalState>()
                    .artifact_store
                    .save_json(&evidence);
                match artifact {
                    Ok((artifact_ref, _)) => {
                        eprintln!("YICHEN-XINGSHI-BASIC-STORE-RECOVERY:{state}:{artifact_ref}");
                        evidence["artifact_ref"] = json!(artifact_ref);
                    }
                    Err(code) => {
                        evidence["evidence_error_code"] = json!(code);
                        eprintln!("YICHEN-XINGSHI-BASIC-STORE-RECOVERY-EVIDENCE-FAILED:{code}");
                    }
                }
                // Persistence and delivery are independent: a failed artifact
                // write must not hide committed task effects from the caller.
                // Release admission before the normal notice lets Beichen
                // independently decide whether a new authorized action is needed.
                drop(_guard);
                match crate::xingshi_notice::XingshiNotice::new(
                    "repair_completed",
                    worker_task_id,
                    actor_id,
                    workspace_id,
                    completed_at.unwrap_or(recorded_at),
                    evidence,
                ) {
                    Ok(notice) => app
                        .state::<DesktopXingshiFormalState>()
                        .enqueue_terminal_notice(notice),
                    Err(code) => {
                        if let Ok(outbox) = app
                            .state::<DesktopXingshiFormalState>()
                            .notice_outbox
                            .as_ref()
                        {
                            outbox.record_error(None, code);
                        }
                    }
                }
            })
            .map_err(|_| {
                interrupted_notice.data["error_code"] =
                    json!("xingshi.formal.basic_store.recovery_dispatch_failed");
                interrupted_notice.data["effect_state"] = json!("not_started");
                self.app
                    .state::<DesktopXingshiFormalState>()
                    .enqueue_terminal_notice(interrupted_notice);
                "xingshi.formal.basic_store.recovery_dispatch_failed"
            })?;
        Ok(json!({
            "accepted": true,
            "task_id": task_id,
            "action_ref": "xingshi.formal.basic_store.recover",
            "effect_confirmed": true,
        }))
    }
}

fn ensure_basic_store_host_scope(
    app: &AppHandle,
    actor_id: &str,
    workspace_id: &str,
) -> Result<(), &'static str> {
    if !app
        .state::<DesktopModeState>()
        .personal_beichen_available()?
    {
        return Err("beichen.personal_mode_required");
    }
    let identity = app.state::<DesktopIdentityState>();
    let authenticated_person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let authenticated_workspace_id = identity
        .authenticated_workspace_id()?
        .ok_or("identity.authentication_required")?;
    if formal_host_scope_matches(
        &authenticated_person_id,
        &authenticated_workspace_id,
        actor_id,
        workspace_id,
    ) {
        Ok(())
    } else {
        Err("xingshi.formal.gateway_scope_mismatch")
    }
}

fn basic_store_gateway_response<T: Serialize>(
    response: CommandResponseEnvelope<T>,
) -> Result<Value, &'static str> {
    match response.outcome {
        CommandOutcome::Succeeded { data } => serde_json::to_value(data)
            .map_err(|_| "xingshi.formal.basic_store.response_unavailable"),
        CommandOutcome::Failed { .. } => Err("xingshi.formal.basic_store.operation_failed"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub(crate) struct XingshiCognitionContextRequest {
    pub query_text: String,
    pub source_adapter: String,
    pub source_instance_id: String,
    pub actor_kind: String,
    pub actor_external_id: String,
    pub session_id: String,
    pub session_scope: String,
    pub fast_map_limit: u32,
    pub relationship_limit: u32,
    pub max_output_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiBusinessQueryRequest {
    pub dataset: String,
    pub query_text: Option<String>,
    #[serde(default)]
    pub organization_id: Option<String>,
    #[serde(default)]
    pub activity_scope: Option<String>,
    pub limit: u32,
    pub offset: u64,
    pub max_output_bytes: u32,
}

/// Browser-facing mutation shape.  It deliberately accepts public modified
/// timestamps, not raw database revisions or a workspace/actor selector.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiBusinessSaveMutation {
    pub dataset: String,
    pub action: String,
    #[serde(default)]
    pub record_id: Option<String>,
    #[serde(default)]
    pub person_id: Option<String>,
    #[serde(default)]
    pub expected_modified_at: Option<String>,
    #[serde(default)]
    pub payload: Option<Value>,
    pub reason: String,
    pub source_refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalBusinessSaveRequest {
    pub mutation_id: String,
    pub password: String,
    pub mutation: XingshiBusinessSaveMutation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalMemoryMaintenanceTargetRequest {
    pub canonical_memory_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalMemoryMaintenanceRequest {
    pub actor_person_id: String,
    pub password: String,
    pub canonical_memory_id: String,
    pub expected_modified_at: String,
    pub action: FormalMemoryMaintenanceAction,
    pub zones: Option<FormalMemoryZones>,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalPromptReadRequest {
    pub section: String,
    pub source: String,
    #[serde(default)]
    pub work_mode_id: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalNotebookReadRequest {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiFormalNotebookSaveRequest {
    pub field_key: String,
    pub content: String,
    #[serde(default)]
    pub reason: Option<String>,
    pub expected_revision: u64,
    pub password: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiBusinessGetRequest {
    pub dataset: String,
    pub record_id: String,
    pub modified_at: String,
    pub byte_offset: u64,
    pub max_output_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiCognitionAuditRequest {
    pub action: String,
    pub cognition_id: Option<String>,
    pub revision_id: Option<String>,
    pub origin_run_id: Option<String>,
    pub commit_id: Option<String>,
    pub audit_reason: String,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    pub byte_offset: Option<u64>,
    pub max_output_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiCognitionContextResult {
    pub fast_map_hits: Vec<yichen_xingshi_runtime::RuntimeFastMapHit>,
    pub relationship_hits: Vec<yichen_xingshi_runtime::RuntimeRelationshipHit>,
    pub output_bytes: u32,
    pub truncated: bool,
}

impl From<RuntimeReadProjection> for XingshiCognitionContextResult {
    fn from(value: RuntimeReadProjection) -> Self {
        Self {
            fast_map_hits: value.fast_map_hits,
            relationship_hits: value.relationship_hits,
            output_bytes: value.output_bytes,
            truncated: value.truncated,
        }
    }
}

impl Drop for DesktopXingshiFormalState {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn validate_formal_command<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn ensure_formal_postgres_workspace(
    postgres: &DesktopPostgresState,
    expected_workspace_id: &str,
) -> Result<(), &'static str> {
    if postgres.active_workspace_database_key()?.as_deref() == Some(expected_workspace_id) {
        Ok(())
    } else {
        Err("resource.manager_session_interrupted")
    }
}

#[tauri::command]
pub(crate) fn xingshi_formal_health(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiFormalEmptyRequest>,
) -> Result<CommandResponseEnvelope<XingshiFormalHealth>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.health")?;
    let person_id = identity.authenticated_person_id()?.ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let health = state.read_diagnostic_health(&person_id, &workspace_id, ipc::unix_time_ms()?)?;
    if identity.authenticated_person_id()? != Some(person_id.clone())
        || crate::authenticated_workspace_database_key_for_person(&app, &person_id)? != workspace_id {
        return Err("identity.session_changed");
    }
    CommandResponseEnvelope::succeeded(
        trace,
        request.command_id,
        health,
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

fn basic_store_connection_replacement_available(diagnostic_code: &str) -> bool {
    matches!(
        diagnostic_code,
        "xingshi.formal.storage_connection_closed"
            | "xingshi.formal.storage_client_lock_poisoned"
            | "xingshi.formal.storage_transport_failed"
            | "xingshi.formal.storage_database_rejected"
            | "xingshi.formal.recovery_cache_close_failed"
    )
}

fn observe_basic_store(
    postgres: &DesktopPostgresState,
    workspace_id: &str,
    now_unix_ms: u64,
) -> Result<XingshiBasicStoreProbeResult, &'static str> {
    observe_basic_store_with_mode(postgres, workspace_id, now_unix_ms, false)
}

fn observe_basic_store_with_mode(
    postgres: &DesktopPostgresState,
    workspace_id: &str,
    now_unix_ms: u64,
    read_only: bool,
) -> Result<XingshiBasicStoreProbeResult, &'static str> {
    if let Some(reason) = postgres.xingshi_formal_quarantine_reason() {
        return Ok(XingshiBasicStoreProbeResult {
            unit_id: "xingshi_basic_store".to_owned(),
            state: XingshiBasicStoreProbeState::Quarantined,
            diagnostic_code: Some(reason.to_owned()),
            quarantine_reason: Some(reason.to_owned()),
            storage_failure_confirmed: true,
            connection_replacement_available: basic_store_connection_replacement_available(reason),
            observed_at_unix_ms: now_unix_ms,
        });
    }
    let observed_store = if read_only {
        postgres.xingshi_formal_if_initialized()
    } else {
        postgres.xingshi_formal()
    };
    let store = match observed_store {
        Ok(store) => store,
        Err(error) => {
            let quarantine_reason = postgres.xingshi_formal_quarantine_reason();
            return Ok(XingshiBasicStoreProbeResult {
                unit_id: "xingshi_basic_store".to_owned(),
                state: if quarantine_reason.is_some() {
                    XingshiBasicStoreProbeState::Quarantined
                } else {
                    XingshiBasicStoreProbeState::NeedsAttention
                },
                diagnostic_code: Some(quarantine_reason.unwrap_or(error).to_owned()),
                quarantine_reason: quarantine_reason.map(str::to_owned),
                storage_failure_confirmed: quarantine_reason.is_some(),
                connection_replacement_available: quarantine_reason
                    .is_some_and(basic_store_connection_replacement_available),
                observed_at_unix_ms: now_unix_ms,
            });
        }
    };
    let verify = |probe_nonce| {
        if read_only {
            store
                .get_settings(workspace_id)
                .map(|settings| settings.is_some())
        } else {
            store
                .verify_owner_connection_roundtrip(workspace_id, probe_nonce)
                .map(|()| true)
        }
    };
    match verify(now_unix_ms) {
        Ok(false) => Ok(unavailable_basic_store_probe(
            "xingshi.formal.basic_store.settings_missing",
            now_unix_ms,
        )),
        Ok(true) => Ok(XingshiBasicStoreProbeResult {
            unit_id: "xingshi_basic_store".to_owned(),
            state: XingshiBasicStoreProbeState::Healthy,
            diagnostic_code: None,
            quarantine_reason: None,
            storage_failure_confirmed: false,
            connection_replacement_available: false,
            observed_at_unix_ms: now_unix_ms,
        }),
        Err(first_error)
            if first_error.kind() == XingshiFormalErrorKind::StorageUnavailable
                && basic_store_connection_replacement_available(first_error.diagnostic_code()) =>
        {
            // A single transport failure is not enough to arm recovery. The
            // same owner probes again before classifying the store as failed.
            match verify(now_unix_ms.saturating_add(1)) {
                Ok(false) => Ok(unavailable_basic_store_probe(
                    "xingshi.formal.basic_store.settings_missing",
                    now_unix_ms,
                )),
                Ok(true) => Ok(XingshiBasicStoreProbeResult {
                    unit_id: "xingshi_basic_store".to_owned(),
                    state: XingshiBasicStoreProbeState::Healthy,
                    diagnostic_code: None,
                    quarantine_reason: None,
                    storage_failure_confirmed: false,
                    connection_replacement_available: false,
                    observed_at_unix_ms: now_unix_ms,
                }),
                Err(second_error)
                    if second_error.kind() == XingshiFormalErrorKind::StorageUnavailable
                        && basic_store_connection_replacement_available(
                            second_error.diagnostic_code(),
                        ) =>
                {
                    let reason = second_error.diagnostic_code();
                    if !read_only {
                        postgres.quarantine_active_xingshi_formal(workspace_id, reason)?;
                    }
                    Ok(XingshiBasicStoreProbeResult {
                        unit_id: "xingshi_basic_store".to_owned(),
                        state: if read_only {
                            XingshiBasicStoreProbeState::NeedsAttention
                        } else {
                            XingshiBasicStoreProbeState::Quarantined
                        },
                        diagnostic_code: Some(reason.to_owned()),
                        quarantine_reason: (!read_only).then(|| reason.to_owned()),
                        storage_failure_confirmed: true,
                        connection_replacement_available: true,
                        observed_at_unix_ms: now_unix_ms,
                    })
                }
                Err(second_error) => Ok(XingshiBasicStoreProbeResult {
                    unit_id: "xingshi_basic_store".to_owned(),
                    state: XingshiBasicStoreProbeState::NeedsAttention,
                    diagnostic_code: Some(second_error.diagnostic_code().to_owned()),
                    quarantine_reason: None,
                    storage_failure_confirmed: false,
                    connection_replacement_available: false,
                    observed_at_unix_ms: now_unix_ms,
                }),
            }
        }
        Err(error) => Ok(XingshiBasicStoreProbeResult {
            unit_id: "xingshi_basic_store".to_owned(),
            state: XingshiBasicStoreProbeState::NeedsAttention,
            diagnostic_code: Some(error.diagnostic_code().to_owned()),
            quarantine_reason: None,
            storage_failure_confirmed: false,
            connection_replacement_available: false,
            observed_at_unix_ms: now_unix_ms,
        }),
    }
}

fn organizer_activity_failure_after_owner_probe(
    probe: &XingshiBasicStoreProbeResult,
) -> &'static str {
    if probe.storage_failure_confirmed
        && matches!(probe.state, XingshiBasicStoreProbeState::Quarantined)
    {
        "xingshi.formal_quarantined"
    } else {
        "xingshi.organizer_activity_record_failed"
    }
}

fn record_organizer_activity_with_owner_probe(
    postgres: &DesktopPostgresState,
    workspace_id: &str,
    actor_id: &str,
    occurred_at_unix_ms: u64,
) -> Result<(), &'static str> {
    let store = postgres.xingshi_formal()?;
    let result = store.record_organizer_user_activity(OrganizerUserActivityRequest {
        workspace_id: workspace_id.to_owned(),
        actor_id: actor_id.to_owned(),
        occurred_at_unix_ms,
    });
    if result.is_ok() {
        return Ok(());
    }

    // A business write error is evidence to probe the owner, not proof that
    // the whole formal store is unavailable. Only the independent two-probe
    // classification may arm cognition failover for this same request.
    let probe = observe_basic_store(postgres, workspace_id, ipc::unix_time_ms()?)?;
    Err(organizer_activity_failure_after_owner_probe(&probe))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CognitionRecoveryDrainEntry {
    sequence: u64,
    information_id: String,
    final_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CognitionRecoveryDrainPage {
    expected_watermark: u64,
    next_after_sequence: u64,
    page_complete: bool,
    entries: Vec<CognitionRecoveryDrainEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CognitionRecoveryCacheActivation {
    activation_id: String,
    replay_resume_after_sequence: u64,
}

#[derive(Clone, Copy)]
struct RecoveryCacheObservation<'a> {
    owner_person_id: &'a str,
    personal_workspace_id: &'a str,
    correlation_id: &'a str,
}

fn observe_recovery_cache(
    beichen: &DesktopBeichenState,
    observe: impl FnOnce(&crate::cognition_chain_diagnostics::CognitionChainDiagnostics, u64),
) {
    let recorder = beichen.cognition_chain_diagnostics_recorder();
    match ipc::unix_time_ms() {
        Ok(observed_at_unix_ms) => observe(recorder, observed_at_unix_ms),
        Err(_) => recorder.record_observation_gap(),
    }
}

struct RecoveryCaptureGuard<'a> {
    beichen: &'a DesktopBeichenState,
    owner_person_id: String,
    personal_workspace_id: String,
    correlation_id: String,
    completed: bool,
}

impl<'a> RecoveryCaptureGuard<'a> {
    fn start(
        beichen: &'a DesktopBeichenState,
        owner_person_id: String,
        personal_workspace_id: String,
        correlation_id: String,
    ) -> Self {
        observe_recovery_cache(beichen, |recorder, observed| {
            recorder.record_recovery_started(
                &owner_person_id,
                &personal_workspace_id,
                &correlation_id,
                observed,
            );
        });
        Self {
            beichen,
            owner_person_id,
            personal_workspace_id,
            correlation_id,
            completed: false,
        }
    }

    fn observation(&self) -> RecoveryCacheObservation<'_> {
        RecoveryCacheObservation {
            owner_person_id: &self.owner_person_id,
            personal_workspace_id: &self.personal_workspace_id,
            correlation_id: &self.correlation_id,
        }
    }

    fn complete(&mut self, confirmed_watermark: u64, owner_receipt_sha256: &str) {
        observe_recovery_cache(self.beichen, |recorder, observed| {
            recorder.record_recovery_finished(RecoveryFinishedObservation {
                owner_person_id: &self.owner_person_id,
                personal_workspace_id: &self.personal_workspace_id,
                correlation_id: &self.correlation_id,
                confirmed_watermark: Some(confirmed_watermark),
                owner_receipt_sha256: Some(owner_receipt_sha256),
                outcome: "recovered",
                error_code: None,
                observed_at_unix_ms: observed,
            });
        });
        self.completed = true;
    }

    fn fail(&mut self, error_code: &'static str) {
        observe_recovery_cache(self.beichen, |recorder, observed| {
            recorder.record_recovery_finished(RecoveryFinishedObservation {
                owner_person_id: &self.owner_person_id,
                personal_workspace_id: &self.personal_workspace_id,
                correlation_id: &self.correlation_id,
                confirmed_watermark: None,
                owner_receipt_sha256: None,
                outcome: "failed",
                error_code: Some(error_code),
                observed_at_unix_ms: observed,
            });
        });
        self.completed = true;
    }
}

impl Drop for RecoveryCaptureGuard<'_> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        observe_recovery_cache(self.beichen, |recorder, observed| {
            recorder.record_recovery_finished(RecoveryFinishedObservation {
                owner_person_id: &self.owner_person_id,
                personal_workspace_id: &self.personal_workspace_id,
                correlation_id: &self.correlation_id,
                confirmed_watermark: None,
                owner_receipt_sha256: None,
                outcome: "failed",
                error_code: Some("xingshi.formal.recovery_observation_failed"),
                observed_at_unix_ms: observed,
            });
        });
    }
}

fn cognition_recovery_cache_activation(
    status: &Value,
) -> Result<Option<CognitionRecoveryCacheActivation>, &'static str> {
    let value = status
        .as_object()
        .ok_or("xingshi.formal.recovery_cache_status_invalid")?;
    if value.get("contract").and_then(Value::as_str) != Some("beichen.cognition-recovery-cache.v1")
    {
        return Err("xingshi.formal.recovery_cache_status_invalid");
    }
    let state = value
        .get("state")
        .and_then(Value::as_str)
        .ok_or("xingshi.formal.recovery_cache_status_invalid")?;
    let active = value
        .get("active")
        .and_then(Value::as_bool)
        .ok_or("xingshi.formal.recovery_cache_status_invalid")?;
    match (state, active) {
        ("inactive", false) => Ok(None),
        ("active" | "draining", true) => {
            let activation_id = value
                .get("activation_id")
                .and_then(Value::as_str)
                .filter(|activation_id| !activation_id.is_empty())
                .ok_or("xingshi.formal.recovery_cache_status_invalid")?;
            let replay_resume_after_sequence = value
                .get("replay_resume_after_sequence")
                .and_then(Value::as_u64)
                .ok_or("xingshi.formal.recovery_cache_status_invalid")?;
            Ok(Some(CognitionRecoveryCacheActivation {
                activation_id: activation_id.to_owned(),
                replay_resume_after_sequence,
            }))
        }
        _ => Err("xingshi.formal.recovery_cache_status_invalid"),
    }
}

pub(crate) fn cognition_recovery_cache_activation_id(
    status: &Value,
) -> Result<Option<String>, &'static str> {
    Ok(cognition_recovery_cache_activation(status)?.map(|activation| activation.activation_id))
}

fn cognition_recovery_drain_page(
    response: &Value,
    activation_id: &str,
    after_sequence: u64,
) -> Result<CognitionRecoveryDrainPage, &'static str> {
    let value = response
        .as_object()
        .ok_or("xingshi.formal.recovery_cache_drain_invalid")?;
    if value.get("contract").and_then(Value::as_str) != Some("beichen.cognition-recovery-cache.v1")
        || value.get("state").and_then(Value::as_str) != Some("draining")
        || value.get("activation_id").and_then(Value::as_str) != Some(activation_id)
    {
        return Err("xingshi.formal.recovery_cache_drain_invalid");
    }
    let expected_watermark = value
        .get("expected_watermark")
        .and_then(Value::as_u64)
        .ok_or("xingshi.formal.recovery_cache_drain_invalid")?;
    let next_after_sequence = value
        .get("next_after_sequence")
        .and_then(Value::as_u64)
        .ok_or("xingshi.formal.recovery_cache_drain_invalid")?;
    let page_complete = value
        .get("page_complete")
        .and_then(Value::as_bool)
        .ok_or("xingshi.formal.recovery_cache_drain_invalid")?;
    let replay_resume_after_sequence = value
        .get("replay_resume_after_sequence")
        .and_then(Value::as_u64)
        .ok_or("xingshi.formal.recovery_cache_drain_invalid")?;
    if replay_resume_after_sequence != after_sequence {
        return Err("xingshi.formal.recovery_cache_resume_mismatch");
    }
    let entries = value
        .get("entries")
        .and_then(Value::as_array)
        .ok_or("xingshi.formal.recovery_cache_drain_invalid")?;
    let mut prior = after_sequence;
    let mut parsed_entries = Vec::with_capacity(entries.len());
    for entry in entries {
        let sequence = entry
            .get("sequence")
            .and_then(Value::as_u64)
            .ok_or("xingshi.formal.recovery_cache_drain_invalid")?;
        if sequence <= prior || sequence > expected_watermark {
            return Err("xingshi.formal.recovery_cache_drain_invalid");
        }
        let information_id = entry
            .get("information_id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && value.len() <= 512)
            .ok_or("xingshi.formal.recovery_cache_source_unbound")?;
        let final_hash = entry
            .get("final_hash")
            .and_then(Value::as_str)
            .filter(|value| {
                value.len() == 64
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
            .ok_or("xingshi.formal.recovery_cache_source_unbound")?;
        parsed_entries.push(CognitionRecoveryDrainEntry {
            sequence,
            information_id: information_id.to_owned(),
            final_hash: final_hash.to_owned(),
        });
        prior = sequence;
    }
    if next_after_sequence != prior || page_complete != (next_after_sequence >= expected_watermark)
    {
        return Err("xingshi.formal.recovery_cache_drain_invalid");
    }
    Ok(CognitionRecoveryDrainPage {
        expected_watermark,
        next_after_sequence,
        page_complete,
        entries: parsed_entries,
    })
}

fn catch_up_formal_memory_for_recovery(
    store: &PostgresXingshiFormalStore,
    beichen: &DesktopBeichenState,
    workspace_id: &str,
) -> Result<u64, &'static str> {
    for _ in 0..64 {
        match reconcile_formal_memory_source(
            store,
            beichen,
            workspace_id,
            ipc::unix_time_ms()?,
            None,
        )? {
            FormalMemorySourceSyncStatus::CaughtUp => {
                return store
                    .formal_memory_m01_watermark(workspace_id)
                    .map_err(|_| "xingshi.formal.recovery_memory_watermark_read_failed");
            }
            FormalMemorySourceSyncStatus::CatchUpPending => continue,
            FormalMemorySourceSyncStatus::ReadingIncrementFenced => {
                return Err("xingshi.formal.recovery_memory_reading_fenced");
            }
        }
    }
    Err("xingshi.formal.recovery_memory_catch_up_pending")
}

fn recovery_replay_confirmation(
    entry: &CognitionRecoveryDrainEntry,
    readback: &FormalMemoryRecoveryReadbackReceipt,
) -> Value {
    json!({
        "sequence": entry.sequence,
        "information_id": entry.information_id,
        "final_hash": entry.final_hash,
        "formal_receipt_id": readback.source_receipt_sha256,
        "formal_revision": readback.formal_revision.to_string(),
        "formal_readback_hash": readback.readback_sha256,
    })
}

fn confirm_recovery_replay_page(
    store: &PostgresXingshiFormalStore,
    beichen: &DesktopBeichenState,
    workspace_id: &str,
    activation_id: &str,
    entries: &[CognitionRecoveryDrainEntry],
    observation: Option<RecoveryCacheObservation<'_>>,
) -> Result<(), &'static str> {
    if entries.is_empty() {
        return Ok(());
    }
    catch_up_formal_memory_for_recovery(store, beichen, workspace_id)?;
    let mut confirmations = Vec::with_capacity(entries.len());
    for entry in entries {
        let readback = store
            .formal_memory_recovery_readback(workspace_id, &entry.information_id, &entry.final_hash)
            .map_err(|_| "xingshi.formal.recovery_memory_readback_failed")?
            .ok_or("xingshi.formal.recovery_memory_not_ingested")?;
        confirmations.push(recovery_replay_confirmation(entry, &readback));
    }
    let response = beichen
        .confirm_cognition_recovery_cache_replay(
            &ipc::fresh_trace()?,
            activation_id,
            &confirmations,
            &AtomicBool::new(false),
        )
        .map_err(|_| "xingshi.formal.recovery_cache_replay_confirmation_failed")?;
    let value = response
        .as_object()
        .ok_or("xingshi.formal.recovery_cache_replay_confirmation_invalid")?;
    if value.get("contract").and_then(Value::as_str) != Some("beichen.cognition-recovery-cache.v1")
        || value.get("state").and_then(Value::as_str) != Some("draining")
        || value.get("activation_id").and_then(Value::as_str) != Some(activation_id)
        || value
            .get("confirmed_entry_count")
            .and_then(Value::as_u64)
            .is_none()
    {
        return Err("xingshi.formal.recovery_cache_replay_confirmation_invalid");
    }
    if let Some(observation) = observation {
        observe_recovery_cache(beichen, |recorder, observed| {
            recorder.record_recovery_replay_confirmed(
                observation.owner_person_id,
                observation.personal_workspace_id,
                observation.correlation_id,
                u32::try_from(entries.len()).unwrap_or(u32::MAX),
                observed,
            );
        });
    }
    Ok(())
}

fn stabilize_recovery_cache_and_formal_memory(
    store: &PostgresXingshiFormalStore,
    beichen: &DesktopBeichenState,
    workspace_id: &str,
    activation: Option<&CognitionRecoveryCacheActivation>,
    observation: Option<RecoveryCacheObservation<'_>>,
) -> Result<u64, &'static str> {
    let Some(activation) = activation else {
        catch_up_formal_memory_for_recovery(store, beichen, workspace_id)?;
        return Ok(0);
    };
    let activation_id = activation.activation_id.as_str();
    let mut after_sequence = activation.replay_resume_after_sequence;
    for _ in 0..128 {
        let trace = ipc::fresh_trace()?;
        let response = beichen
            .begin_cognition_recovery_cache_drain(
                &trace,
                activation_id,
                after_sequence,
                100,
                &AtomicBool::new(false),
            )
            .map_err(|_| "xingshi.formal.recovery_cache_drain_failed")?;
        let page = cognition_recovery_drain_page(&response, activation_id, after_sequence)?;
        if let Some(observation) = observation {
            observe_recovery_cache(beichen, |recorder, observed| {
                recorder.record_recovery_drain_page(
                    observation.owner_person_id,
                    observation.personal_workspace_id,
                    observation.correlation_id,
                    page.expected_watermark,
                    u32::try_from(page.entries.len()).unwrap_or(u32::MAX),
                    false,
                    observed,
                );
            });
        }
        confirm_recovery_replay_page(
            store,
            beichen,
            workspace_id,
            activation_id,
            &page.entries,
            observation,
        )?;
        after_sequence = page.next_after_sequence;
        if !page.page_complete {
            continue;
        }

        catch_up_formal_memory_for_recovery(store, beichen, workspace_id)?;
        let trace = ipc::fresh_trace()?;
        let tail = beichen
            .begin_cognition_recovery_cache_drain(
                &trace,
                activation_id,
                page.expected_watermark,
                100,
                &AtomicBool::new(false),
            )
            .map_err(|_| "xingshi.formal.recovery_cache_drain_failed")?;
        let tail = cognition_recovery_drain_page(&tail, activation_id, page.expected_watermark)?;
        if tail.expected_watermark == page.expected_watermark
            && tail.entries.is_empty()
            && tail.page_complete
        {
            if let Some(observation) = observation {
                observe_recovery_cache(beichen, |recorder, observed| {
                    recorder.record_recovery_drain_page(
                        observation.owner_person_id,
                        observation.personal_workspace_id,
                        observation.correlation_id,
                        tail.expected_watermark,
                        0,
                        true,
                        observed,
                    );
                });
            }
            return Ok(page.expected_watermark);
        }
        after_sequence = page.expected_watermark;
    }
    Err("xingshi.formal.recovery_cache_drain_pending")
}

fn confirm_recovery_cache_closed(
    beichen: &DesktopBeichenState,
    activation_id: &str,
    confirmed_watermark: u64,
    owner_probe_receipt_id: &str,
) -> Result<(), &'static str> {
    let trace = ipc::fresh_trace()?;
    let response = beichen
        .confirm_cognition_recovery_cache_close(
            &trace,
            activation_id,
            confirmed_watermark,
            confirmed_watermark,
            owner_probe_receipt_id,
            &AtomicBool::new(false),
        )
        .map_err(|_| "xingshi.formal.recovery_cache_close_failed")?;
    let value = response
        .as_object()
        .ok_or("xingshi.formal.recovery_cache_close_invalid")?;
    if cognition_recovery_cache_activation(&response)?.is_some()
        || value
            .get("last_closed_activation_id")
            .and_then(Value::as_str)
            != Some(activation_id)
        || value.get("last_closed_watermark").and_then(Value::as_u64) != Some(confirmed_watermark)
    {
        return Err("xingshi.formal.recovery_cache_close_invalid");
    }
    Ok(())
}

fn release_formal_before_closing_recovery_cache<R, C>(
    activation: Option<&CognitionRecoveryCacheActivation>,
    confirmed_watermark: u64,
    owner_probe_receipt_id: &str,
    release_formal: R,
    close_cache: C,
) -> Result<(), &'static str>
where
    R: FnOnce() -> Result<(), &'static str>,
    C: FnOnce(&str, u64, &str) -> Result<(), &'static str>,
{
    // The recovery cache is the only durable copy of dialogue accumulated
    // while formal memory is isolated. Keep it until the owner has actually
    // released the PostgreSQL quarantine. A later cache-close failure leaves
    // the active/draining generation intact so the same recovery can resume.
    release_formal()?;
    if let Some(activation) = activation {
        close_cache(
            &activation.activation_id,
            confirmed_watermark,
            owner_probe_receipt_id,
        )?;
    }
    Ok(())
}

fn basic_store_connection_replacement_required(
    probe: &XingshiBasicStoreProbeResult,
    cache_activation: Option<&CognitionRecoveryCacheActivation>,
) -> Result<bool, &'static str> {
    if probe.state == XingshiBasicStoreProbeState::Healthy {
        return if cache_activation.is_some() {
            Ok(false)
        } else {
            Err("xingshi.formal.basic_store.recovery_not_required")
        };
    }
    if probe.storage_failure_confirmed && probe.connection_replacement_available {
        Ok(true)
    } else {
        Err("xingshi.formal.basic_store.guided_repair_required")
    }
}

fn unavailable_basic_store_probe(
    diagnostic_code: &str,
    observed_at_unix_ms: u64,
) -> XingshiBasicStoreProbeResult {
    XingshiBasicStoreProbeResult {
        unit_id: "xingshi_basic_store".to_owned(),
        state: XingshiBasicStoreProbeState::NeedsAttention,
        diagnostic_code: Some(diagnostic_code.to_owned()),
        quarantine_reason: None,
        storage_failure_confirmed: false,
        connection_replacement_available: false,
        observed_at_unix_ms,
    }
}

#[derive(Default)]
struct RecoveryModelCancellation {
    confirmed_count: u64,
    gap_count: u64,
    gaps: Vec<XingshiRecoveryModelCancellationGap>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiRecoveryModelCancellationGap {
    pub run_id: String,
    pub job_id: String,
    pub beichen_run_id: Option<String>,
    pub diagnostic_code: String,
}

impl RecoveryModelCancellation {
    fn record_gap(
        &mut self,
        run: &FormalRunRecord,
        job_ref: Option<&SidecarFormalJobRef>,
        code: &str,
    ) {
        self.gap_count += 1;
        if self.gaps.len() < 16 {
            let safe_code = if code.len() <= 160
                && (code.starts_with("xingshi.")
                    || code.starts_with("beichen.")
                    || code.starts_with("HUB-"))
                && code
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            {
                code
            } else {
                "xingshi.formal.basic_store.model_cancellation_unconfirmed"
            };
            self.gaps.push(XingshiRecoveryModelCancellationGap {
                run_id: run.run_id.clone(),
                job_id: run.job_id.clone(),
                beichen_run_id: job_ref.map(|reference| reference.beichen_run_id.clone()),
                diagnostic_code: safe_code.to_owned(),
            });
        }
    }
}

fn cancel_settled_recovery_model_runs(
    artifacts: &FormalHostArtifactStore,
    settlement: &OfflineRepairFormalSettlement,
    check_attempts: impl Fn(&FormalRunRecord, &JobRecord) -> Result<(), &'static str>,
    mut cancel: impl FnMut(&TraceContext, &SidecarFormalJobRef) -> Result<String, String>,
) -> RecoveryModelCancellation {
    let mut result = RecoveryModelCancellation::default();
    let mut cancel_transport_failed = false;
    for cancelled in &settlement.cancelled {
        let attempted_model = cancelled.job.steps.iter().any(|step| {
            FORMAL_MODEL_OPERATIONS.contains(&step.operation.as_str()) && step.attempt > 0
        });
        if !attempted_model {
            continue;
        }
        let tickets = artifacts
            .inspect_checkpoint_read_only(&cancelled.run.run_id)
            .and_then(|checkpoint| {
                recovery_model_tickets(&checkpoint, &cancelled.run, &cancelled.job)
            });
        match tickets {
            Ok(tickets) => {
                // An older receipt can still be cancelled. It cannot certify
                // the outcome of an attempt missing from this checkpoint.
                if let Err(code) = check_attempts(&cancelled.run, &cancelled.job) {
                    result.record_gap(&cancelled.run, None, code);
                }
                for ticket in tickets {
                    if cancel_transport_failed {
                        result.record_gap(
                            &cancelled.run,
                            Some(&ticket),
                            "xingshi.formal.basic_store.model_cancellation_stopped_after_error",
                        );
                        continue;
                    }
                    match cancel(&cancelled.job.trace, &ticket) {
                        Ok(state)
                            if matches!(state.as_str(), "cancelled" | "completed" | "failed") =>
                        {
                            result.confirmed_count += 1;
                        }
                        Ok(_) => result.record_gap(
                            &cancelled.run,
                            Some(&ticket),
                            "xingshi.formal.basic_store.model_not_terminal",
                        ),
                        Err(code) => {
                            cancel_transport_failed = true;
                            result.record_gap(&cancelled.run, Some(&ticket), &code);
                        }
                    }
                }
            }
            Err(code) => result.record_gap(&cancelled.run, None, code),
        }
    }
    // A formal run without its queue record has no trustworthy model attempt
    // identity. Keep the evidence instead of guessing which Hub run to cancel.
    for run in &settlement.cancelled_runs_without_jobs {
        result.record_gap(
            run,
            None,
            "xingshi.formal.basic_store.model_queue_record_missing",
        );
    }
    result
}

const FORMAL_MODEL_OPERATIONS: [&str; 6] = [
    "xingshi.formal.daily_event",
    "xingshi.formal.daily_cognition_and_temporary_knowledge",
    "xingshi.formal.daily_relationship_and_organization",
    "xingshi.formal.weekly_journal_write",
    "xingshi.formal.monthly_journal_write",
    "xingshi.formal.yearly_journal_write",
];

fn recovery_model_tickets(
    checkpoint: &FormalRunCheckpoint,
    run: &FormalRunRecord,
    job: &JobRecord,
) -> Result<Vec<SidecarFormalJobRef>, &'static str> {
    let mut tickets = BTreeMap::<String, SidecarFormalJobRef>::new();
    for ticket in checkpoint.pending_model_steps.values().chain(
        checkpoint
            .model_step_attempt_history
            .values()
            .flatten()
            .filter(|entry| !entry.cancel_confirmed)
            .map(|entry| &entry.ticket),
    ) {
        let job_ref = &ticket.job_ref;
        let step = job.steps.iter().find(|step| {
            step.step_id == job_ref.step_id
                && FORMAL_MODEL_OPERATIONS.contains(&step.operation.as_str())
        });
        if checkpoint.run_id != run.run_id
            || !formal_model_ticket_matches_scope(job_ref, run, job)
            || step.is_none_or(|step| job_ref.attempt > step.attempt)
        {
            return Err("xingshi.formal.basic_store.model_cancellation_scope_unavailable");
        }
        if let Some(existing) = tickets.insert(job_ref.beichen_run_id.clone(), job_ref.clone())
            && existing != *job_ref
        {
            return Err("xingshi.formal.basic_store.model_cancellation_scope_unavailable");
        }
    }
    if tickets.is_empty()
        && checkpoint.completed_model_steps.is_empty()
        && checkpoint.model_step_attempt_history.is_empty()
    {
        return Err("xingshi.formal.basic_store.model_cancellation_scope_unavailable");
    }
    Ok(tickets.into_values().collect())
}

#[tauri::command]
pub(crate) fn xingshi_formal_basic_store_probe(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiFormalEmptyRequest>,
) -> Result<CommandResponseEnvelope<XingshiBasicStoreProbeResult>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.basic_store.probe")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let observed_at_unix_ms = ipc::unix_time_ms()?;
    // A diagnostic request must not activate PostgreSQL, create probe rows,
    // or change the quarantine it is reporting.
    let result = match state.begin_online_operation() {
        Ok(_operation) => match crate::authenticated_resource_store_if_ready(&app, &person_id) {
            Ok(_) => {
                let postgres = app.state::<DesktopPostgresState>();
                ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
                observe_basic_store_with_mode(&postgres, &workspace_id, observed_at_unix_ms, true)?
            }
            Err(code) => unavailable_basic_store_probe(code, observed_at_unix_ms),
        },
        Err(code) => unavailable_basic_store_probe(code, observed_at_unix_ms),
    };
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn xingshi_formal_basic_store_recover(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiBasicStoreRecoverRequest>,
) -> Result<CommandResponseEnvelope<XingshiBasicStoreRecoverResult>, &'static str> {
    let _guard = match BasicStoreRecoveryGuard::claim(&state.basic_store_recovery_inflight) {
        Ok(guard) => guard,
        Err(error) => {
            observe_current_cognition_chain(&app, |recorder, person_id, workspace_id, observed| {
                recorder.record_recovery_started(
                    person_id,
                    workspace_id,
                    &request.command_id,
                    observed,
                );
                recorder.record_recovery_finished(RecoveryFinishedObservation {
                    owner_person_id: person_id,
                    personal_workspace_id: workspace_id,
                    correlation_id: &request.command_id,
                    confirmed_watermark: None,
                    owner_receipt_sha256: None,
                    outcome: "failed",
                    error_code: Some(error),
                    observed_at_unix_ms: observed,
                });
            });
            return Err(error);
        }
    };
    recover_basic_store_after_admission(
        app,
        identity,
        state,
        request,
        &mut BasicStoreRecoveryAttempt::default(),
    )
}

fn recover_basic_store_after_admission(
    app: AppHandle,
    _identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiBasicStoreRecoverRequest>,
    attempt: &mut BasicStoreRecoveryAttempt,
) -> Result<CommandResponseEnvelope<XingshiBasicStoreRecoverResult>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.basic_store.recover")?;
    if !request.payload.effect_confirmed {
        return Err("xingshi.formal.basic_store.effect_confirmation_required");
    }
    let owner = match attempt.owner.as_ref() {
        Some(owner) => owner.clone(),
        None => basic_store_recovery_owner(&app)?,
    };
    attempt.owner = Some(owner.clone());
    ensure_basic_store_recovery_owner(&app, &owner)?;
    let person_id = owner.person_id.clone();
    let workspace_id = owner.database_workspace_id.clone();
    let beichen = app.state::<DesktopBeichenState>();
    let mut recovery_capture = match beichen.cognition_chain_observation_scope() {
        Ok((owner_person_id, personal_workspace_id)) if owner_person_id == person_id => {
            Some(RecoveryCaptureGuard::start(
                &beichen,
                owner_person_id,
                personal_workspace_id,
                request.command_id.clone(),
            ))
        }
        Ok(_) | Err(_) => {
            beichen
                .cognition_chain_diagnostics_recorder()
                .record_observation_gap();
            None
        }
    };
    let outcome = (|| {
        crate::authenticated_resource_store_if_ready(&app, &person_id)?;
        let postgres = app.state::<DesktopPostgresState>();
        ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
        beichen.ensure_person_ready(&person_id)?;
        let observed_at = ipc::unix_time_ms()?;
        let probe = {
            let _operation = state.begin_online_operation()?;
            ensure_basic_store_recovery_owner(&app, &owner)?;
            observe_basic_store(&postgres, &workspace_id, observed_at)?
        };
        let preflight_cache_status = beichen
            .cognition_recovery_cache_status(&ipc::fresh_trace()?, &AtomicBool::new(false))
            .map_err(|_| "xingshi.formal.recovery_cache_status_failed")?;
        let preflight_cache_activation =
            cognition_recovery_cache_activation(&preflight_cache_status)?;
        let preflight_cache_state = if preflight_cache_activation.is_none() {
            "inactive"
        } else if preflight_cache_status.get("state").and_then(Value::as_str) == Some("draining") {
            "draining"
        } else {
            "active"
        };
        if let Some(capture) = recovery_capture.as_ref() {
            observe_recovery_cache(&beichen, |recorder, observed| {
                recorder.record_recovery_status(
                    &person_id,
                    &capture.personal_workspace_id,
                    &capture.correlation_id,
                    preflight_cache_state,
                    preflight_cache_activation
                        .as_ref()
                        .map(|activation| activation.activation_id.as_str()),
                    observed,
                );
            });
        }
        attempt.activation_id = preflight_cache_activation
            .as_ref()
            .map(|activation| activation.activation_id.clone());
        let connection_replacement_required = basic_store_connection_replacement_required(
            &probe,
            preflight_cache_activation.as_ref(),
        )?;
        if let Some(notice_id) = attempt.notification_notice_id.as_deref() {
            state
                .notice_outbox
                .as_ref()
                .map_err(|code| *code)?
                .begin_repair_effects(notice_id, attempt.activation_id.as_deref())?;
        }
        let transition = state.enter_offline_recovery_with_policy(
            &app,
            Duration::from_secs(5),
            false,
            Some(&owner),
        )?;
        let recovery_result = (|| {
            // Preflight may wait for the invoking sidecar request. Recheck its
            // owner after obtaining the transition that fences identity changes.
            ensure_basic_store_recovery_owner(&app, &owner)?;
            ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
            beichen.ensure_person_ready(&person_id)?;
            let formal_store = if connection_replacement_required {
                postgres.replace_active_xingshi_formal_connection(&workspace_id)?
            } else {
                // A prior attempt may already have released PostgreSQL quarantine
                // and then failed to close the recovery cache. Resume only that
                // pending close against the healthy owner connection.
                postgres.xingshi_formal()?
            };
            formal_store
                .get_settings(&workspace_id)
                .map_err(|_| "xingshi.formal.basic_store.replacement_read_failed")?
                .ok_or("xingshi.formal.basic_store.settings_missing")?;
            formal_store
                .verify_owner_connection_roundtrip(&workspace_id, ipc::unix_time_ms()?)
                .map_err(|_| "xingshi.formal.basic_store.roundtrip_failed")?;
            let settlement = formal_store
                .settle_unfinished_formal_jobs_after_offline_repair(
                    OfflineRepairFormalSettlementRequest {
                        workspace_id: workspace_id.clone(),
                        requested_by: person_id.clone(),
                        settled_at_unix_ms: ipc::unix_time_ms()?,
                    },
                )
                .map_err(|_| "xingshi.formal.basic_store.task_settlement_failed")?;
            let model_cancellation = cancel_settled_recovery_model_runs(
                &state.artifact_store,
                &settlement,
                |run, job| model_dispatch::require_accounted(job, &formal_store, &state.artifact_store, run),
                |job_trace, job_ref| {
                    ensure_basic_store_recovery_owner(&app, &owner).map_err(str::to_owned)?;
                    beichen
                        .xingshi_formal_cancel(job_trace, job_ref, false, &AtomicBool::new(false))
                        .map(|receipt| receipt.state)
                        .map_err(|error| error.code)
                },
            );
            // Preserve committed cancellation effects even if source-cache
            // replay or the final owner probe subsequently fails.
            attempt.task_settlement = Some(json!({
                "task_queue_settled": true,
                "cancelled_job_count": settlement.cancelled_job_count,
                "cancelled_formal_run_count": settlement.cancelled_formal_run_count,
                "cancelled_organizer_run_count": settlement.cancelled_organizer_run_count,
                "automatic_resume": false,
                "model_cancellation_confirmed_count": model_cancellation.confirmed_count,
                "model_cancellation_gap_count": model_cancellation.gap_count,
                "model_cancellation_gaps": model_cancellation.gaps,
            }));
            // Repair-shell evidence is first made canonical in M01. Only then may
            // recovery snapshot the independent cache generation and start its
            // ordered replay. This keeps the cache a recovery spool rather than a
            // second semantic-memory source.
            let (repair_evidence, cache_status) =
                crate::import_pending_repair_evidence_into_m01(&app, &beichen, &person_id)?;
            let cache_activation = cognition_recovery_cache_activation(&cache_status)?;
            if cache_activation
                .as_ref()
                .map(|activation| activation.activation_id.as_str())
                != attempt.activation_id.as_deref()
            {
                return Err("xingshi.formal.recovery_cache_generation_mismatch");
            }
            let confirmed_cache_watermark = stabilize_recovery_cache_and_formal_memory(
                &formal_store,
                &beichen,
                &workspace_id,
                cache_activation.as_ref(),
                recovery_capture
                    .as_ref()
                    .map(RecoveryCaptureGuard::observation),
            )?;
            let final_probe_at_unix_ms = ipc::unix_time_ms()?;
            formal_store
                .verify_owner_connection_roundtrip(&workspace_id, final_probe_at_unix_ms)
                .map_err(|_| "xingshi.formal.basic_store.final_roundtrip_failed")?;
            let owner_probe_receipt_sha256 = sha256_bytes(
                &serde_json::to_vec(&json!({
                    "receipt_kind": "xingshi_basic_store_owner_probe",
                    "workspace_id": workspace_id,
                    "connection_replaced": connection_replacement_required,
                    "confirmed_cache_watermark": confirmed_cache_watermark,
                    "cancelled_job_count": settlement.cancelled_job_count,
                    "cancelled_formal_run_count": settlement.cancelled_formal_run_count,
                    "cancelled_organizer_run_count": settlement.cancelled_organizer_run_count,
                    "model_cancellation_confirmed_count": model_cancellation.confirmed_count,
                    "model_cancellation_gap_count": model_cancellation.gap_count,
                    "model_cancellation_gaps": model_cancellation.gaps,
                    "automatic_resume": false,
                    "probed_at_unix_ms": final_probe_at_unix_ms,
                }))
                .map_err(|_| "xingshi.formal.basic_store.receipt_failed")?,
            );
            let owner_probe_receipt_id =
                format!("xingshi-owner-probe-{}", &owner_probe_receipt_sha256[..32]);
            if let Some(capture) = recovery_capture.as_ref() {
                observe_recovery_cache(&beichen, |recorder, observed| {
                    recorder.record_recovery_owner_probe(
                        &person_id,
                        &capture.personal_workspace_id,
                        &capture.correlation_id,
                        &owner_probe_receipt_sha256,
                        observed,
                    );
                });
            }
            release_formal_before_closing_recovery_cache(
                cache_activation.as_ref(),
                confirmed_cache_watermark,
                &owner_probe_receipt_id,
                || postgres.confirm_active_xingshi_formal_connection(&workspace_id),
                |activation_id, watermark, receipt_id| {
                    confirm_recovery_cache_closed(&beichen, activation_id, watermark, receipt_id)
                },
            )?;
            Ok::<_, &'static str>((
                confirmed_cache_watermark,
                repair_evidence.imported_count,
                repair_evidence.confirmed_through_sequence,
                owner_probe_receipt_id,
                settlement,
                model_cancellation,
            ))
        })();
        let (
            confirmed_cache_watermark,
            repair_evidence_imported_count,
            repair_evidence_confirmed_through_sequence,
            owner_probe_receipt_id,
            settlement,
            model_cancellation,
        ) = match recovery_result {
            Ok(result) => result,
            Err(error) => {
                state.exit_failed_basic_store_recovery(transition, error)?;
                return Err(error);
            }
        };
        state.exit_offline_recovery_and_restart(&app, transition)?;

        let completed_at_unix_ms = ipc::unix_time_ms()?;
        let owner_receipt_ref = owner_probe_receipt_id;
        let owner_receipt_sha256 = sha256_bytes(
        &serde_json::to_vec(&json!({
            "unit_id": "xingshi_basic_store",
            "action_ref": "xingshi.formal.basic_store.recover",
            "workspace_id": workspace_id,
            "connection_replaced": connection_replacement_required,
            "roundtrip_verified": true,
            "formal_memory_caught_up": true,
            "quarantine_cleared": true,
            "recovery_cache_closed": true,
            "recovery_cache_confirmed_watermark": confirmed_cache_watermark,
            "repair_evidence_imported_count": repair_evidence_imported_count,
            "repair_evidence_confirmed_through_sequence": repair_evidence_confirmed_through_sequence,
            "supervisor_restarted": true,
            "task_queue_settled": true,
            "cancelled_job_count": settlement.cancelled_job_count,
            "cancelled_formal_run_count": settlement.cancelled_formal_run_count,
            "cancelled_organizer_run_count": settlement.cancelled_organizer_run_count,
            "automatic_resume": false,
            "model_cancellation_confirmed_count": model_cancellation.confirmed_count,
            "model_cancellation_gap_count": model_cancellation.gap_count,
            "model_cancellation_gaps": model_cancellation.gaps,
            "completed_at_unix_ms": completed_at_unix_ms,
        }))
        .map_err(|_| "xingshi.formal.basic_store.receipt_failed")?,
    );
        let result = XingshiBasicStoreRecoverResult {
            unit_id: "xingshi_basic_store".to_owned(),
            action_ref: "xingshi.formal.basic_store.recover".to_owned(),
            state: "recovered".to_owned(),
            connection_replaced: connection_replacement_required,
            roundtrip_verified: true,
            formal_memory_caught_up: true,
            quarantine_cleared: true,
            recovery_cache_closed: true,
            recovery_cache_confirmed_watermark: confirmed_cache_watermark,
            repair_evidence_imported_count,
            repair_evidence_confirmed_through_sequence,
            supervisor_restarted: true,
            task_queue_settled: true,
            cancelled_job_count: settlement.cancelled_job_count,
            cancelled_formal_run_count: settlement.cancelled_formal_run_count,
            cancelled_organizer_run_count: settlement.cancelled_organizer_run_count,
            automatic_resume: false,
            model_cancellation_confirmed_count: model_cancellation.confirmed_count,
            model_cancellation_gap_count: model_cancellation.gap_count,
            model_cancellation_gaps: model_cancellation.gaps,
            owner_receipt_ref,
            owner_receipt_sha256: owner_receipt_sha256.clone(),
            completed_at_unix_ms,
        };
        let response = CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")?;
        Ok::<_, &'static str>((response, confirmed_cache_watermark, owner_receipt_sha256))
    })();
    match outcome {
        Ok((response, confirmed_watermark, owner_receipt_sha256)) => {
            if let Some(capture) = recovery_capture.as_mut() {
                capture.complete(confirmed_watermark, &owner_receipt_sha256);
            }
            Ok(response)
        }
        Err(error) => {
            if let Some(capture) = recovery_capture.as_mut() {
                capture.fail(error);
            }
            Err(error)
        }
    }
}

#[tauri::command]
pub(crate) fn xingshi_formal_settings_get(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiFormalEmptyRequest>,
) -> Result<CommandResponseEnvelope<FormalSettingsRecord>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.settings.get")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let _ = state.read_diagnostic_health(&person_id, &workspace_id, ipc::unix_time_ms()?)?;
    let settings = manual::read_manual_settings(&postgres, &workspace_id)?;
    if identity.authenticated_person_id()? != Some(person_id.clone())
        || crate::authenticated_workspace_database_key_for_person(&app, &person_id)? != workspace_id {
        return Err("identity.session_changed");
    }
    CommandResponseEnvelope::succeeded(trace, request.command_id, settings)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

/// Read the narrow rendering projection carried by the authoritative
/// published formal binding. Missing or disabled runtime data is represented
/// explicitly; draft workspaces and supervisor `ready_node_ids` are never
/// substituted for the published graph.
#[tauri::command]
pub(crate) fn xingshi_formal_graph_read(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiFormalEmptyRequest>,
) -> Result<CommandResponseEnvelope<XingshiFormalGraphProjection>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.graph.read")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let beichen = app.state::<DesktopBeichenState>();
    beichen.activate_person(&person_id)?;
    let projection = match beichen.xingshi_formal_binding(&trace, &AtomicBool::new(false)) {
        Err(FORMAL_DEFAULT_BINDING_UNAVAILABLE) => XingshiFormalGraphProjection {
            state: "unavailable",
            reason: Some(FORMAL_DEFAULT_BINDING_UNAVAILABLE),
            binding_profile_id: None,
            graph_id: None,
            graph_hash: None,
            binding_version: None,
            output_contract_version: None,
            runtime_ready: false,
            title: None,
            published_at: None,
            nodes: Vec::new(),
            edges: Vec::new(),
        },
        Err(error) => return Err(error),
        Ok(binding) => {
            if binding.profile_id != XINGSHI_FORMAL_BINDING_PROFILE_ID
                || binding.graph_id.is_empty()
                || !valid_sha256(&binding.graph_hash)
                || binding.binding_version == 0
                || binding.output_contract_version == 0
                || !formal_node_bindings_are_well_formed(&binding.node_bindings, false)
                || !formal_display_graph_matches_binding(
                    &binding.display_graph,
                    &binding.node_bindings,
                )
            {
                return Err(FORMAL_DEFAULT_BINDING_UNAVAILABLE);
            }
            XingshiFormalGraphProjection {
                state: "available",
                reason: None,
                binding_profile_id: Some(binding.profile_id),
                graph_id: Some(binding.graph_id),
                graph_hash: Some(binding.graph_hash),
                binding_version: Some(binding.binding_version),
                output_contract_version: Some(binding.output_contract_version),
                runtime_ready: binding.runtime_ready,
                title: Some(binding.display_graph.title),
                published_at: Some(binding.display_graph.published_at),
                nodes: binding.display_graph.nodes,
                edges: binding.display_graph.edges,
            }
        }
    };
    CommandResponseEnvelope::succeeded(trace, request.command_id, projection)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn xingshi_formal_settings_update(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiFormalSettingsUpdateRequest>,
) -> Result<CommandResponseEnvelope<FormalSettingsRecord>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.settings.update")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    parse_iana_timezone(&request.payload.timezone_name)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let store = postgres.xingshi_formal()?;
    let probe = postgres.xingshi_schedule_probe()?;
    let beichen = app.state::<DesktopBeichenState>();
    beichen.activate_person(&person_id)?;
    let (current_timezone, has_history) =
        reconcile_authoritative_formal_timezone(&store, &probe, &workspace_id, &beichen)?;
    let current = sync_formal_settings(
        &store,
        &workspace_id,
        &current_timezone,
        None,
        ipc::unix_time_ms()?,
    )?;
    if current.revision != request.payload.expected_revision {
        return Err("xingshi.formal_settings_revision_conflict");
    }
    if has_history && request.payload.timezone_name != current.timezone_name {
        return Err("xingshi.formal_timezone_history_locked");
    }
    let authoritative =
        update_authoritative_formal_timezone(&beichen, &request.payload.timezone_name)?;
    let updated = sync_formal_settings(
        &store,
        &workspace_id,
        &authoritative,
        Some(request.payload.enabled),
        ipc::unix_time_ms()?,
    )?;
    state.wake();
    CommandResponseEnvelope::succeeded(trace, request.command_id, updated)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

/// Read-only, authenticated PostgreSQL projection for the formal Xingshi
/// datasets. This deliberately has no SQLite/legacy fallback: callers either
/// see the current workspace's formal projection or receive an explicit error.
#[tauri::command]
pub(crate) fn xingshi_formal_business_query(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiBusinessQueryRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.business.query")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let access = external_access::require(&app, &person_id, &workspace_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let result = postgres
        .xingshi_formal()?
        .query_business_page(&RuntimeBusinessQueryRequest {
            workspace_id: workspace_id.clone(),
            dataset: request.payload.dataset.clone(),
            query_text: request.payload.query_text.clone(),
            organization_id: request.payload.organization_id.clone(),
            activity_scope: request.payload.activity_scope.clone(),
            limit: request.payload.limit,
            offset: request.payload.offset,
            max_output_bytes: request.payload.max_output_bytes,
        })
        .map_err(|error| error.diagnostic_code())?;
    access.recheck(&app)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

/// Password-protected human edits for the formal business tables.  The native
/// host derives both workspace and actor from the authenticated session, binds
/// the exact candidate to one governance receipt, then delegates CAS and
/// idempotency to the formal store.  Derived query projections are not a
/// mutation dataset and therefore cannot be written through this command.
#[tauri::command]
pub(crate) fn xingshi_formal_business_save(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    mut request: CommandEnvelope<XingshiFormalBusinessSaveRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.business.save")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let access = external_access::require(&app, &person_id, &workspace_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let now_unix_ms = ipc::unix_time_ms()?;
    let expected_modified_at_unix_ms = request
        .payload
        .mutation
        .expected_modified_at
        .as_deref()
        .map(parse_public_content_time)
        .transpose()?;
    let actor_person_id =
        crate::governance_credentials::authenticated_core_admin_person_id(&identity, &postgres)
            .map_err(|_| "xingshi.formal.business_save_reauth_failed")?;
    let save = FormalBusinessSaveRequest {
        workspace_id,
        actor_person_id: actor_person_id.clone(),
        mutation_id: request.payload.mutation_id.clone(),
        mutation: BusinessMutationRequest {
            dataset: request.payload.mutation.dataset.clone(),
            action: request.payload.mutation.action.clone(),
            record_id: request.payload.mutation.record_id.clone(),
            person_id: request.payload.mutation.person_id.clone(),
            expected_revision: None,
            expected_modified_at_unix_ms,
            payload: request.payload.mutation.payload.clone(),
            reason: request.payload.mutation.reason.clone(),
            source_refs: request.payload.mutation.source_refs.clone(),
        },
        now_unix_ms,
    };
    // Reject malformed candidates before accepting a password.  The candidate
    // includes the public CAS timestamp and every editable value.
    let candidate_sha256 = formal_business_save_candidate_sha256(&save)
        .map_err(|_| "xingshi.formal.business_save_invalid")?;
    let proposal_id = format!("bizsave:{}", &candidate_sha256[..32]);
    let reauth = crate::governance_credentials::issue_formal_business_save_reauth(
        &identity,
        &postgres,
        &actor_person_id,
        std::mem::take(&mut request.payload.password),
        proposal_id,
        candidate_sha256,
        now_unix_ms,
    )
    .map_err(|_| "xingshi.formal.business_save_reauth_failed")?;
    access.recheck(&app)?;
    crate::governance_credentials::validate_privileged_reauth_authority(&identity, &postgres,
        &reauth.actor_person_id, &reauth.authentication_source, reauth.credential_revision, reauth.issued_at_unix_ms,
        reauth.expires_at_unix_ms, false).map_err(|_| "xingshi.formal.business_save_reauth_failed")?;
    let result = postgres
        .xingshi_formal()?
        .save_business_with_reauth(&save, &reauth)
        .map_err(|error| match error.kind() {
            XingshiFormalErrorKind::Conflict => "xingshi.formal.business_save_conflict",
            XingshiFormalErrorKind::NotFound => "xingshi.formal.business_save_not_found",
            XingshiFormalErrorKind::InvalidTransition => {
                if matches!(error.diagnostic_code(), "xingshi.business.organization_has_members"
                    | "xingshi.business.restore_error_requires_recovery") {
                    error.diagnostic_code()
                } else {
                    "xingshi.formal.business_save_not_permitted"
                }
            }
            XingshiFormalErrorKind::InvalidRequest => "xingshi.formal.business_save_invalid",
            _ => error.diagnostic_code(),
        })?;
    state.wake();
    let yichen_xingshi_runtime::FormalBusinessSaveResult {
        receipt,
        candidate_sha256,
        reauth_receipt_id,
        authentication_source,
    } = result;
    let readback = receipt
        .revision
        .map(|revision| -> Result<Value, &'static str> {
            Ok(json!({
                "dataset": receipt.dataset.clone(),
                "record_id": receipt.record_id.clone(),
                "modified_at": utc_content_time(revision)?,
            }))
        })
        .transpose()?;
    let result = json!({
        "receipt": receipt,
        "candidate_sha256": candidate_sha256,
        "reauth_receipt_id": reauth_receipt_id,
        "authentication_source": authentication_source,
        // A large cell is retrieved through the existing exact chunk endpoint;
        // this reference is the authority token for that readback, never a
        // lossy inline preview.
        "readback": readback,
    });
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

/// Read one selected formal-business record through the same authenticated
/// PostgreSQL boundary as the compact query page. The native UI uses this only
/// after a person has been selected; it never expands every relationship row
/// during list rendering.
#[tauri::command]
pub(crate) fn xingshi_formal_business_get(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiBusinessGetRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.business.get")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let access = external_access::require(&app, &person_id, &workspace_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let modified_at_unix_ms = chrono::DateTime::parse_from_rfc3339(&request.payload.modified_at)
        .ok()
        .and_then(|value| u64::try_from(value.timestamp_millis()).ok())
        .filter(|value| *value > 0)
        .ok_or("xingshi.formal.business.invalid_content_time")?;
    let store = postgres.xingshi_formal()?;
    let revision = store
        .resolve_business_record_revision_at_modified_time(
            &workspace_id,
            &request.payload.dataset,
            &request.payload.record_id,
            modified_at_unix_ms,
        )
        .map_err(|error| error.diagnostic_code())?;
    let mut result = store
        .get_business_chunk(&RuntimeBusinessGetRequest {
            workspace_id,
            dataset: request.payload.dataset.clone(),
            record_id: request.payload.record_id.clone(),
            revision,
            byte_offset: request.payload.byte_offset,
            max_output_bytes: request.payload.max_output_bytes,
        })
        .map_err(|error| error.diagnostic_code())?;
    let result_object = result
        .as_object_mut()
        .ok_or("xingshi.formal.business.response_unavailable")?;
    result_object.remove("revision");
    result_object.insert(
        "modified_at".to_owned(),
        Value::String(request.payload.modified_at),
    );
    access.recheck(&app)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

/// Reads one current-person prompt fragment through the person-bound sidecar
/// lease.  This is intentionally not a generic prompt-snapshot API: callers
/// name only one supported settings section and never select a person or
/// workspace.
#[tauri::command]
pub(crate) fn xingshi_formal_prompt_read(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiFormalPromptReadRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.prompt.read")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let access = external_access::require(&app, &person_id, &workspace_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    if !matches!(
        request.payload.section.as_str(),
        "personality" | "tool_navigation" | "notebook"
    ) || !matches!(request.payload.source.as_str(), "configuration" | "latest")
        || request.payload.work_mode_id.is_some_and(|value| value == 0)
    {
        return Err("xingshi.formal.prompt_read_invalid");
    }
    let beichen = app.state::<DesktopBeichenState>();
    beichen.ensure_person_ready(&person_id)?;
    let result = beichen
        .settings_operation(
            &person_id,
            "settings.prompt.read",
            json!({
                "section": request.payload.section,
                "source": request.payload.source,
                "work_mode_id": request.payload.work_mode_id.unwrap_or(1),
            }),
            &trace,
        )
        .map_err(|_| "xingshi.formal.prompt_read_failed")?;
    access.recheck(&app)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn notebook_settings_failure_code(code: &str, fallback: &'static str) -> &'static str {
    const KNOWN_CODES: &[&str] = &[
        "beichen.operation_busy",
        "beichen.not_ready",
        "beichen.not_running",
        "beichen.identity_owner_mismatch",
        "beichen.request_owner_mismatch",
        "beichen.request_cancelled",
        "beichen.state_unavailable",
        "beichen.request_failed",
        "beichen.request_timed_out",
        "beichen.ordinary_request_slots_exhausted",
        "beichen.runtime_not_started",
        "beichen.settings_request_invalid",
        "sidecar.handler_failed",
        "sidecar.operation_unsupported",
    ];
    KNOWN_CODES
        .iter()
        .copied()
        .find(|known| *known == code)
        .unwrap_or(fallback)
}

fn notebook_read_failure_code(code: &str) -> &'static str {
    notebook_settings_failure_code(code, "xingshi.formal.notebook_read_failed")
}

fn notebook_save_failure_code(code: &str) -> &'static str {
    if code == "notebook.active_note_revision_conflict" {
        return "notebook.active_note_revision_conflict";
    }
    notebook_settings_failure_code(code, "xingshi.formal.notebook_save_failed")
}

/// Reads the six authoritative active-note fields plus the real injected
/// notebook fragment.  An empty field remains empty; no placeholder content is
/// manufactured by the Desktop boundary.
#[tauri::command]
pub(crate) fn xingshi_formal_notebook_read(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiFormalNotebookReadRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.notebook.read")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let access = external_access::require(&app, &person_id, &workspace_id)?;
    let beichen = app.state::<DesktopBeichenState>();
    beichen.ensure_person_ready(&person_id)?;
    let result = beichen
        .settings_operation(&person_id, "settings.notebook.read", json!({}), &trace)
        .map_err(|error| notebook_read_failure_code(&error.code))?;
    beichen.ensure_person_ready(&person_id)?;
    if identity.authenticated_person_id()?.as_deref() != Some(person_id.as_str())
        || crate::authenticated_workspace_database_key_for_person(&app, &person_id)? != workspace_id
    {
        return Err("identity.session_changed");
    }
    access.recheck(&app)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

/// Saves exactly one active-note field after native core-admin reauthentication.
/// The candidate binds content, reason, field and sidecar CAS revision before
/// the sidecar is called, so failed authentication and stale candidates never
/// mutate the notebook.
#[tauri::command]
pub(crate) fn xingshi_formal_notebook_save(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    mut request: CommandEnvelope<XingshiFormalNotebookSaveRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.notebook.save")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let access = external_access::require(&app, &person_id, &workspace_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    validate_notebook_save_payload(&request.payload)?;
    let (content, reason) = normalized_notebook_save_values(&request.payload);
    let actor_person_id =
        crate::governance_credentials::authenticated_core_admin_person_id(&identity, &postgres)
            .map_err(|_| "xingshi.formal.notebook_save_reauth_failed")?;
    let now_unix_ms = ipc::unix_time_ms()?;
    let candidate_sha256 = notebook_save_candidate_sha256(&actor_person_id, &request.payload)?;
    let proposal_id = format!("notebooksave:{}", &candidate_sha256[..32]);
    let reauth = crate::governance_credentials::issue_formal_notebook_save_reauth(
        &identity,
        &postgres,
        &actor_person_id,
        std::mem::take(&mut request.payload.password),
        proposal_id.clone(),
        candidate_sha256.clone(),
        now_unix_ms,
    )
    .map_err(|_| "xingshi.formal.notebook_save_reauth_failed")?;
    if reauth.actor_person_id != actor_person_id
        || reauth.proposal_id != proposal_id
        || reauth.candidate_sha256 != candidate_sha256
        || reauth.credential_revision == 0
        || reauth.issued_at_unix_ms == 0
        || reauth.issued_at_unix_ms > now_unix_ms
        || reauth.expires_at_unix_ms < now_unix_ms
        || reauth.expires_at_unix_ms <= reauth.issued_at_unix_ms
    {
        return Err("xingshi.formal.notebook_save_reauth_failed");
    }
    let beichen = app.state::<DesktopBeichenState>();
    beichen.ensure_person_ready(&person_id)?;
    access.recheck(&app)?;
    crate::governance_credentials::validate_privileged_reauth_authority(&identity, &postgres,
        &reauth.actor_person_id, &reauth.authentication_source, reauth.credential_revision, reauth.issued_at_unix_ms,
        reauth.expires_at_unix_ms, false).map_err(|_| "xingshi.formal.notebook_save_reauth_failed")?;
    let result = beichen
        .settings_operation(
            &person_id,
            "settings.notebook.save",
            json!({
                "field_key": request.payload.field_key,
                "content": content,
                "reason": reason,
                "expected_revision": request.payload.expected_revision,
                "modified_by": actor_person_id,
            }),
            &trace,
        )
        .map_err(|error| notebook_save_failure_code(&error.code))?;
    // The write may have succeeded; a concurrent organization invalidates the
    // external content readback, not the sidecar's authoritative mutation.
    // Recheck before our wake changes the generation, but wake even on error.
    let readback_access = access.recheck(&app);
    state.wake();
    readback_access?;
    let result = json!({
        "result": result,
        "candidate_sha256": candidate_sha256,
        "reauth_receipt_id": reauth.receipt_id,
        "authentication_source": reauth.authentication_source,
    });
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

/// Bring all already-finalized M01 information into PostgreSQL before a new
/// desktop conversation asks the sidecar to assemble formal-memory context.
/// This is deliberately independent from the automatic organizer switch: it
/// only closes the direct-memory ingestion boundary and never schedules a
/// cognition or journal task.
pub(crate) fn sync_formal_memory_before_conversation(
    app: &AppHandle,
    expected_person_id: &str,
    request_id: &str,
    trace: &TraceContext,
) -> Result<(), &'static str> {
    let state = app.state::<DesktopXingshiFormalState>();
    let _operation = state.begin_online_operation()?;
    let identity = app.state::<DesktopIdentityState>();
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    if person_id != expected_person_id {
        return Err("xingshi.formal_context_identity_mismatch");
    }
    let beichen = app.state::<DesktopBeichenState>();
    let recorder = beichen.cognition_chain_diagnostics_recorder();
    let observation_scope = match beichen.cognition_chain_observation_scope() {
        Ok((owner_person_id, personal_workspace_id)) if owner_person_id == person_id => {
            match ipc::unix_time_ms() {
                Ok(observed_at_unix_ms) => {
                    Some((owner_person_id, personal_workspace_id, observed_at_unix_ms))
                }
                Err(_) => {
                    recorder.record_observation_gap();
                    None
                }
            }
        }
        Ok(_) | Err(_) => {
            recorder.record_observation_gap();
            None
        }
    };
    let observation = observation_scope.as_ref().map(
        |(owner_person_id, personal_workspace_id, observed_at_unix_ms)| {
            let observation = FormalMemoryConversationObservation {
                owner_person_id,
                personal_workspace_id,
                request_id,
                trace_id: &trace.trace_id,
            };
            recorder.record_formal_started(
                observation.scope(*observed_at_unix_ms),
                observation.trace_id,
            );
            observation
        },
    );
    let outcome = (|| {
        let workspace_id = crate::authenticated_workspace_database_key_for_person(app, &person_id)?;
        crate::ensure_authenticated_resource_store(app, &person_id)?;
        let postgres = app.state::<DesktopPostgresState>();
        ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
        let store = postgres.xingshi_formal()?;
        beichen.ensure_person_ready(&person_id)?;
        let reconcile_now_unix_ms = ipc::unix_time_ms()?;
        reconcile_formal_memory_source(
            &store,
            &beichen,
            &workspace_id,
            reconcile_now_unix_ms,
            observation,
        )
    })();
    let record_finished = |outcome: &'static str, error_code: Option<&'static str>| {
        let Some(observation) = observation else {
            return;
        };
        match ipc::unix_time_ms() {
            Ok(observed_at_unix_ms) => recorder.record_formal_finished(
                observation.scope(observed_at_unix_ms),
                outcome,
                error_code,
                observed_at_unix_ms,
            ),
            Err(_) => recorder.record_observation_gap(),
        }
    };
    match outcome {
        Ok(FormalMemorySourceSyncStatus::CaughtUp) => {
            record_finished("caught_up", None);
            Ok(())
        }
        Ok(FormalMemorySourceSyncStatus::CatchUpPending) => {
            record_finished(
                "catch_up_pending",
                Some("xingshi.formal_memory_context_catch_up_pending"),
            );
            Err("xingshi.formal_memory_context_catch_up_pending")
        }
        Ok(FormalMemorySourceSyncStatus::ReadingIncrementFenced) => {
            record_finished(
                "reading_increment_fenced",
                Some("xingshi.formal_memory_context_reading_fenced"),
            );
            Err("xingshi.formal_memory_context_reading_fenced")
        }
        Err(error) => {
            record_finished("failed", Some(error));
            Err(error)
        }
    }
}

#[tauri::command]
pub(crate) fn xingshi_formal_memory_maintenance_target(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiFormalMemoryMaintenanceTargetRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.memory.maintenance.target")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let access = external_access::require(&app, &person_id, &workspace_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let target = postgres
        .xingshi_formal()?
        .formal_memory_maintenance_target(&workspace_id, &request.payload.canonical_memory_id)
        .map_err(|_| "xingshi.formal_memory_maintenance_target_failed")?;
    let target = public_formal_memory_maintenance_target(&target)?;
    access.recheck(&app)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, target)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn xingshi_formal_memory_maintain(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    mut request: CommandEnvelope<XingshiFormalMemoryMaintenanceRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.memory.maintain")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let access = external_access::require(&app, &person_id, &workspace_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let now_unix_ms = ipc::unix_time_ms()?;
    let expected_modified_at_unix_ms =
        chrono::DateTime::parse_from_rfc3339(&request.payload.expected_modified_at)
            .ok()
            .and_then(|value| u64::try_from(value.timestamp_millis()).ok())
            .filter(|value| *value > 0)
            .ok_or("xingshi.formal_memory_maintenance_invalid_content_time")?;
    let store = postgres.xingshi_formal()?;
    let expected_revision = store
        .resolve_business_record_revision_at_modified_time(
            &workspace_id,
            "formal_memory",
            &request.payload.canonical_memory_id,
            expected_modified_at_unix_ms,
        )
        .map_err(|error| match error.kind() {
            XingshiFormalErrorKind::Conflict => "xingshi.formal_memory_maintenance_conflict",
            XingshiFormalErrorKind::NotFound => "xingshi.formal_memory_maintenance_not_found",
            _ => "xingshi.formal_memory_maintenance_target_failed",
        })?;
    let maintenance = FormalMemoryMaintenanceRequest {
        workspace_id,
        canonical_memory_id: request.payload.canonical_memory_id.clone(),
        expected_revision,
        action: request.payload.action,
        zones: request.payload.zones.clone(),
        reason: request.payload.reason.clone(),
        actor_person_id: request.payload.actor_person_id.clone(),
        now_unix_ms,
    };
    let candidate_sha256 = formal_memory_maintenance_candidate_sha256(&maintenance)
        .map_err(|_| "xingshi.formal_memory_maintenance_invalid")?;
    let proposal_id = format!("memmaint:{}", &candidate_sha256[..32]);
    let reauth = crate::governance_credentials::issue_formal_memory_maintenance_reauth(
        &identity,
        &postgres,
        &request.payload.actor_person_id,
        std::mem::take(&mut request.payload.password),
        proposal_id,
        candidate_sha256,
        now_unix_ms,
    )
    .map_err(|_| "xingshi.formal_memory_maintenance_reauth_failed")?;
    access.recheck(&app)?;
    crate::governance_credentials::validate_privileged_reauth_authority(&identity, &postgres,
        &reauth.actor_person_id, &reauth.authentication_source, reauth.credential_revision, reauth.issued_at_unix_ms,
        reauth.expires_at_unix_ms, true).map_err(|_| "xingshi.formal_memory_maintenance_reauth_failed")?;
    let result = store
        .maintain_formal_memory(&maintenance, &reauth)
        .map_err(|error| match error.kind() {
            XingshiFormalErrorKind::Conflict => "xingshi.formal_memory_maintenance_conflict",
            XingshiFormalErrorKind::InvalidRequest => {
                "xingshi.formal_memory_maintenance_reauth_failed"
            }
            _ => "xingshi.formal_memory_maintenance_failed",
        })?;
    let readback_access = access.recheck(&app);
    state.wake();
    let result = public_formal_memory_maintenance_result(&result)?;
    readback_access?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn public_formal_memory_maintenance_target(
    target: &FormalMemoryMaintenanceTarget,
) -> Result<Value, &'static str> {
    let created_at = utc_content_time(target.created_at_unix_ms)?;
    let modified_at = utc_content_time(target.revision.max(target.updated_at_unix_ms))?;
    Ok(json!({
        "workspace_id": target.workspace_id,
        "canonical_memory_id": target.canonical_memory_id,
        "zones": target.zones,
        "created_at": created_at,
        "modified_at": modified_at,
    }))
}

fn public_formal_memory_maintenance_result(
    result: &FormalMemoryMaintenanceResult,
) -> Result<Value, &'static str> {
    Ok(json!({
        "target": public_formal_memory_maintenance_target(&result.target)?,
        "receipt": {
            "workspace_id": result.receipt.workspace_id,
            "canonical_memory_id": result.receipt.canonical_memory_id,
            "action": result.receipt.action,
            "origin_kind": result.receipt.origin_kind,
            "actor_person_id": result.receipt.actor_person_id,
            "reauth_receipt_id": result.receipt.reauth_receipt_id,
            "authentication_source": result.receipt.authentication_source,
            "candidate_sha256": result.receipt.candidate_sha256,
            "maintained_at": utc_content_time(result.receipt.maintained_at_unix_ms)?,
        }
    }))
}

fn parse_public_content_time(value: &str) -> Result<u64, &'static str> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .and_then(|parsed| u64::try_from(parsed.timestamp_millis()).ok())
        .filter(|parsed| *parsed > 0)
        .ok_or("xingshi.formal.business.invalid_content_time")
}

const ACTIVE_NOTE_FIELD_KEYS: [&str; 6] = [
    "current_inner_state",
    "ideas_and_wishes",
    "temporary_memo",
    "self_reflection_reference",
    "interests_and_arrangements",
    "emotion_calibration",
];

fn validate_notebook_save_payload(
    payload: &XingshiFormalNotebookSaveRequest,
) -> Result<(), &'static str> {
    if !ACTIVE_NOTE_FIELD_KEYS.contains(&payload.field_key.as_str())
        || payload.content.chars().count() > 16_384
        || payload
            .reason
            .as_ref()
            .is_some_and(|reason| reason.chars().count() > 4_096)
        || payload.password.is_empty()
        || payload.password.chars().count() > 1_024
    {
        return Err("xingshi.formal.notebook_save_invalid");
    }
    let (content, reason) = normalized_notebook_save_values(payload);
    match payload.field_key.as_str() {
        "emotion_calibration" if !content.is_empty() && reason.is_none() => {
            return Err("xingshi.formal.notebook_save_invalid");
        }
        "emotion_calibration" => {}
        _ if reason.is_some() => {
            return Err("xingshi.formal.notebook_save_invalid");
        }
        _ => {}
    }
    Ok(())
}

fn normalized_notebook_save_values(
    payload: &XingshiFormalNotebookSaveRequest,
) -> (String, Option<String>) {
    let content = payload.content.trim().to_owned();
    let reason = payload
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    (content, reason)
}

fn notebook_save_candidate_sha256(
    person_id: &str,
    payload: &XingshiFormalNotebookSaveRequest,
) -> Result<String, &'static str> {
    let (content, reason) = normalized_notebook_save_values(payload);
    let value = canonicalize_value(&json!({
        "schema_version": 1,
        "person_id": person_id,
        "field_key": payload.field_key,
        "content": content,
        "reason": reason,
        "expected_revision": payload.expected_revision,
        "modified_by": person_id,
    }));
    let bytes = serde_json::to_vec(&value).map_err(|_| "xingshi.formal.notebook_save_invalid")?;
    Ok(sha256_bytes(&bytes))
}

fn utc_content_time(unix_ms: u64) -> Result<String, &'static str> {
    let unix_ms =
        i64::try_from(unix_ms).map_err(|_| "xingshi.formal.business.invalid_content_time")?;
    chrono::DateTime::<Utc>::from_timestamp_millis(unix_ms)
        .map(|value| value.to_rfc3339_opts(SecondsFormat::Millis, true))
        .ok_or("xingshi.formal.business.invalid_content_time")
}

/// Authenticated, versioned organizer timeline state derived exclusively from
/// durable PostgreSQL plans. This is a separate operation because the result
/// is a fixed status DTO rather than a paged business dataset.
#[tauri::command]
pub(crate) fn xingshi_organizer_schedule_status(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiFormalEmptyRequest>,
) -> Result<CommandResponseEnvelope<OrganizerScheduleStatus>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.organizer.schedule.status")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let observed_at_unix_ms = ipc::unix_time_ms()?;
    let status = postgres
        .xingshi_formal()?
        .organizer_schedule_status(&workspace_id, observed_at_unix_ms)
        .map_err(|_| "xingshi.organizer_schedule_status_failed")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, status)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn xingshi_organizer_plan_recover(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiOrganizerPlanRecoverRequest>,
) -> Result<CommandResponseEnvelope<OrganizerPlanRecord>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.organizer.plan.recover")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let recovered_at_unix_ms = ipc::unix_time_ms()?.max(
        request
            .payload
            .expected_updated_at_unix_ms
            .checked_add(1)
            .ok_or("xingshi.organizer_plan_recovery_invalid_request")?,
    );
    let recovered = postgres
        .xingshi_formal()?
        .recover_failed_organizer_plan(RecoverFailedOrganizerPlanRequest {
            plan_id: request.payload.plan_id.clone(),
            workspace_id,
            expected_error_code: request.payload.expected_error_code.clone(),
            expected_updated_at_unix_ms: request.payload.expected_updated_at_unix_ms,
            recovered_at_unix_ms,
        })
        .map_err(|error| match error.kind() {
            XingshiFormalErrorKind::NotFound => "xingshi.organizer_plan_recovery_not_found",
            XingshiFormalErrorKind::Conflict => "xingshi.organizer_plan_recovery_conflict",
            XingshiFormalErrorKind::InvalidRequest => {
                "xingshi.organizer_plan_recovery_invalid_request"
            }
            _ => "xingshi.organizer_plan_recovery_failed",
        })?;
    state.wake();
    CommandResponseEnvelope::succeeded(trace, request.command_id, recovered.plan)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn xingshi_organizer_activity_record(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiOrganizerActivityRecordRequest>,
) -> Result<CommandResponseEnvelope<()>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.organizer.activity.record")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    record_organizer_activity_with_owner_probe(
        &postgres,
        &workspace_id,
        &person_id,
        request.payload.occurred_at_unix_ms,
    )?;
    state.wake();
    CommandResponseEnvelope::succeeded(trace, request.command_id, ())
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn xingshi_organizer_plan_claim(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiOrganizerPlanClaimRequest>,
) -> Result<CommandResponseEnvelope<OrganizerClaimResult>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.organizer.plan.claim")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let result = postgres
        .xingshi_formal()?
        .claim_next_organizer_plan(ClaimNextOrganizerPlanRequest {
            workspace_id,
            worker_id: request.payload.worker_id.clone(),
            lease_id: request.payload.lease_id.clone(),
            lease_duration_ms: request.payload.lease_duration_ms,
            now_unix_ms: ipc::unix_time_ms()?,
        })
        .map_err(|_| "xingshi.organizer_plan_claim_failed")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn xingshi_organizer_plan_complete(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiOrganizerPlanCompleteRequest>,
) -> Result<CommandResponseEnvelope<OrganizerPlanRecord>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.organizer.plan.complete")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let plan = postgres
        .xingshi_formal()?
        .complete_organizer_plan(CompleteOrganizerPlanRequest {
            plan_id: request.payload.plan_id.clone(),
            workspace_id,
            worker_id: request.payload.worker_id.clone(),
            lease_id: request.payload.lease_id.clone(),
            status: request.payload.status,
            receipt_id: request.payload.receipt_id.clone(),
            result: request.payload.result.clone(),
            result_sha256: request.payload.result_sha256.clone(),
            completed_at_unix_ms: request.payload.completed_at_unix_ms,
        })
        .map_err(|_| "xingshi.organizer_plan_complete_failed")?;
    state.wake();
    CommandResponseEnvelope::succeeded(trace, request.command_id, plan)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn xingshi_organizer_plan_fail(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiOrganizerPlanFailRequest>,
) -> Result<CommandResponseEnvelope<OrganizerPlanRecord>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.organizer.plan.fail")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let plan = postgres
        .xingshi_formal()?
        .fail_organizer_plan(FailOrganizerPlanRequest {
            plan_id: request.payload.plan_id.clone(),
            workspace_id,
            worker_id: request.payload.worker_id.clone(),
            lease_id: request.payload.lease_id.clone(),
            receipt_id: request.payload.receipt_id.clone(),
            error_code: request.payload.error_code.clone(),
            failed_at_unix_ms: request.payload.failed_at_unix_ms,
        })
        .map_err(|_| "xingshi.organizer_plan_fail_failed")?;
    state.wake();
    CommandResponseEnvelope::succeeded(trace, request.command_id, plan)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn xingshi_reading_increment_fence_acquire(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiReadingIncrementFenceAcquireRequest>,
) -> Result<CommandResponseEnvelope<ReadingIncrementFenceResult>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.reading_increment.fence.acquire")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let result = postgres
        .xingshi_formal()?
        .acquire_reading_increment_fence(ReadingIncrementFenceRequest {
            workspace_id,
            fence_id: request.payload.fence_id.clone(),
            holder_id: request.payload.holder_id.clone(),
            lease_duration_ms: request.payload.lease_duration_ms,
            now_unix_ms: ipc::unix_time_ms()?,
        })
        .map_err(|_| "xingshi.reading_increment_fence_acquire_failed")?;
    if result.disposition == ReadingIncrementFenceDisposition::Acquired {
        state.wake();
    }
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn xingshi_reading_increment_fence_release(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiReadingIncrementFenceReleaseRequest>,
) -> Result<CommandResponseEnvelope<()>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.reading_increment.fence.release")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    postgres
        .xingshi_formal()?
        .release_reading_increment_fence(ReleaseReadingIncrementFenceRequest {
            workspace_id,
            fence_id: request.payload.fence_id.clone(),
            holder_id: request.payload.holder_id.clone(),
            released_at_unix_ms: request.payload.released_at_unix_ms,
        })
        .map_err(|_| "xingshi.reading_increment_fence_release_failed")?;
    state.wake();
    CommandResponseEnvelope::succeeded(trace, request.command_id, ())
        .map_err(|_| "desktop.response_envelope_unavailable")
}

/// Authenticated, all-or-nothing reading-increment entry point. It admits the
/// read only while organizer work is terminal and no write lease is live,
/// freezes only formal-memory ingestion, returns complete records, and releases
/// the fence in the same host call on both success and failure.
#[tauri::command]
pub(crate) fn xingshi_reading_increment_snapshot(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiReadingIncrementSnapshotRequest>,
) -> Result<CommandResponseEnvelope<ReadingIncrementSnapshotResult>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.reading_increment.snapshot")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let result = postgres
        .xingshi_formal()?
        .read_formal_memory_increment_fenced(ReadingIncrementSnapshotRequest {
            workspace_id,
            fence_id: request.payload.fence_id.clone(),
            holder_id: request.payload.holder_id.clone(),
            lease_duration_ms: request.payload.lease_duration_ms,
            history_generation: request.payload.history_generation,
            after_origin_m01_seq: request.payload.after_origin_m01_seq,
            max_records: request.payload.max_records,
            max_output_bytes: request.payload.max_output_bytes,
            now_unix_ms: ipc::unix_time_ms()?,
        })
        .map_err(|error| match error.diagnostic_code() {
            "xingshi.formal_memory.reading_increment_requires_paging" => "xingshi.formal_memory.reading_increment_requires_paging",
            "xingshi.formal.storage_busy" => "xingshi.formal.storage_busy",
            _ => "xingshi.reading_increment_snapshot_failed",
        })?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn xingshi_formal_run_once(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiFormalRunOnceRequest>,
) -> Result<CommandResponseEnvelope<XingshiFormalRunOnceResult>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.run_once")?;
    let _operation = state.begin_online_operation()?;
    request.payload.validate()?;
    if !mode.personal_beichen_available()? {
        return Err("beichen.personal_mode_required");
    }
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let personal_workspace_id = identity
        .authenticated_workspace_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let backup_access = if request.payload.task_kind == FormalTaskKind::MonthlyBackup {
        Some(external_access::require(&app, &person_id, &workspace_id)?)
    } else { None };
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let store = postgres.xingshi_formal()?;
    let beichen = app.state::<DesktopBeichenState>();
    beichen.activate_person(&person_id)?;
    let schedule_probe = postgres.xingshi_schedule_probe()?;
    let (timezone_name, _) = reconcile_authoritative_formal_timezone(
        store.as_ref(),
        schedule_probe.as_ref(),
        &workspace_id,
        &beichen,
    )?;
    let settings = sync_formal_settings(
        &store,
        &workspace_id,
        &timezone_name,
        None,
        ipc::unix_time_ms()?,
    )?;
    ensure_manual_runtime_admission(&state, request.payload.task_kind, ipc::unix_time_ms()?)?;
    let binding = resolve_formal_task_binding(request.payload.task_kind, || {
        resolve_formal_binding(&beichen, &person_id)
    })?;
    let window = period_window(
        request.payload.task_kind,
        &request.payload.period_key,
        &settings.timezone_name,
    )?;
    if let Some(access) = backup_access { access.recheck(&app)?; }
    let result = claim_and_enqueue_formal_period(
        &app,
        &settings,
        &binding,
        &person_id,
        &workspace_id,
        request.payload.task_kind,
        window,
        request.payload.source_selection,
        "manual",
        None,
        false,
        Some(FormalRunCaptureRequest {
            owner_person_id: &person_id,
            personal_workspace_id: &personal_workspace_id,
            correlation_id: &request.command_id,
        }),
        ipc::unix_time_ms()?,
    )?;
    state.wake();
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn run_formal_once_from_host_gateway(
    app: &AppHandle,
    invocation_id: &str,
    actor_id: &str,
    workspace_id: &str,
    request: XingshiFormalRunOnceRequest,
) -> Result<XingshiFormalRunOnceResult, &'static str> {
    request.validate()?;
    let state = app.state::<DesktopXingshiFormalState>();
    let _operation = state.begin_online_operation()?;
    if invocation_id.is_empty() || invocation_id.len() > 256 {
        return Err("xingshi.formal.invalid_request");
    }
    if !app
        .state::<DesktopModeState>()
        .personal_beichen_available()?
    {
        return Err("beichen.personal_mode_required");
    }
    let identity = app.state::<DesktopIdentityState>();
    let authenticated_person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let authenticated_personal_workspace_id = identity
        .authenticated_workspace_id()?
        .ok_or("identity.authentication_required")?;
    if !formal_host_scope_matches(
        &authenticated_person_id,
        &authenticated_personal_workspace_id,
        actor_id,
        workspace_id,
    ) {
        return Err("xingshi.formal.gateway_scope_mismatch");
    }
    let database_workspace_id =
        crate::authenticated_workspace_database_key_for_person(app, actor_id)?;
    let invocation_key = formal_host_invocation_key(invocation_id, actor_id, workspace_id);
    let request_sha256 =
        sha256_bytes(&serde_json::to_vec(&request).map_err(|_| "xingshi.formal.invalid_request")?);
    // The invocation mapping serializes the full check/claim/persist sequence;
    // the file creation remains atomic for fail-closed cross-process recovery.
    let _invocation = state.artifact_store.lock_host_invocation()?;
    if let Some(stored) = state.artifact_store.load_host_invocation(&invocation_key)? {
        if stored.request_sha256 != request_sha256 {
            return Err("xingshi.formal_host_invocation_reuse_conflict");
        }
        let mut replay = stored.result;
        replay.duplicate = true;
        match ipc::unix_time_ms() {
            Ok(observed_at_unix_ms) => app
                .state::<DesktopBeichenState>()
                .cognition_chain_diagnostics_recorder()
                .record_formal_run_bound(
                    actor_id,
                    workspace_id,
                    invocation_id,
                    &replay.run_id,
                    observed_at_unix_ms,
                ),
            Err(_) => app
                .state::<DesktopBeichenState>()
                .cognition_chain_diagnostics_recorder()
                .record_observation_gap(),
        }
        return Ok(replay);
    }
    crate::ensure_authenticated_resource_store(app, actor_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &database_workspace_id)?;
    let store = postgres.xingshi_formal()?;
    let settings = store
        .get_settings(&database_workspace_id)
        .map_err(|_| "xingshi.formal_database_unavailable")?
        .ok_or("xingshi.formal_settings_initialize_failed")?;
    ensure_manual_runtime_admission(&state, request.task_kind, ipc::unix_time_ms()?)?;
    let binding = resolve_formal_task_binding(request.task_kind, || {
        state.active_binding_for(actor_id, &database_workspace_id)
    })?;
    let window = period_window(
        request.task_kind,
        &request.period_key,
        &settings.timezone_name,
    )
    .map_err(|_| "xingshi.formal.invalid_request")?;
    let result = claim_and_enqueue_formal_period(
        app,
        &settings,
        &binding,
        actor_id,
        &database_workspace_id,
        request.task_kind,
        window,
        request.source_selection,
        "manual",
        None,
        true,
        Some(FormalRunCaptureRequest {
            owner_person_id: actor_id,
            personal_workspace_id: workspace_id,
            correlation_id: invocation_id,
        }),
        ipc::unix_time_ms()?,
    )?;
    let mut canonical_result = result.clone();
    canonical_result.duplicate = false;
    state.artifact_store.save_host_invocation(
        &invocation_key,
        &StoredFormalHostInvocation {
            schema_version: 1,
            request_sha256,
            result: canonical_result,
        },
    )?;
    state.wake();
    Ok(result)
}

fn formal_organizer_status_from_host_gateway(
    app: &AppHandle,
    actor_id: &str,
    workspace_id: &str,
    payload: Value,
) -> Result<Value, &'static str> {
    let fields = payload
        .as_object()
        .ok_or("xingshi.formal.invalid_request")?;
    if fields.keys().any(|key| key != "action" && key != "run_id") {
        return Err("xingshi.formal.invalid_request");
    }
    let requested_run_id = match fields.get("run_id") {
        None => None,
        Some(Value::String(value)) if !value.is_empty() && value.len() <= 256 => Some(value),
        Some(_) => return Err("xingshi.formal.invalid_request"),
    };
    let state = app.state::<DesktopXingshiFormalState>();
    let _operation = state.begin_online_operation()?;
    let identity = app.state::<DesktopIdentityState>();
    if !formal_host_scope_matches(
        &identity
            .authenticated_person_id()?
            .ok_or("identity.authentication_required")?,
        &identity
            .authenticated_workspace_id()?
            .ok_or("identity.authentication_required")?,
        actor_id,
        workspace_id,
    ) {
        return Err("xingshi.formal.gateway_scope_mismatch");
    }
    let database_workspace_id =
        crate::authenticated_workspace_database_key_for_person(app, actor_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    let store = postgres.xingshi_formal()?;
    let settings = store
        .get_settings(&database_workspace_id)
        .map_err(|_| "xingshi.formal_database_unavailable")?
        .ok_or("xingshi.formal_settings_initialize_failed")?;
    let timezone = parse_iana_timezone(&settings.timezone_name)?;
    let observed_at_unix_ms = ipc::unix_time_ms()?;
    let schedule = store
        .organizer_schedule_status(&database_workspace_id, observed_at_unix_ms)
        .map_err(|_| "xingshi.organizer_schedule_status_failed")?;
    let format_time = |timestamp: Option<u64>| -> Result<Option<String>, &'static str> {
        timestamp
            .map(|value| {
                utc_ms_to_local(value, timezone)
                    .map(|value| value.to_rfc3339_opts(SecondsFormat::Millis, false))
            })
            .transpose()
    };
    let probe = postgres.xingshi_schedule_probe()?;
    let completed_rows = probe
        .client
        .lock()
        .map_err(|_| "xingshi.formal_state_unavailable")?
        .query(
            "SELECT DISTINCT ON (task_kind) task_kind, run_id, period_key,
                    updated_at_unix_ms, window_start_unix_ms, window_end_exclusive_unix_ms
             FROM yichen_xingshi.formal_runs
             WHERE workspace_id=$1 AND status IN ('completed', 'completed_noop')
             ORDER BY task_kind, updated_at_unix_ms DESC, run_id DESC",
            &[&database_workspace_id],
        )
        .map_err(|_| "xingshi.formal_database_unavailable")?;
    let mut tasks = Vec::new();
    for task in schedule.task_statuses {
        let formal_kind = organizer_formal_task_kind(task.task_kind)
            .map(serde_json::to_value)
            .transpose()
            .map_err(|_| "xingshi.organizer_schedule_status_failed")?;
        let completed = completed_rows.iter().find(|row| {
            Some(row.get::<_, String>("task_kind").as_str())
                == formal_kind.as_ref().and_then(Value::as_str)
        });
        let completed = completed
            .map(|row| -> Result<Value, &'static str> {
                let row_time = |name| -> Result<Option<String>, &'static str> {
                    format_time(Some(
                        u64::try_from(row.get::<_, i64>(name))
                            .map_err(|_| "xingshi.formal_storage_integrity")?,
                    ))
                };
                Ok(json!({
                    "run_id": row.get::<_, String>("run_id"),
                    "period_key": row.get::<_, String>("period_key"),
                    "completed_at": row_time("updated_at_unix_ms")?,
                    "period_start_at": row_time("window_start_unix_ms")?,
                    "period_end_before": row_time("window_end_exclusive_unix_ms")?,
                }))
            })
            .transpose()?;
        tasks.push(json!({
            "task_kind": formal_kind.unwrap_or_else(|| json!(task.task_kind)),
            "source_marker_kind": task.source_marker_kind,
            "last_automatic_cutoff_at": format_time(task.last_completed_cutoff_unix_ms)?,
            "latest_completed_run": completed,
            "next_due_at": format_time(task.next_due_at_unix_ms)?,
            "last_processed_source_id": task.last_successful_memory_id,
            "last_processed_input_seq": task.last_successful_organizer_input_seq,
            "pending_run_id": task.pending_source_run_id,
            "pending_plan_count": task.pending_plan_count,
            "missing_or_pending": task.missing_or_pending,
            "failed_plan_id": task.failed_plan_id,
            "failed_error_code": task.failed_error_code,
            "failed_updated_at_unix_ms": task.failed_updated_at_unix_ms,
        }));
    }
    let run = if let Some(run_id) = requested_run_id {
        let run = store
            .get_run(run_id)
            .map_err(|_| "xingshi.formal_database_unavailable")?
            .filter(|run| run.workspace_id == database_workspace_id)
            .ok_or("xingshi.formal_run_not_found")?;
        let job = postgres
            .jobs()?
            .get(&run.job_id)
            .map_err(|_| "xingshi.formal_job_read_failed")?;
        let source_coverage = store
            .get_source_binding(&run.run_id)
            .map_err(|error| map_formal_status_source_error_kind(error.kind()))?
            .map(|source| formal_source_coverage_summary(&source));
        json!({
            "run_id": run.run_id, "job_id": run.job_id,
            "task_kind": run.task_kind, "period_key": run.period_key,
            "state": run.status, "job_state": job.map(|job| job.state),
            "error_code": run.error_code,
            "source_selection": run.source_selection,
            "source_coverage": source_coverage,
        })
    } else {
        Value::Null
    };
    Ok(json!({
        "action": "status",
        "observed_at": format_time(Some(observed_at_unix_ms))?,
        "timezone_name": settings.timezone_name,
        "tasks": tasks,
        "run": run,
        "rules": [
            "每日三路线在00:05按原定触发日整理至当日00:00之前；延迟执行不扩大范围。",
            "周记周一00:10整理上周；月记每月1日00:20、年记1月1日00:30按各自时间窗口总结与展望，并参考当时存在的下级日记和具体记忆；缺少下级日记不阻塞。",
            "手动可指定来源范围或提前写日记；来源按条登记，最大已处理编号不代表此前全部完成。",
            "先完成并核对当前任务再发下一项。失败不推进；编辑正文不虚增来源消费；自动关闭不禁止手动整理。"
        ],
    }))
}

fn map_formal_status_source_error_kind(kind: XingshiFormalErrorKind) -> &'static str {
    match kind {
        XingshiFormalErrorKind::StorageUnavailable
        | XingshiFormalErrorKind::BackupUnavailable
        | XingshiFormalErrorKind::SidecarUnavailable
        | XingshiFormalErrorKind::CognitionQueryUnavailable => {
            "xingshi.formal_database_unavailable"
        }
        XingshiFormalErrorKind::NotFound => "xingshi.formal_run_not_found",
        XingshiFormalErrorKind::InvalidRequest
        | XingshiFormalErrorKind::Conflict
        | XingshiFormalErrorKind::InvalidTransition
        | XingshiFormalErrorKind::StorageIntegrity
        | XingshiFormalErrorKind::BackupIntegrity => "xingshi.formal_storage_integrity",
    }
}

fn formal_source_coverage_summary(source: &FormalSourceBindingReceipt) -> Value {
    const MAX_LISTED_SOURCE_IDS: usize = 256;
    match source {
        FormalSourceBindingReceipt::FormalMemoryBundle { bundle, .. } => {
            let all_ids = bundle
                .organizer_input_manifest
                .members
                .iter()
                .map(|member| member.canonical_memory_id.clone())
                .collect::<Vec<_>>();
            let listed = all_ids
                .iter()
                .take(MAX_LISTED_SOURCE_IDS)
                .cloned()
                .collect::<Vec<_>>();
            json!({
                "source_kind": "formal_memory",
                "actual_source_count": all_ids.len(),
                "actual_source_ids": listed,
                "source_ids_truncated": all_ids.len() > MAX_LISTED_SOURCE_IDS,
                "first_source_id": all_ids.first(),
                "last_source_id": all_ids.last(),
                "window_start_unix_ms": bundle.window_start_unix_ms,
                "window_end_exclusive_unix_ms": bundle.window_end_exclusive_unix_ms,
            })
        }
        FormalSourceBindingReceipt::HostBusinessBundle { bundle, .. } => {
            let all_ids = bundle
                .journals
                .iter()
                .map(|journal| journal.journal_id.clone())
                .collect::<Vec<_>>();
            let listed = all_ids
                .iter()
                .take(MAX_LISTED_SOURCE_IDS)
                .cloned()
                .collect::<Vec<_>>();
            json!({
                "source_kind": "period_reflection",
                "actual_source_count": all_ids.len(),
                "actual_source_ids": listed,
                "source_ids_truncated": all_ids.len() > MAX_LISTED_SOURCE_IDS,
                "source_period_keys": bundle.source_period_keys,
                "source_weekly_period_keys": bundle.source_weekly_period_keys,
                "source_monthly_period_keys": bundle.source_monthly_period_keys,
                "formal_memory_source_count": bundle
                    .formal_memory_source_bundle
                    .as_deref()
                    .map_or(0, |memory| memory.organizer_input_manifest.members.len()),
            })
        }
    }
}

fn record_organizer_activity_from_host_gateway(
    app: &AppHandle,
    invocation_id: &str,
    actor_id: &str,
    workspace_id: &str,
    request: XingshiOrganizerActivityHostRequest,
) -> Result<Value, &'static str> {
    request.validate()?;
    if invocation_id.is_empty() || invocation_id.len() > 256 {
        return Err("xingshi.organizer_activity_invalid_request");
    }
    let state = app.state::<DesktopXingshiFormalState>();
    let _operation = state.begin_online_operation()?;
    if !app
        .state::<DesktopModeState>()
        .personal_beichen_available()?
    {
        return Err("beichen.personal_mode_required");
    }
    let identity = app.state::<DesktopIdentityState>();
    let authenticated_person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let authenticated_personal_workspace_id = identity
        .authenticated_workspace_id()?
        .ok_or("identity.authentication_required")?;
    if !formal_host_scope_matches(
        &authenticated_person_id,
        &authenticated_personal_workspace_id,
        actor_id,
        workspace_id,
    ) {
        return Err("xingshi.organizer_activity_gateway_scope_mismatch");
    }
    let database_workspace_id =
        crate::authenticated_workspace_database_key_for_person(app, actor_id)?;
    crate::ensure_authenticated_resource_store(app, actor_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &database_workspace_id)?;
    record_organizer_activity_with_owner_probe(
        &postgres,
        &database_workspace_id,
        actor_id,
        request.occurred_at_unix_ms,
    )?;
    state.wake();
    Ok(json!({
        "recorded": true,
        "occurred_at_unix_ms": request.occurred_at_unix_ms,
    }))
}

fn restore_backup_row_from_host_gateway(
    _app: &AppHandle,
    _actor_id: &str,
    _workspace_id: &str,
    _selection: XingshiRowRestoreSelection,
) -> Result<XingshiRowRestoreReceipt, &'static str> {
    // The historical three-field tool had no approved preimage or stable
    // attempt. It cannot silently become a new effect after a lost response.
    Err("xingshi.formal.row_restore_proposal_required")
}

fn parse_row_restore_request(payload: Value) -> Result<XingshiRowRestoreSelection, &'static str> {
    serde_json::from_value(payload).map_err(|_| "xingshi.formal.row_restore_invalid_request")
}

fn formal_host_scope_matches(
    authenticated_person_id: &str,
    authenticated_personal_workspace_id: &str,
    actor_id: &str,
    presented_personal_workspace_id: &str,
) -> bool {
    authenticated_person_id == actor_id
        && authenticated_personal_workspace_id == presented_personal_workspace_id
}

fn map_row_restore_admission_error(error: &'static str) -> &'static str {
    if error == "xingshi.offline_recovery_active" {
        "xingshi.formal.row_restore_offline_recovery_active"
    } else {
        "xingshi.formal.row_restore_busy"
    }
}

fn ensure_row_restore_permission(allowed: bool) -> Result<(), &'static str> {
    if allowed {
        Ok(())
    } else {
        Err("xingshi.formal.row_restore_permission_denied")
    }
}

fn map_row_restore_error_kind(kind: XingshiFormalErrorKind) -> &'static str {
    match kind {
        XingshiFormalErrorKind::StorageUnavailable
        | XingshiFormalErrorKind::BackupUnavailable
        | XingshiFormalErrorKind::SidecarUnavailable
        | XingshiFormalErrorKind::CognitionQueryUnavailable => {
            "xingshi.formal.row_restore_unavailable"
        }
        XingshiFormalErrorKind::Conflict | XingshiFormalErrorKind::InvalidTransition => {
            "xingshi.formal.row_restore_conflict"
        }
        XingshiFormalErrorKind::StorageIntegrity | XingshiFormalErrorKind::BackupIntegrity => {
            "xingshi.formal.row_restore_integrity_failed"
        }
        XingshiFormalErrorKind::InvalidRequest => "xingshi.formal.row_restore_invalid_request",
        XingshiFormalErrorKind::NotFound => "xingshi.formal.row_restore_failed",
    }
}

/// Current-owner, content-free integrity projection for one formal run.
///
/// The caller may select only a run ID. Person, workspace and clock authority
/// are injected by Desktop, while every returned database field comes from an
/// existing strict owner projection or an immutable commit receipt.
pub(crate) fn xingshi_formal_integrity_for_authenticated_owner(
    app: &AppHandle,
    run_id: &str,
) -> Result<XingshiFormalIntegrityProjection, &'static str> {
    let state = app.state::<DesktopXingshiFormalState>();
    let _operation = state.begin_online_operation()?;
    let identity = app.state::<DesktopIdentityState>();
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(app, &person_id)?;
    crate::ensure_authenticated_resource_store(app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let store = postgres.xingshi_formal()?;
    let run = store
        .get_run(run_id)
        .map_err(|_| "xingshi.formal_integrity_unavailable")?
        .filter(|run| run.workspace_id == workspace_id)
        .ok_or("xingshi.formal_run_not_found")?;
    let observed_at_unix_ms = ipc::unix_time_ms()?;
    let current_m01_watermark = store
        .formal_memory_m01_watermark(&workspace_id)
        .map_err(|_| "xingshi.formal_integrity_unavailable")?;
    let period_head = store
        .get_period_head(&workspace_id, &person_id, run.task_kind, &run.period_key)
        .map_err(|_| "xingshi.formal_integrity_unavailable")?;
    let commit_receipts = store
        .get_commit_receipts_for_run(&run.run_id)
        .map_err(|_| "xingshi.formal_integrity_unavailable")?;
    let source_activation = store
        .get_run_source_activation(&run.run_id)
        .map_err(|_| "xingshi.formal_integrity_unavailable")?;
    let schedule = store
        .organizer_schedule_status(&workspace_id, observed_at_unix_ms)
        .map_err(|_| "xingshi.formal_integrity_unavailable")?;
    let organizer_marker = schedule
        .task_statuses
        .into_iter()
        .find(|status| organizer_formal_task_kind(status.task_kind) == Some(run.task_kind))
        .ok_or("xingshi.formal_integrity_unavailable")?;
    if identity.authenticated_person_id()? != Some(person_id.clone())
        || crate::authenticated_workspace_database_key_for_person(app, &person_id)? != workspace_id
    {
        return Err("identity.session_changed");
    }
    Ok(XingshiFormalIntegrityProjection {
        schema_version: 1,
        read_only: true,
        observed_at_unix_ms,
        run_id: run.run_id,
        task_kind: run.task_kind,
        period_key: run.period_key,
        route: run.route,
        source_manifest_sha256: run.source_manifest_sha256,
        source_fingerprint_sha256: run.source_fingerprint_sha256,
        current_m01_watermark,
        period_head,
        commit_receipts,
        source_activation,
        organizer_marker,
    })
}

/// Read the current authenticated owner's global M01 watermark without
/// selecting a run or exposing memory content.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum AuditArchiveCommand {
    Candidates { after_sequence: u64, limit: u32 },
    Copy { information_id: String },
    Read { information_id: String, payload_kind: AuditArchivePayloadKind, offset: u64, max_bytes: u32 },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AuditArchivePayloadKind { Channel, Final, JournalReceipt, M01 }

fn audit_archive_authorization(
    store: &PostgresXingshiFormalStore, beichen: &DesktopBeichenState,
    person_id: &str, workspace_id: &str, information_id: &str,
) -> Result<(yichen_xingshi_runtime::AuditOnlyConsumptionReadbackReceipt, String), &'static str> {
    if information_id.is_empty() || information_id.len() > 512 { return Err("audit_archive.request_invalid"); }
    let source = beichen.xingshi_audit_archive(&ipc::fresh_trace()?, person_id, workspace_id,
        &json!({"action":"describe", "information_id":information_id}))?;
    let entry: FormalMemoryM01PageEntry = serde_json::from_value(
        source.get("entry").cloned().ok_or("audit_archive.source_unavailable")?
    ).map_err(|_| "audit_archive.source_unavailable")?;
    if entry.information_id != information_id { return Err("audit_archive.source_binding"); }
    let consumed = store.audit_only_consumption_readback(workspace_id, &entry)
        .map_err(|_| "audit_archive.consume_readback_failed")?.ok_or("audit_archive.not_consumed")?;
    let run = store.get_run_by_job_id(&consumed.audit_job_id)
        .map_err(|_| "audit_archive.completion_unavailable")?.ok_or("audit_archive.not_completed")?;
    // This existing reader verifies the actual job owner, queue/run state and
    // immutable success receipt. Event actor/metadata strings cannot authorize.
    let (run, job, completed) = store.get_run_completion(workspace_id, person_id, &run.run_id)
        .map_err(|_| "audit_archive.completion_unavailable")?.ok_or("audit_archive.not_completed")?;
    if !matches!(run.status, yichen_xingshi_runtime::FormalRunStatus::Completed
        | yichen_xingshi_runtime::FormalRunStatus::CompletedNoop)
        || job.state != yichen_contracts::JobState::Succeeded || run.job_id != consumed.audit_job_id
        || run.error_code.is_some() { return Err("audit_archive.not_completed"); }
    let completed = completed.ok_or("audit_archive.not_completed")?;
    Ok((consumed, completed.receipt_id))
}

pub(crate) fn audit_archive_for_authenticated_owner(
    app: &AppHandle, request: AuditArchiveCommand,
) -> Result<Value, &'static str> {
    let state = app.state::<DesktopXingshiFormalState>();
    let _operation = state.begin_online_operation()?;
    let identity = app.state::<DesktopIdentityState>();
    let person_id = identity.authenticated_person_id()?.ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(app, &person_id)?;
    crate::ensure_authenticated_resource_store(app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let store = postgres.xingshi_formal()?;
    let beichen = app.state::<DesktopBeichenState>();
    let initial_scope = beichen.xingshi_formal_memory_source_scope()?;
    if initial_scope.0 != person_id { return Err("audit_archive.scope_mismatch"); }
    let result = match request {
        AuditArchiveCommand::Candidates { after_sequence, limit } => {
            let candidates = store.audit_only_origin_candidates(&workspace_id, after_sequence, limit)
                .map_err(|_| "audit_archive.request_or_source_invalid")?;
            let next = candidates.last().map_or(after_sequence, |item| item.origin_m01_seq);
            let may_have_more = candidates.len() == limit as usize;
            let rows = candidates.iter().map(|item| {
                match audit_archive_authorization(&store, &beichen, &person_id, &workspace_id, &item.information_id) {
                    Ok(_) => json!({"information_id":item.information_id, "origin_m01_seq":item.origin_m01_seq, "copy_eligible":true}),
                    Err(code) => json!({"information_id":item.information_id, "origin_m01_seq":item.origin_m01_seq,
                        "copy_eligible":false, "reason":code}),
                }
            }).collect::<Vec<_>>();
            json!({"schema_version":1, "candidates":rows, "next_after_sequence":next,
                "page_may_have_more":may_have_more, "copy_only":true, "delete_permission":false, "reference_safety":"hold"})
        }
        command => {
            let information_id = match &command {
                AuditArchiveCommand::Copy { information_id } => information_id,
                AuditArchiveCommand::Read { information_id, max_bytes, .. } if (4..=65536).contains(max_bytes) => information_id,
                _ => return Err("audit_archive.request_invalid"),
            };
            let (consumed, completion_receipt_id) = audit_archive_authorization(
                &store, &beichen, &person_id, &workspace_id, information_id)?;
            let mut body = serde_json::to_value(&command).map_err(|_| "audit_archive.request_invalid")?;
            body["consumption_receipt"] = serde_json::to_value(consumed).map_err(|_| "audit_archive.request_invalid")?;
            body["completion_receipt_id"] = json!(completion_receipt_id);
            beichen.xingshi_audit_archive(&ipc::fresh_trace()?, &person_id, &workspace_id, &body)?
        }
    };
    if identity.authenticated_person_id()? != Some(person_id.clone())
        || crate::authenticated_workspace_database_key_for_person(app, &person_id)? != workspace_id
        || beichen.xingshi_formal_memory_source_scope()? != initial_scope { return Err("identity.session_changed"); }
    Ok(result)
}

pub(crate) fn xingshi_m01_watermark_for_authenticated_owner(
    app: &AppHandle,
) -> Result<XingshiM01WatermarkProjection, &'static str> {
    let state = app.state::<DesktopXingshiFormalState>();
    let _operation = state.begin_online_operation()?;
    let identity = app.state::<DesktopIdentityState>();
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(app, &person_id)?;
    crate::ensure_authenticated_resource_store(app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let watermark = postgres
        .xingshi_formal()?
        .formal_memory_m01_watermark(&workspace_id)
        .map_err(|_| "xingshi.formal_integrity_unavailable")?;
    let observed_at_unix_ms = ipc::unix_time_ms()?;
    if identity.authenticated_person_id()? != Some(person_id.clone())
        || crate::authenticated_workspace_database_key_for_person(app, &person_id)? != workspace_id
    {
        return Err("identity.session_changed");
    }
    Ok(XingshiM01WatermarkProjection {
        schema_version: 1,
        read_only: true,
        observed_at_unix_ms,
        watermark,
    })
}

#[tauri::command]
pub(crate) fn xingshi_formal_get(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiFormalGetRequest>,
) -> Result<CommandResponseEnvelope<XingshiFormalGetResult>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.get")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let run = postgres
        .xingshi_formal()?
        .get_run(&request.payload.run_id)
        .map_err(|_| "xingshi.formal_database_unavailable")?
        .ok_or("xingshi.formal_run_not_found")?;
    if run.workspace_id != workspace_id {
        return Err("xingshi.formal_run_not_found");
    }
    let job = postgres
        .jobs()?
        .get(&run.job_id)
        .map_err(|_| "xingshi.formal_job_read_failed")?;
    CommandResponseEnvelope::succeeded(
        trace,
        request.command_id,
        XingshiFormalGetResult { run, job },
    )
    .map_err(|_| "desktop.response_envelope_unavailable")
}

fn valid_formal_failure_diagnostic_projection(
    value: &XingshiFormalFailureDiagnosticProjection,
) -> bool {
    const STATUSES: [&str; 8] = [
        "queued",
        "running",
        "waiting_for_input",
        "waiting_for_confirmation",
        "completed",
        "failed",
        "cancelled",
        "timed_out",
    ];
    const LEGACY_CODES: [&str; 14] = [
        "MANAGER-001",
        "MANAGER-002",
        "MANAGER-003",
        "MSG-001",
        "MSG-002",
        "QUEUE-002",
        "QUEUE-003",
        "REMOTE-001",
        "REMOTE-002",
        "REMOTE-003",
        "REMOTE-004",
        "REMOTE-005",
        "REMOTE-006",
        "TASK-CANCELLED",
    ];
    let valid_typed_terminal = |typed: &XingshiFormalTypedTerminalDiagnostic| {
        let expected_module = typed.error_code.split_once('-').map(|(module, _)| module);
        typed.schema_version == 1
            && typed.source == "llm_terminal_event_v1"
            && LEGACY_CODES.contains(&typed.error_code.as_str())
            && ["MANAGER", "MSG", "QUEUE", "REMOTE", "TASK"].contains(&typed.error_module.as_str())
            && expected_module == Some(typed.error_module.as_str())
            && (1..=100).contains(&typed.llm_attempt)
            && typed.timeout_subtype.as_deref().is_none_or(|subtype| {
                typed.error_code == "QUEUE-003"
                    && matches!(
                        subtype,
                        "connect" | "read" | "write" | "pool" | "unknown" | "total_budget"
                    )
            })
            && typed
                .queue_milliseconds
                .is_none_or(|value| value <= 86_400_000)
            && typed
                .total_milliseconds
                .is_none_or(|value| value <= 86_400_000)
    };
    if value.schema_version != 1
        || !value.read_only
        || !STATUSES.contains(&value.beichen_status.as_str())
        || value.outer_error_code.as_deref().is_some_and(|code| {
            !matches!(
                code,
                "HUB-AGENT-ACTIVE-TIME-EXCEEDED"
                    | "HUB-AGENT-MODEL-BUDGET-EXCEEDED"
                    | "HUB-AGENT-MODEL-FAILED"
                    | "HUB-AGENT-MODEL-INVOCATION-UNCERTAIN"
                    | "HUB-AGENT-PROTOCOL-INVALID"
                    | "HUB-AGENT-TOOL-BUDGET-EXCEEDED"
                    | "HUB-AGENT-TOOL-FAILURE-LIMIT"
                    | "HUB-AGENT-TRANSCRIPT-LIMIT"
                    | "HUB-INPUT-QUEUE-FULL"
                    | "HUB-LLM-CORE-RESTARTED"
                    | "HUB-LLM-GATEWAY-NOT-RUNNING"
                    | "HUB-LLM-GATEWAY-STOPPED"
                    | "HUB-LLM-INVOCATION-TIMEOUT"
                    | "HUB-LLM-ROUTER-FAILED"
                    | "HUB-LLM-SUBMIT-FAILED"
                    | "HUB-PROCESSOR-FAILED"
                    | "HUB-RESPONSE-OUTBOX-WRITE-FAILED"
                    | "HUB-RESPONSE-QUEUE-FULL"
                    | "HUB-RUNTIME-DEGRADED-INGRESS-DENIED"
                    | "HUB-RUNTIME-NOT-RUNNING"
            )
        })
        || ![
            "typed_terminal_event_v1",
            "legacy_runner_prefix_v1",
            "legacy_untyped_unavailable",
            "not_applicable",
        ]
        .contains(&value.detail_source.as_str())
    {
        return false;
    }
    match (
        value.detail_source.as_str(),
        value.typed_terminal.as_ref(),
        value.legacy_terminal_error_code.as_deref(),
    ) {
        ("typed_terminal_event_v1", Some(typed), None) => {
            value.beichen_status == "failed"
                && value.outer_error_code.as_deref() == Some("HUB-AGENT-MODEL-FAILED")
                && valid_typed_terminal(typed)
        }
        ("legacy_runner_prefix_v1", None, Some(code)) => {
            value.beichen_status == "failed"
                && value.outer_error_code.as_deref() == Some("HUB-AGENT-MODEL-FAILED")
                && LEGACY_CODES.contains(&code)
        }
        ("legacy_untyped_unavailable", None, None) => {
            value.beichen_status == "failed"
                && value.outer_error_code.as_deref() == Some("HUB-AGENT-MODEL-FAILED")
        }
        ("not_applicable", None, None) => true,
        _ => false,
    }
}

/// Read one historical model-failure cause without polling, claiming, ACKing,
/// repairing checkpoints, or starting either storage or Beichen.
pub(crate) fn xingshi_formal_failure_diagnostic_for_authenticated_owner(
    app: &AppHandle,
    run_id: &str,
) -> Result<XingshiFormalFailureDiagnosticProjection, &'static str> {
    let state = app.state::<DesktopXingshiFormalState>();
    let _operation = state
        .begin_online_operation()
        .map_err(|_| "xingshi.formal_failure_diagnostic_admission_unavailable")?;
    let identity = app.state::<DesktopIdentityState>();
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    let formal_store = postgres
        .xingshi_formal_if_initialized()
        .map_err(|_| "xingshi.formal_failure_diagnostic_store_unavailable")?;
    let run = formal_store
        .get_run(run_id)
        .map_err(|_| "xingshi.formal_failure_diagnostic_run_read_failed")?
        .filter(|run| run.workspace_id == workspace_id)
        .ok_or("xingshi.formal_failure_diagnostic_run_not_found")?;
    let job = postgres
        .jobs()
        .map_err(|_| "xingshi.formal_failure_diagnostic_queue_unavailable")?
        .get(&run.job_id)
        .map_err(|_| "xingshi.formal_failure_diagnostic_queue_read_failed")?
        .filter(|job| {
            job.job_id == run.job_id
                && job.workspace_id == workspace_id
                && job.created_by == person_id
                && job.job_type.starts_with("xingshi.formal.")
        })
        .ok_or("xingshi.formal_failure_diagnostic_queue_binding_invalid")?;
    if matches!(run.status, FormalRunStatus::Completed | FormalRunStatus::CompletedNoop) {
        if identity.authenticated_person_id()?.as_deref() != Some(person_id.as_str())
            || crate::authenticated_workspace_database_key_for_person(app, &person_id)? != workspace_id
        {
            return Err("identity.session_changed");
        }
        return Err("xingshi.formal_failure_diagnostic_not_applicable");
    }
    let checkpoint = state
        .artifact_store
        .inspect_checkpoint_read_only(&run.run_id)
        .map_err(|error| match error {
            "xingshi.formal_checkpoint_invalid" => "xingshi.formal_failure_diagnostic_checkpoint_invalid",
            _ => "xingshi.formal_failure_diagnostic_checkpoint_unavailable",
        })?;
    if identity.authenticated_person_id()?.as_deref() != Some(person_id.as_str())
        || crate::authenticated_workspace_database_key_for_person(app, &person_id)? != workspace_id
    {
        return Err("identity.session_changed");
    }
    let job_ref = formal_failure_diagnostic_ticket(&checkpoint, &run, &job)?;
    let request = SidecarFormalFailureDiagnosticRequest {
        job_ref,
        workspace_id: workspace_id.clone(),
        actor_id: job.created_by.clone(),
    };
    let cancellation = AtomicBool::new(false);
    let diagnostic = app
        .state::<DesktopBeichenState>()
        .xingshi_formal_failure_diagnostic(&job.trace, &request, &cancellation)
        .map_err(|error| match error.code.as_str() {
            "beichen.request_owner_mismatch" => "identity.session_changed",
            "xingshi.formal_response_invalid" => "xingshi.formal_failure_diagnostic_projection_invalid",
            "beichen.read_diagnostics_busy" => "xingshi.formal_failure_diagnostic_sidecar_busy",
            "beichen.not_running" | "beichen.identity_not_bound" => "xingshi.formal_failure_diagnostic_sidecar_not_ready",
            _ => "xingshi.formal_failure_diagnostic_sidecar_rpc_failed",
        })?;
    if identity.authenticated_person_id()? != Some(person_id.clone())
        || crate::authenticated_workspace_database_key_for_person(app, &person_id)? != workspace_id
    {
        return Err("identity.session_changed");
    }
    if !valid_formal_failure_diagnostic_projection(&diagnostic) {
        return Err("xingshi.formal_failure_diagnostic_projection_invalid");
    }
    Ok(diagnostic)
}

fn completed_cognition_run(run: &FormalRunRecord) -> bool {
    run.task_kind == FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        && matches!(run.status, FormalRunStatus::Completed | FormalRunStatus::CompletedNoop)
}

fn formal_chain_completion_ready(run: &FormalRunRecord, job: &JobRecord, receipt_present: bool) -> bool {
    matches!(run.status, FormalRunStatus::Completed | FormalRunStatus::CompletedNoop)
        && job.state == JobState::Succeeded && receipt_present
}

fn cancel_unfinished_cognition_run(
    run: &FormalRunRecord,
    cancel: impl FnOnce() -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    if completed_cognition_run(run) { Ok(()) } else { cancel() }
}

fn cognition_followup_job_retryable(job: &JobRecord) -> bool {
    use yichen_contracts::{JobStepReplayPolicy, JobStepState};
    if job.state != JobState::Failed || job.current_step_id.is_some()
        || job.cancellation.is_some() || job.steps.len() != 5
        || job.error.as_ref().is_none_or(|error| !matches!(error.retryability,
            Retryability::Automatic | Retryability::Manual | Retryability::AfterCondition))
    {
        return false;
    }
    let (last, earlier) = job.steps.split_last().expect("five steps checked");
    last.step_id == "05-finalize" && last.operation == "xingshi.formal.finalize"
        && last.state == JobStepState::Failed && last.attempt > 0 && last.attempt < 100
        && last.replay_policy == JobStepReplayPolicy::Idempotent
        && last.error.as_ref().is_some_and(|error| Some(error.retryability)
            == job.error.as_ref().map(|error| error.retryability))
        && earlier.iter().all(|step| step.state == JobStepState::Succeeded)
}

#[tauri::command]
pub(crate) fn xingshi_formal_followup_retry(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiFormalCancelRequest>,
) -> Result<CommandResponseEnvelope<JobRecord>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.followup_retry")?;
    let _operation = state.begin_online_operation()?;
    if !app.state::<DesktopModeState>().personal_beichen_available()? {
        return Err("beichen.personal_mode_required");
    }
    let person_id = identity.authenticated_person_id()?.ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    let store = postgres.xingshi_formal_if_initialized()?;
    let run = store.get_run_by_job_id(&request.payload.job_id)
        .map_err(|_| "xingshi.formal_database_unavailable")?
        .filter(|run| run.workspace_id == workspace_id && completed_cognition_run(run))
        .ok_or("xingshi.formal_followup_retry_rejected")?;
    let (_, job, receipt) = store.get_run_completion(&workspace_id, &person_id, &run.run_id)
        .map_err(|_| "xingshi.formal_followup_completion_unconfirmed")?
        .ok_or("xingshi.formal_followup_completion_unconfirmed")?;
    if receipt.is_none() || job.revision != request.payload.expected_revision
        || !cognition_followup_job_retryable(&job)
    {
        return Err("xingshi.formal_followup_retry_rejected");
    }
    if identity.authenticated_person_id()?.as_deref() != Some(person_id.as_str())
        || crate::authenticated_workspace_database_key_for_person(&app, &person_id)? != workspace_id
    {
        return Err("identity.session_changed");
    }
    let retried = postgres.jobs()?.retry_failed_xingshi_formal(&job.job_id, job.revision, ipc::unix_time_ms()?)
        .map_err(|_| "xingshi.formal_followup_retry_rejected")?;
    state.wake();
    CommandResponseEnvelope::succeeded(trace, request.command_id, retried)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

/// All desktop cancel commands use the same evidence check. Do not hold a
/// queue transaction while reading the owner's database or its checkpoint;
/// request_cancel still compares this exact revision under its row lock.
pub(crate) fn require_formal_cancel_evidence(
    app: &AppHandle,
    queue: &PostgresJobQueue,
    job_id: &str,
    revision: u64,
) -> Result<(), &'static str> {
    let Some(job) = queue.get(job_id).map_err(|_| "job.storage_unavailable")? else {
        return Ok(());
    };
    if job.revision != revision || !job.job_type.starts_with("xingshi.formal.")
        || !model_dispatch::needs_accounting(&job)
    {
        return Ok(());
    }
    if yichen_jobs::has_pending_effect_dispatch(&job) {
        // A live submission must still be able to record a cancellation
        // request. Its dispatch fence prevents pretending it has stopped.
        return Ok(());
    }
    let store = app.state::<DesktopPostgresState>().xingshi_formal_if_initialized()?;
    let run = store.get_run_by_job_id(job_id)
        .map_err(|_| "xingshi.formal_database_unavailable")?
        .ok_or("xingshi.formal_run_not_found")?;
    let state = app.state::<DesktopXingshiFormalState>();
    model_dispatch::require_accounted(&job, &store, &state.artifact_store, &run)
}

#[tauri::command]
pub(crate) fn xingshi_formal_cancel(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiFormalState>,
    request: CommandEnvelope<XingshiFormalCancelRequest>,
) -> Result<CommandResponseEnvelope<JobRecord>, &'static str> {
    let trace = validate_formal_command(&request, "xingshi.formal.cancel")?;
    let _operation = state.begin_online_operation()?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let queue = postgres.jobs()?;
    let current = queue
        .get(&request.payload.job_id)
        .map_err(|_| "xingshi.formal_job_read_failed")?
        .ok_or("xingshi.formal_job_not_found")?;
    if current.workspace_id != workspace_id || !current.job_type.starts_with("xingshi.formal.") {
        return Err("xingshi.formal_job_not_found");
    }
    let store = postgres.xingshi_formal()?;
    let run = store
        .get_run_by_job_id(&request.payload.job_id)
        .map_err(|_| "xingshi.formal_database_unavailable")?
        .ok_or("xingshi.formal_run_not_found")?;
    if run.workspace_id != workspace_id {
        return Err("xingshi.formal_run_not_found");
    }
    if current.revision == request.payload.expected_revision && !yichen_jobs::has_pending_effect_dispatch(&current) {
        model_dispatch::require_accounted(&current, &store, &state.artifact_store, &run)?;
    }
    let now_unix_ms = ipc::unix_time_ms()?;
    if current.state == JobState::Failed {
        if run.task_kind != FormalTaskKind::MonthlyBackup
            && matches!(run.status, FormalRunStatus::Completed | FormalRunStatus::CompletedNoop) {
            if current.revision != request.payload.expected_revision {
                return Err("xingshi.formal.cancel_revision_conflict");
            }
            // A failed tail is already stopped. Preserve both the successful
            // cognition receipt and the actual failed queue history.
            return CommandResponseEnvelope::succeeded(trace, request.command_id, current)
                .map_err(|_| "desktop.response_envelope_unavailable");
        }
        let cancelled_run = store
            .cancel_failed_job_run(
                &run.run_id,
                request.payload.expected_revision,
                "xingshi.formal.cancel.user",
                now_unix_ms.max(run.updated_at_unix_ms),
            )
            .map_err(|_| "xingshi.formal_job_cancel_failed")?;
        settle_terminal_organizer_plan(
            &store,
            &cancelled_run,
            "xingshi.formal.cancel.user",
            now_unix_ms.max(cancelled_run.updated_at_unix_ms),
        )?;
        state.wake();
        // The failed attempt remains failed in the job history; its formal
        // period is now cancelled and can be claimed with a fresh source.
        return CommandResponseEnvelope::succeeded(trace, request.command_id, current)
            .map_err(|_| "desktop.response_envelope_unavailable");
    }
    let cancelled = queue
        .request_cancel(
            &request.payload.job_id,
            request.payload.expected_revision,
            JobCancellation {
                requested_by: person_id,
                requested_at_unix_ms: now_unix_ms,
                reason_key: Some("xingshi.formal.cancel.user".to_owned()),
            },
            now_unix_ms,
        )
        .map_err(|error| match error.kind() {
            JobQueueErrorKind::RevisionConflict => "xingshi.formal.cancel_revision_conflict",
            JobQueueErrorKind::InvalidTransition => "xingshi.formal.cancel_not_active",
            _ => "xingshi.formal_job_cancel_failed",
        })?;
    if cancelled.state == JobState::Cancelled {
        cancel_formal_run_for_job(
            &app,
            &request.payload.job_id,
            "xingshi.formal.cancel.user",
            now_unix_ms,
        )?;
    }
    state.wake();
    CommandResponseEnvelope::succeeded(trace, request.command_id, cancelled)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn cancel_formal_run_for_job<R: Runtime>(
    app: &AppHandle<R>,
    job_id: &str,
    reason: &str,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    let store = app.state::<DesktopPostgresState>().xingshi_formal()?;
    let run = store
        .get_run_by_job_id(job_id)
        .map_err(|_| "xingshi.formal_database_unavailable")?
        .ok_or("xingshi.formal_run_not_found")?;
    if run.task_kind != FormalTaskKind::MonthlyBackup
        && matches!(run.status, FormalRunStatus::Completed | FormalRunStatus::CompletedNoop) {
        return Ok(());
    }
    let queue = app.state::<DesktopPostgresState>().jobs()?;
    let job = queue.get(job_id).map_err(|_| "xingshi.formal_job_read_failed")?
        .ok_or("xingshi.formal_job_not_found")?;
    if run.status == FormalRunStatus::Cancelled && run.error_code.as_deref() == Some(reason) {
        observe_formal_model_cancellation(app, &run, &job, now_unix_ms);
        return settle_terminal_organizer_plan(
            &store,
            &run,
            reason,
            now_unix_ms.max(run.updated_at_unix_ms),
        );
    }
    // Completed business results were handled above. Only unfinished work can
    // be abandoned; the queue has already revoked further publication.
    model_dispatch::require_accounted(&job, &store,
        &app.state::<DesktopXingshiFormalState>().artifact_store, &run)?;
    cancel_unfinished_cognition_run(&run, || {
        let cancelled_run = store
            .cancel_run(&run.run_id, reason, now_unix_ms.max(run.updated_at_unix_ms))
            .map_err(|_| "xingshi.formal_run_cancel_failed")?;
        observe_formal_model_cancellation(app, &cancelled_run, &job, now_unix_ms);
        settle_terminal_organizer_plan(&store, &cancelled_run, reason,
            now_unix_ms.max(cancelled_run.updated_at_unix_ms))
    })
}

fn observe_formal_model_cancellation<R: Runtime>(
    app: &AppHandle<R>, run: &FormalRunRecord, job: &JobRecord, now_unix_ms: u64,
) {
    let state = app.state::<DesktopXingshiFormalState>();
    let beichen = app.state::<DesktopBeichenState>();
    if let Err(code) = record_formal_model_cancellation(
        &state.artifact_store, run, job, now_unix_ms,
        |ticket| beichen.xingshi_formal_cancel(&job.trace, ticket, false, &AtomicBool::new(false))
            .map(|receipt| receipt.state).map_err(|failure| failure.code),
    ) {
        // Publication is already fenced by the cancelled queue/run. Remote
        // execution or effects may remain unknown; retain every recovery root.
        eprintln!("YICHEN-XINGSHI-CANCEL-UNCONFIRMED:{}:{code}", run.run_id);
    }
}

fn record_formal_model_cancellation(
    artifacts: &FormalHostArtifactStore, run: &FormalRunRecord, job: &JobRecord, now_unix_ms: u64,
    mut cancel: impl FnMut(&SidecarFormalJobRef) -> Result<String, String>,
) -> Result<(), &'static str> {
    if run.status != FormalRunStatus::Cancelled || job.state != JobState::Cancelled
        || run.job_id != job.job_id || run.workspace_id != job.workspace_id {
        return Err("xingshi.formal.model_cancellation_scope_mismatch");
    }
    if !job.steps.iter().any(|step| FORMAL_MODEL_OPERATIONS.contains(&step.operation.as_str()) && step.attempt > 0) {
        return Ok(());
    }
    let mut checkpoint = artifacts.inspect_checkpoint_read_only(&run.run_id)?;
    let tickets = recovery_model_tickets(&checkpoint, run, job)?;
    let mut changed = false;
    let mut unconfirmed = false;
    for ticket in tickets {
        if checkpoint.model_cancellation_observations.get(&ticket.beichen_run_id)
            .is_some_and(|observation| formal_model_cancellation_terminal(&observation.state)) {
            continue;
        }
        let (state, error_code) = match cancel(&ticket) {
            Ok(state) if formal_model_cancellation_terminal(&state) => (state, None),
            Ok(_) => { unconfirmed = true; ("unconfirmed".to_owned(), Some("xingshi.formal.model_cancellation_unconfirmed".to_owned())) }
            Err(code) => {
                unconfirmed = true;
                let code = if code.len() <= 160 && !code.is_empty()
                    && code.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte)) {
                    code
                } else { "xingshi.formal.model_cancellation_unconfirmed".to_owned() };
                ("unconfirmed".to_owned(), Some(code))
            }
        };
        let previous = checkpoint.model_cancellation_observations.get(&ticket.beichen_run_id);
        if previous.is_none_or(|previous| previous.state != state || previous.error_code != error_code) {
            checkpoint.model_cancellation_observations.insert(ticket.beichen_run_id.clone(),
                FormalModelCancellationObservation { state, error_code, observed_at_unix_ms: now_unix_ms });
            changed = true;
        }
    }
    if changed { artifacts.save_checkpoint(&mut checkpoint)?; }
    if unconfirmed { Err("xingshi.formal.model_cancellation_unconfirmed") } else { Ok(()) }
}

fn formal_model_cancellation_terminal(state: &str) -> bool {
    matches!(state, "cancelled" | "completed" | "succeeded" | "failed" | "timed_out")
}

fn settle_terminal_organizer_plan(
    store: &PostgresXingshiFormalStore,
    run: &FormalRunRecord,
    fallback_error_code: &str,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    if !matches!(
        run.status,
        FormalRunStatus::Blocked | FormalRunStatus::Failed | FormalRunStatus::Cancelled
    ) {
        return Ok(());
    }
    store
        .settle_formal_organizer_plan(SettleFormalOrganizerPlanRequest {
            workspace_id: run.workspace_id.clone(),
            run_id: run.run_id.clone(),
            status: run.status,
            error_code: run
                .error_code
                .clone()
                .unwrap_or_else(|| fallback_error_code.to_owned()),
            settled_at_unix_ms: now_unix_ms.max(run.updated_at_unix_ms),
        })
        .map(|_| ())
        .map_err(|_| "xingshi.organizer_terminal_settle_failed")
}

fn run_formal_supervisor(
    app: &AppHandle,
    signal: &Arc<(Mutex<u64>, Condvar)>,
    supervisor_generation: u64,
) {
    let mut cadence = maintenance::MaintenanceCadence::default();
    loop {
        let state = app.state::<DesktopXingshiFormalState>();
        if state
            .ensure_supervisor_pass_current(supervisor_generation)
            .is_err()
        {
            break;
        }
        let now = ipc::unix_time_ms().unwrap_or(1);
        if let Ok(mut inner) = state.inner.lock() {
            inner.health.scheduler_alive = true;
            inner.health.supervisor_heartbeat_unix_ms = Some(now);
        }
        let operation = match state.begin_online_operation() {
            Ok(operation) => operation,
            Err(_) if state.ensure_supervisor_pass_current(supervisor_generation).is_err() => break,
            Err(error) => {
                if let Ok(mut inner) = state.inner.lock() {
                    inner.health.last_error_code = Some(error.to_owned());
                    inner.health.blocked_reason = Some(error.to_owned());
                }
                wait_for_supervisor_signal(signal, &state.supervisor_shutdown, SUPERVISOR_INTERVAL);
                continue;
            }
        };
        state.clear_supervisor_stage();
        let reconciliation = reconcile_formal_runtime(app, now, supervisor_generation, &mut cadence);
        if reconciliation.is_ok() {
            state.clear_supervisor_stage();
        }
        if state
            .ensure_supervisor_pass_current(supervisor_generation)
            .is_err()
        {
            drop(operation);
            break;
        }
        match reconciliation {
            Ok(None) => {
                if let Ok(mut inner) = state.inner.lock() {
                    inner.health.last_success_unix_ms = Some(now);
                }
            }
            Ok(Some(code)) => {
                if let Ok(mut inner) = state.inner.lock() {
                    inner.health.last_error_code = Some(code.to_owned());
                    inner.health.blocked_reason.get_or_insert_with(|| code.to_owned());
                }
            }
            Err(error) if formal_supervisor_error_is_deferred(error) => {
                if let Ok(mut inner) = state.inner.lock() {
                    inner.health.runtime_ready = false;
                    inner.health.postgres_ready = false;
                    inner.health.blocked_reason = Some(error.to_owned());
                }
                drop(operation);
                wait_for_supervisor_signal(signal, &state.supervisor_shutdown, SUPERVISOR_INTERVAL);
                continue;
            }
            Err(error) => {
                if formal_supervisor_error_stops_worker(error) {
                    if let Ok(inner) = state.inner.try_lock()
                        && let Some(active) = inner.active.as_ref()
                    {
                        active.debug_sink.record("supervisor_stop", None, error);
                    }
                    state.stop_active();
                }
                if state.ensure_supervisor_pass_current(supervisor_generation).is_err() {
                    drop(operation);
                    break;
                }
                if error == "xingshi.formal_quarantined" {
                    let beichen = app.state::<DesktopBeichenState>();
                    beichen.detach_xingshi_cognition_reader();
                    // The cognition reader owns the stale formal-store Arc and
                    // must be removed immediately. Keep the stateless formal
                    // gateway attached: the next activity needs its typed
                    // `formal_quarantined` result to arm the existing recovery
                    // cache, and Beichen still needs the basic-store probe and
                    // recovery operations while normal lifecycle remains up.
                }
                if let Ok(mut inner) = state.inner.lock() {
                    inner.health.last_error_code = Some(error.to_owned());
                    inner.health.blocked_reason = Some(error.to_owned());
                    inner.health.supervisor_heartbeat_unix_ms = Some(now);
                    inner.health.scheduler_alive = true;
                }
            }
        }
        drop(operation);
        if state
            .ensure_supervisor_pass_current(supervisor_generation)
            .is_err()
        {
            break;
        }
        let _ = report_formal_health_to_beichen(app, &state, now, supervisor_generation);
        wait_for_supervisor_signal(signal, &state.supervisor_shutdown, SUPERVISOR_INTERVAL);
    }
}

fn formal_supervisor_error_stops_worker(error: &str) -> bool {
    // A reading fence can win after M01 acquired its short write lease. This
    // postpones ingestion, not the independent job heartbeat or model receipt.
    error != "xingshi.formal_memory_write_lease_contended"
        && !formal_supervisor_error_is_deferred(error)
}

fn formal_supervisor_error_is_deferred(error: &str) -> bool {
    error == "resource.database_index.admission_busy" || formal_beichen_observation_deferred(error)
}

fn formal_beichen_observation_deferred(error: &str) -> bool {
    matches!(
        error,
        "beichen.formal_supervisor_busy"
            | "beichen.background_request_busy"
            | "beichen.llm_role_status_busy"
            | "beichen.request_timed_out"
    )
}

#[cfg(test)]
fn run_formal_supervisor_lifecycle_test<R: Runtime>(
    app: &AppHandle<R>,
    signal: &Arc<(Mutex<u64>, Condvar)>,
    supervisor_generation: u64,
) {
    loop {
        let state = app.state::<DesktopXingshiFormalState>();
        if state
            .ensure_supervisor_generation(supervisor_generation)
            .is_err()
            || state.supervisor_shutdown.load(Ordering::Acquire)
        {
            break;
        }
        if let Ok(mut inner) = state.inner.lock() {
            inner.health.scheduler_alive = true;
            inner.health.supervisor_heartbeat_unix_ms = Some(ipc::unix_time_ms().unwrap_or(1));
        }
        wait_for_supervisor_signal(signal, &state.supervisor_shutdown, SUPERVISOR_INTERVAL);
    }
}

fn report_formal_health_to_beichen<R: Runtime>(
    app: &AppHandle<R>,
    state: &DesktopXingshiFormalState,
    now_unix_ms: u64,
    supervisor_generation: u64,
) -> Result<(), &'static str> {
    state.ensure_supervisor_pass_current(supervisor_generation)?;
    let snapshot = state.health(now_unix_ms)?;
    let degraded_runtime =
        snapshot.failed_runs > 0 || snapshot.blocked_runs > 0 || snapshot.last_error_code.is_some();
    let stopped = snapshot.blocked_reason.as_deref() == Some("xingshi.formal_runtime_stopped");
    let starting =
        snapshot.last_success_unix_ms.is_none() && snapshot.last_error_code.is_none() && !stopped;
    let status = |ready: bool, component_degraded: bool| {
        if ready {
            if component_degraded {
                XingshiFormalComponentStatus::Degraded
            } else {
                XingshiFormalComponentStatus::Healthy
            }
        } else if stopped {
            XingshiFormalComponentStatus::Stopped
        } else if starting {
            XingshiFormalComponentStatus::Starting
        } else {
            XingshiFormalComponentStatus::Failed
        }
    };
    let observed_at_unix_ms = next_formal_health_observation(now_unix_ms);
    let debug_sink = state.inner.lock().ok().and_then(|inner| {
        inner
            .active
            .as_ref()
            .map(|active| Arc::clone(&active.debug_sink))
    });
    let request = XingshiFormalHealthUpdateRequest {
        schema_version: 1,
        reporter_id: "yichen.desktop.xingshi_formal".to_owned(),
        observed_at_unix_ms,
        ttl_seconds: 60,
        runtime_ready: snapshot.runtime_ready,
        worker_alive: snapshot.worker_alive,
        scheduler_alive: snapshot.scheduler_alive,
        postgres_ready: snapshot.postgres_ready,
        analysis_ready: snapshot.beichen_analysis_ready,
        backup_ready: snapshot.backup_ready,
        analysis_tasks_ready: snapshot.analysis_tasks_ready,
        runtime_status: status(snapshot.runtime_ready, degraded_runtime),
        worker_status: status(snapshot.worker_alive, degraded_runtime),
        scheduler_status: status(snapshot.scheduler_alive, false),
        postgres_status: status(snapshot.postgres_ready, false),
        analysis_status: status(snapshot.beichen_analysis_ready, false),
        message: snapshot
            .last_error_code
            .clone()
            .or_else(|| snapshot.blocked_reason.clone()),
        debug_channel: debug_sink.as_ref().and_then(|sink| sink.take_channel()),
    };
    let trace = ipc::fresh_trace()?;
    state.ensure_supervisor_pass_current(supervisor_generation)?;
    let settings = app
        .state::<DesktopBeichenState>()
        .try_xingshi_formal_health_update(&trace, &request, || {
            state.ensure_supervisor_pass_current(supervisor_generation).is_err()
        });
    state.ensure_supervisor_pass_current(supervisor_generation)?;
    if settings.as_ref().err().copied() == Some("beichen.formal_supervisor_busy") {
        return Ok(());
    }
    if let Some(sink) = debug_sink {
        sink.apply_settings(settings.as_ref().ok().copied().flatten());
    }
    settings.map(|_| ())
}

fn next_formal_health_observation(now_unix_ms: u64) -> u64 {
    let mut previous = FORMAL_HEALTH_OBSERVATION_SEQUENCE.load(Ordering::Acquire);
    loop {
        let next = now_unix_ms.max(previous.saturating_add(1));
        match FORMAL_HEALTH_OBSERVATION_SEQUENCE.compare_exchange_weak(
            previous,
            next,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return next,
            Err(observed) => previous = observed,
        }
    }
}

fn wait_for_supervisor_signal(
    signal: &Arc<(Mutex<u64>, Condvar)>,
    shutdown: &AtomicBool,
    timeout: Duration,
) {
    let (lock, wake) = &**signal;
    let observed = lock.lock().unwrap_or_else(|error| error.into_inner());
    let generation = *observed;
    let _ = wake
        .wait_timeout_while(observed, timeout, |current| {
            !shutdown.load(Ordering::Acquire) && *current == generation
        })
        .unwrap_or_else(|error| error.into_inner());
}

fn reconcile_formal_runtime(
    app: &AppHandle,
    now_unix_ms: u64,
    supervisor_generation: u64,
    cadence: &mut maintenance::MaintenanceCadence,
) -> Result<Option<&'static str>, &'static str> {
    let state = app.state::<DesktopXingshiFormalState>();
    state.ensure_supervisor_pass_current(supervisor_generation)?;
    let identity = app.state::<DesktopIdentityState>();
    let Some(session) = identity.authenticated_interconnect_scope()? else {
        state.ensure_supervisor_pass_current(supervisor_generation)?;
        state.stop_active();
        let beichen = app.state::<DesktopBeichenState>();
        beichen.detach_xingshi_cognition_reader();
        return Ok(None);
    };
    let person_id = session.native.owner_person_id.clone();
    if !app
        .state::<DesktopModeState>()
        .personal_beichen_available()?
    {
        state.ensure_supervisor_pass_current(supervisor_generation)?;
        state.stop_active();
        let beichen = app.state::<DesktopBeichenState>();
        beichen.detach_xingshi_cognition_reader();
        return Err("beichen.personal_mode_required");
    }
    let personal_workspace_id = session.native.personal_workspace_id.clone();
    let workspace_id = crate::authenticated_workspace_database_key_for_person(app, &person_id)?;
    state.ensure_supervisor_pass_current(supervisor_generation)?;
    crate::authenticated_resource_store_observation_if_ready(app, &person_id)?;
    state.ensure_supervisor_pass_current(supervisor_generation)?;
    state.mark_supervisor_stage("store_settings");
    let postgres = app.state::<DesktopPostgresState>();
    ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
    let store = postgres.xingshi_formal()?;
    let governance = postgres.governance()?;
    let schedule_probe = postgres.xingshi_schedule_probe()?;
    let beichen = app.state::<DesktopBeichenState>();
    // This supervisor is a passive consumer of Beichen. It may observe the
    // published worker, but must never gain restart or generation authority.
    beichen.ensure_person_ready(&person_id)?;
    state.ensure_supervisor_pass_current(supervisor_generation)?;
    reconcile_beichen_self_identity(
        &state, &identity, &beichen, &store, &person_id, &personal_workspace_id,
        &workspace_id, now_unix_ms, supervisor_generation,
    );
    let (timezone_name, _) =
        reconcile_authoritative_formal_timezone(&store, &schedule_probe, &workspace_id, &beichen)?;
    let settings = sync_formal_settings(&store, &workspace_id, &timezone_name, None, now_unix_ms)?;
    state.ensure_supervisor_pass_current(supervisor_generation)?;
    beichen.attach_xingshi_cognition_reader(
        person_id.clone(),
        personal_workspace_id.clone(),
        workspace_id.clone(),
        Arc::clone(&store),
        state.offline_recovery_gate(),
        state.online_operation_tracker(),
    )?;
    beichen.attach_xingshi_governance_store(governance)?;
    parse_iana_timezone(&settings.timezone_name)?;

    let binding = resolve_formal_runtime_binding(|| resolve_formal_binding(&beichen, &person_id))?;
    state.ensure_supervisor_pass_current(supervisor_generation)?;

    let queue = postgres.jobs()?;
    queue
        .recover_expired(now_unix_ms)
        .map_err(|_| "xingshi.formal_job_recovery_failed")?;
    repair_incomplete_formal_jobs(
        &app,
        &state,
        &store,
        &queue,
        schedule_probe.as_ref(),
        &BasicStoreRecoveryOwner {
            person_id: person_id.clone(),
            personal_workspace_id,
            database_workspace_id: workspace_id.clone(),
        },
        now_unix_ms,
    )?;
    state.ensure_supervisor_pass_current(supervisor_generation)?;

    let needs_start = {
        let inner = state
            .inner
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?;
        let generation = state.hot_reload_generation.load(Ordering::Acquire);
        !inner.active.as_ref().is_some_and(|active| {
            !active.stop.load(Ordering::Acquire)
                && formal_runtime_binding_is_current(
                    &active.person_id,
                    &active.workspace_id,
                    active.generation,
                    &active.binding,
                    &person_id,
                    &workspace_id,
                    generation,
                    &binding,
                )
        })
    };
    if needs_start {
        if !state.stop_active() {
            return Err("xingshi.formal_worker_shutdown_timed_out");
        }
        state.ensure_supervisor_pass_current(supervisor_generation)?;
        start_formal_worker(
            app,
            &state,
            &person_id,
            &workspace_id,
            binding.clone(),
            Arc::clone(&queue),
        )?;
    }
    state.ensure_supervisor_pass_current(supervisor_generation)?;
    state.mark_supervisor_stage("m01_ingest");
    match reconcile_formal_memory_source(&store, &beichen, &workspace_id, now_unix_ms, None)? {
        FormalMemorySourceSyncStatus::CaughtUp => {}
        FormalMemorySourceSyncStatus::CatchUpPending => {
            if let Ok(mut inner) = state.inner.lock() {
                inner.health.blocked_reason =
                    Some("xingshi.formal_memory_source_catch_up_pending".to_owned());
            }
            return Ok(None);
        }
        FormalMemorySourceSyncStatus::ReadingIncrementFenced => {
            if let Ok(mut inner) = state.inner.lock() {
                inner.health.blocked_reason =
                    Some("xingshi.formal_memory_source_reading_fenced".to_owned());
            }
            return Ok(None);
        }
    }
    let require_current = || {
        state.ensure_supervisor_pass_current(supervisor_generation)?;
        identity.check_interconnect_scope(&session)?;
        if !app.state::<DesktopModeState>().personal_beichen_available()? {
            return Err("beichen.personal_mode_required");
        }
        ensure_formal_postgres_workspace(&postgres, &workspace_id)?;
        if !Arc::ptr_eq(&store, &postgres.xingshi_formal()?) {
            return Err("resource.manager_session_interrupted");
        }
        state.ensure_supervisor_pass_current(supervisor_generation)
    };
    let degraded = cadence.run(
        &session.epoch,
        &workspace_id,
        settings.revision,
        Instant::now(),
        |lane| {
            require_current()?;
            state.mark_supervisor_stage(lane.stage());
            match lane {
                maintenance::Lane::History => reconcile_history_maintenance(
                    app, &state, &store, &settings, &workspace_id, now_unix_ms,
                ),
                maintenance::Lane::Organizer => reconcile_due_periods(
                    app, &settings, &binding, &person_id, &workspace_id, now_unix_ms,
                ),
                maintenance::Lane::Recovery => reconcile_backup_recovery(
                    app, &settings, &binding, &person_id, &workspace_id, now_unix_ms,
                ),
            }
        },
    )?;
    require_current()?;
    state.mark_supervisor_stage("runtime_health");
    let runtime_health = store
        .runtime_health(&workspace_id, now_unix_ms)
        .map_err(|_| "xingshi.formal_database_unavailable")?;
    require_current()?;
    if let Ok(mut inner) = state.inner.lock() {
        inner.health.runtime_ready = true;
        inner.health.ready_node_ids = binding.ready_node_ids.clone();
        inner.health.worker_alive = true;
        inner.health.scheduler_alive = true;
        inner.health.postgres_ready = true;
        inner.health.beichen_analysis_ready = binding.analysis_route.is_some();
        apply_runtime_health(&mut inner.health, &runtime_health);
    }
    Ok(degraded)
}

fn apply_runtime_health(health: &mut FormalHealthState, runtime: &FormalRuntimeHealth) {
    health.settings_revision = runtime.settings_revision;
    health.pending_runs = runtime.pending_runs;
    health.running_runs = runtime.running_runs;
    health.blocked_runs = runtime.blocked_runs;
    health.failed_runs = runtime.failed_runs;
    health.oldest_active_updated_at_unix_ms = runtime.oldest_active_updated_at_unix_ms;
    if runtime.failed_runs > 0 {
        health
            .last_error_code
            .get_or_insert_with(|| "xingshi.formal_failed_runs_present".to_owned());
        health.blocked_reason = Some("xingshi.formal_failed_runs_present".to_owned());
    } else if runtime.blocked_runs > 0 {
        health.blocked_reason = Some("xingshi.formal_blocked_runs_present".to_owned());
    } else {
        health.last_error_code = None;
        health.blocked_reason = None;
    }
}

#[allow(clippy::too_many_arguments)]
fn formal_runtime_binding_is_current(
    active_person_id: &str,
    active_workspace_id: &str,
    active_generation: u64,
    active_binding: &FormalBindingSnapshot,
    person_id: &str,
    workspace_id: &str,
    generation: u64,
    binding: &FormalBindingSnapshot,
) -> bool {
    active_person_id == person_id
        && active_workspace_id == workspace_id
        && active_generation == generation
        && active_binding == binding
}

fn resolve_authoritative_formal_timezone(
    beichen: &DesktopBeichenState,
) -> Result<String, &'static str> {
    let trace = ipc::fresh_trace()?;
    let result = beichen.xingshi_formal_time_resolve(&trace, &AtomicBool::new(false))?;
    parse_iana_timezone(&result.timezone_name)?;
    Ok(result.timezone_name)
}

fn update_authoritative_formal_timezone(
    beichen: &DesktopBeichenState,
    timezone_name: &str,
) -> Result<String, &'static str> {
    parse_iana_timezone(timezone_name)?;
    let trace = ipc::fresh_trace()?;
    let result = beichen.xingshi_formal_time_update(
        &trace,
        &XingshiFormalTimeUpdateRequest {
            schema_version: 1,
            timezone_name: timezone_name.to_owned(),
        },
        &AtomicBool::new(false),
    )?;
    parse_iana_timezone(&result.timezone_name)?;
    Ok(result.timezone_name)
}

fn lock_authoritative_formal_timezone(
    beichen: &DesktopBeichenState,
    timezone_name: &str,
) -> Result<String, &'static str> {
    parse_iana_timezone(timezone_name)?;
    let trace = ipc::fresh_trace()?;
    let result = beichen.xingshi_formal_time_lock(
        &trace,
        &XingshiFormalTimeUpdateRequest {
            schema_version: 1,
            timezone_name: timezone_name.to_owned(),
        },
        &AtomicBool::new(false),
    )?;
    parse_iana_timezone(&result.timezone_name)?;
    Ok(result.timezone_name)
}

fn recover_authoritative_formal_timezone_from_history(
    beichen: &DesktopBeichenState,
    timezone_name: &str,
) -> Result<String, &'static str> {
    parse_iana_timezone(timezone_name)?;
    let trace = ipc::fresh_trace()?;
    let result = beichen.xingshi_formal_time_recover_from_history(
        &trace,
        &XingshiFormalTimeUpdateRequest {
            schema_version: 1,
            timezone_name: timezone_name.to_owned(),
        },
        &AtomicBool::new(false),
    )?;
    if !result.locked {
        return Err("xingshi.formal_timezone_history_conflict");
    }
    parse_iana_timezone(&result.timezone_name)?;
    Ok(result.timezone_name)
}

fn claim_after_authoritative_formal_timezone_lock<T>(
    expected_timezone_name: &str,
    lock: impl FnOnce(&str) -> Result<String, &'static str>,
    resolve: impl FnOnce() -> Result<String, &'static str>,
    claim: impl FnOnce() -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let locked_timezone_name =
        lock(expected_timezone_name).map_err(|_| "xingshi.formal_timezone_history_conflict")?;
    if locked_timezone_name != expected_timezone_name {
        return Err("xingshi.formal_timezone_history_conflict");
    }
    if resolve()? != expected_timezone_name {
        return Err("xingshi.formal_timezone_changed");
    }
    claim()
}

#[allow(clippy::too_many_arguments)]
fn reconcile_beichen_self_identity(
    state: &DesktopXingshiFormalState,
    identity: &DesktopIdentityState,
    beichen: &DesktopBeichenState,
    store: &PostgresXingshiFormalStore,
    person_id: &str,
    personal_workspace_id: &str,
    database_workspace_id: &str,
    now_unix_ms: u64,
    supervisor_generation: u64,
) {
    let started = Instant::now();
    let result = (|| {
        let _operation = state.begin_online_operation()?;
        let name = beichen.observe_beichen_self_identity_name(person_id, ipc::fresh_trace()?)?;
        state.ensure_supervisor_pass_current(supervisor_generation)?;
        if identity.authenticated_person_id()?.as_deref() != Some(person_id)
            || identity.authenticated_workspace_id()?.as_deref() != Some(personal_workspace_id)
        {
            return Err("beichen.self_identity_scope_changed");
        }
        store.sync_beichen_self_identity(database_workspace_id, &name, now_unix_ms)
            .map_err(|error| match error.kind() {
                yichen_xingshi_runtime::XingshiFormalErrorKind::Conflict => "xingshi.self_identity_conflict",
                yichen_xingshi_runtime::XingshiFormalErrorKind::InvalidRequest => "beichen.self_identity_name_invalid",
                _ => "xingshi.self_identity_storage_pending",
            })
    })();
    let observation = state.self_identity_sync_diagnostics.lock()
        .unwrap_or_else(|error| error.into_inner())
        .observe(
            (supervisor_generation, person_id.to_owned(), database_workspace_id.to_owned()),
            Some(result),
            Instant::now(),
        );
    if let (Some(log), Some(observation)) = (process_log(), observation) {
        log.record_periodic_scheduler(SchedulerOperation::BeichenSelfIdentity, started, observation);
    }
}

fn reconcile_authoritative_formal_timezone(
    store: &PostgresXingshiFormalStore,
    probe: &PostgresFormalScheduleProbe,
    workspace_id: &str,
    beichen: &DesktopBeichenState,
) -> Result<(String, bool), &'static str> {
    let has_history = probe.formal_history_exists(workspace_id)?;
    if has_history {
        let settings = store
            .get_settings(workspace_id)
            .map_err(|_| "xingshi.formal_database_unavailable")?
            .ok_or("xingshi.formal_settings_initialize_failed")?;
        recover_authoritative_formal_timezone_from_history(beichen, &settings.timezone_name)
            .map_err(|code| {
                if formal_beichen_observation_deferred(code) {
                    code
                } else {
                    "xingshi.formal_timezone_history_conflict"
                }
            })?;
        let verified_timezone = resolve_authoritative_formal_timezone(beichen)?;
        if verified_timezone != settings.timezone_name {
            return Err("xingshi.formal_timezone_changed");
        }
        return Ok((verified_timezone, true));
    }
    Ok((resolve_authoritative_formal_timezone(beichen)?, has_history))
}

fn sync_formal_settings(
    store: &PostgresXingshiFormalStore,
    workspace_id: &str,
    authoritative_timezone_name: &str,
    enabled_override: Option<bool>,
    now_unix_ms: u64,
) -> Result<FormalSettingsRecord, &'static str> {
    parse_iana_timezone(authoritative_timezone_name)?;
    for _ in 0..4 {
        let current = store
            .get_settings(workspace_id)
            .map_err(|_| "xingshi.formal_database_unavailable")?;
        let enabled = enabled_override
            .or_else(|| current.as_ref().map(|settings| settings.enabled))
            .unwrap_or(false);
        if let Some(settings) = current.as_ref()
            && settings.enabled == enabled
            && settings.timezone_name == authoritative_timezone_name
            && settings.binding_profile_id == XINGSHI_FORMAL_BINDING_PROFILE_ID
        {
            return Ok(settings.clone());
        }
        let expected_revision = current.as_ref().map(|settings| settings.revision);
        match store.upsert_settings(UpsertFormalSettingsRequest {
            workspace_id: workspace_id.to_owned(),
            enabled,
            timezone_name: authoritative_timezone_name.to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision,
            now_unix_ms,
        }) {
            Ok(settings) => return Ok(settings),
            Err(error)
                if error.kind() == yichen_xingshi_runtime::XingshiFormalErrorKind::Conflict =>
            {
                continue;
            }
            Err(_) => return Err("xingshi.formal_settings_update_failed"),
        }
    }
    Err("xingshi.formal_settings_revision_conflict")
}

fn formal_memory_fragment_request(request: &Value) -> Result<Value, &'static str> {
    let mut payload = request.as_object().cloned()
        .ok_or("xingshi.formal_memory_source_integrity_failed")?;
    payload.insert("schema_version".to_owned(), json!(1));
    Ok(Value::Object(payload))
}

fn reconcile_formal_memory_source(
    store: &PostgresXingshiFormalStore,
    beichen: &DesktopBeichenState,
    workspace_id: &str,
    now_unix_ms: u64,
    observation: Option<FormalMemoryConversationObservation<'_>>,
) -> Result<FormalMemorySourceSyncStatus, &'static str> {
    for page_attempt in 0..FORMAL_MEMORY_SOURCE_CATCH_UP_PAGE_LIMIT {
        let cursor = store
            .formal_memory_m01_watermark(workspace_id)
            .map_err(|_| "xingshi.formal_memory_watermark_read_failed")?;
        if let Some(observation) = observation {
            match ipc::unix_time_ms() {
                Ok(observed_at_unix_ms) => beichen
                    .cognition_chain_diagnostics_recorder()
                    .record_formal_watermark(observation.scope(observed_at_unix_ms), cursor),
                Err(_) => beichen
                    .cognition_chain_diagnostics_recorder()
                    .record_observation_gap(),
            }
        }
        let lease_id = format!("m01-ingest:{now_unix_ms}:{page_attempt}:{cursor}");
        if let Some(observation) = observation {
            match ipc::unix_time_ms() {
                Ok(observed_at_unix_ms) => beichen
                    .cognition_chain_diagnostics_recorder()
                    .record_formal_page_attempt(observation.scope(observed_at_unix_ms), cursor),
                Err(_) => beichen
                    .cognition_chain_diagnostics_recorder()
                    .record_observation_gap(),
            }
        }
        let trace = ipc::fresh_trace()?;
        let source_scope = beichen.xingshi_formal_memory_source_scope()?;
        let response = beichen
            .xingshi_formal_memory_source_page(
                &trace,
                &json!({
                    "schema_version": 1,
                    "cursor": cursor,
                    "limit": FORMAL_MEMORY_SOURCE_PAGE_LIMIT,
                }),
                &AtomicBool::new(false),
            )
            .map_err(|_| "xingshi.formal_memory_source_unavailable")?;
        let response = memory_source::hydrate_source_page(response, cursor, |request| {
            if beichen.xingshi_formal_memory_source_scope()? != source_scope {
                return Err("beichen.request_owner_mismatch");
            }
            let request = formal_memory_fragment_request(request)?;
            beichen
                .xingshi_formal_memory_source_read(&ipc::fresh_trace()?, &request, &AtomicBool::new(false))
                .map_err(|_| "xingshi.formal_memory_source_unavailable")
        })?;
        if beichen.xingshi_formal_memory_source_scope()? != source_scope {
            return Err("beichen.request_owner_mismatch");
        }
        let (request, has_more) = formal_memory_m01_page_request_from_sidecar(
            workspace_id,
            &lease_id,
            cursor,
            response,
            now_unix_ms,
        )?;
        if let Some(observation) = observation {
            match ipc::unix_time_ms() {
                Ok(observed_at_unix_ms) => beichen
                    .cognition_chain_diagnostics_recorder()
                    .record_formal_page(
                        observation.scope(observed_at_unix_ms),
                        request.source_cursor,
                        request.next_source_cursor,
                        request.source_high_watermark,
                        u32::try_from(request.entries.len()).unwrap_or(u32::MAX),
                        request
                            .entries
                            .first()
                            .map(|entry| entry.journal_content_hash.as_str()),
                        request
                            .entries
                            .last()
                            .map(|entry| entry.journal_content_hash.as_str()),
                    ),
                Err(_) => beichen
                    .cognition_chain_diagnostics_recorder()
                    .record_observation_gap(),
            }
        }
        if request.entries.is_empty() {
            debug_assert!(!has_more);
            return Ok(FormalMemorySourceSyncStatus::CaughtUp);
        }
        let acquired = store
            .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
                workspace_id: workspace_id.to_owned(),
                lease_id: lease_id.clone(),
                holder_id: ORGANIZER_DESKTOP_WORKER_ID.to_owned(),
                scope: OrganizerWriteScope::FormalMemory,
                lease_duration_ms: FORMAL_MEMORY_WRITE_LEASE_MS,
                now_unix_ms,
            })
            .map_err(|_| "xingshi.formal_memory_write_lease_failed")?;
        if acquired.is_none() {
            return Ok(FormalMemorySourceSyncStatus::ReadingIncrementFenced);
        }
        let page_result = (|| {
            let ingest =
                store
                    .ingest_formal_memory_page(request)
                    .map_err(|error| match error.kind() {
                        XingshiFormalErrorKind::Conflict
                            if error.diagnostic_code()
                                == "xingshi.organizer.write_lease_contended" =>
                        {
                            "xingshi.formal_memory_write_lease_contended"
                        }
                        XingshiFormalErrorKind::Conflict
                            if error.diagnostic_code()
                                == "xingshi.formal_memory_content_invalid" =>
                        {
                            "xingshi.formal_memory_content_invalid"
                        }
                        XingshiFormalErrorKind::Conflict => "xingshi.formal_memory_source_conflict",
                        XingshiFormalErrorKind::StorageIntegrity => {
                            "xingshi.formal_memory_source_integrity_failed"
                        }
                        _ => "xingshi.formal_memory_ingest_failed",
                    })?;
            if let Some(observation) = observation {
                match ipc::unix_time_ms() {
                    Ok(observed_at_unix_ms) => beichen
                        .cognition_chain_diagnostics_recorder()
                        .record_formal_page_ingested(
                            observation.scope(observed_at_unix_ms),
                            ingest.inserted_count,
                            ingest.duplicate_count,
                            ingest.highest_contiguous_origin_m01_seq,
                        ),
                    Err(_) => beichen
                        .cognition_chain_diagnostics_recorder()
                        .record_observation_gap(),
                }
            }
            Ok::<bool, &'static str>(has_more)
        })();
        let release_result =
            store.release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest {
                workspace_id: workspace_id.to_owned(),
                lease_id,
                holder_id: ORGANIZER_DESKTOP_WORKER_ID.to_owned(),
                released_at_unix_ms: now_unix_ms,
            });
        let has_more = match page_result {
            Ok(has_more) => has_more,
            Err(error) => {
                let _ = release_result;
                return Err(error);
            }
        };
        release_result.map_err(|_| "xingshi.formal_memory_write_lease_release_failed")?;
        if !has_more {
            return Ok(FormalMemorySourceSyncStatus::CaughtUp);
        }
    }
    Ok(FormalMemorySourceSyncStatus::CatchUpPending)
}

fn formal_memory_m01_page_request_from_sidecar(
    workspace_id: &str,
    write_lease_id: &str,
    expected_cursor: u64,
    response: Value,
    ingested_at_unix_ms: u64,
) -> Result<(FormalMemoryM01PageRequest, bool), &'static str> {
    let response: FormalMemorySourcePageEnvelope = serde_json::from_value(response)
        .map_err(|_| "xingshi.formal_memory_source_response_invalid")?;
    if response.schema_version != 1
        || response.source != "m01_experience_journal"
        || response.page.schema_version.as_deref() != Some("1.0")
        || response.page.cursor != expected_cursor
        || response.page.items.len()
            > usize::try_from(FORMAL_MEMORY_SOURCE_PAGE_LIMIT)
                .map_err(|_| "xingshi.formal_memory_source_response_invalid")?
        || response.page.next_cursor < response.page.cursor
        || response.page.high_watermark < response.page.next_cursor
        || (response.page.has_more && response.page.items.is_empty())
    {
        return Err("xingshi.formal_memory_source_response_invalid");
    }
    let entries = response
        .page
        .items
        .into_iter()
        .map(formal_memory_m01_entry_from_experience_item)
        .collect::<Result<Vec<_>, _>>()?;
    let request = FormalMemoryM01PageRequest {
        workspace_id: workspace_id.to_owned(),
        write_lease_id: write_lease_id.to_owned(),
        source_cursor: response.page.cursor,
        next_source_cursor: response.page.next_cursor,
        source_high_watermark: response.page.high_watermark,
        entries,
        ingested_at_unix_ms,
    };
    Ok((request, response.page.has_more))
}

pub(crate) fn formal_memory_m01_entry_from_experience_item(
    item: Value,
) -> Result<FormalMemoryM01PageEntry, &'static str> {
    let item = item
        .as_object()
        .ok_or("xingshi.formal_memory_source_response_invalid")?;
    let origin_m01_seq = item
        .get("sequence")
        .and_then(Value::as_u64)
        .ok_or("xingshi.formal_memory_source_response_invalid")?;
    let journal_content_hash = item
        .get("content_hash")
        .and_then(Value::as_str)
        .ok_or("xingshi.formal_memory_source_response_invalid")?
        .to_owned();
    let inline_snapshot = item
        .get("envelope")
        .and_then(Value::as_object)
        .and_then(|envelope| envelope.get("content"))
        .and_then(Value::as_object)
        .and_then(|content| content.get("inline_snapshot"))
        .cloned()
        .ok_or("xingshi.formal_memory_source_response_invalid")?;
    let snapshot = inline_snapshot
        .as_object()
        .ok_or("xingshi.formal_memory_source_response_invalid")?;
    let information_id = snapshot
        .get("information_id")
        .and_then(Value::as_str)
        .ok_or("xingshi.formal_memory_source_response_invalid")?
        .to_owned();
    let final_hash = snapshot
        .get("final_hash")
        .and_then(Value::as_str)
        .ok_or("xingshi.formal_memory_source_response_invalid")?
        .to_owned();
    Ok(FormalMemoryM01PageEntry {
        origin_m01_seq,
        information_id,
        final_hash,
        journal_content_hash,
        inline_snapshot,
    })
}

fn preclaim_maintenance_error(
    error: yichen_xingshi_runtime::XingshiFormalError,
    stage: &'static str,
) -> &'static str {
    match (error.kind(), error.diagnostic_code()) {
        (XingshiFormalErrorKind::Conflict, _)
        | (XingshiFormalErrorKind::StorageUnavailable,
           "xingshi.formal.storage_busy" | "xingshi.formal.storage_database_rejected") => stage,
        (_, code) => code,
    }
}

/// Keeps retention independent from the model-backed organizing switch. A
/// successful source catch-up is required first, but disabled automatic
/// organization never suppresses this bounded, no-model maintenance pass.
fn reconcile_history_maintenance(
    app: &AppHandle,
    state: &DesktopXingshiFormalState,
    store: &PostgresXingshiFormalStore,
    settings: &FormalSettingsRecord,
    workspace_id: &str,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    let timezone = parse_iana_timezone(&settings.timezone_name)?;
    let now = i64::try_from(now_unix_ms).map_err(|_| "xingshi.formal_clock_invalid")?;
    let local_date = Utc
        .timestamp_millis_opt(now)
        .single()
        .ok_or("xingshi.formal_clock_invalid")?
        .with_timezone(&timezone)
        .date_naive()
        .format("%Y-%m-%d")
        .to_string();
    let as_of_ms = {
        let inner = state
            .inner
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?;
        maintenance::HistorySweep::due(
            inner.last_history_maintenance.as_ref(),
            workspace_id,
            &local_date,
            now_unix_ms,
            Instant::now(),
        )
    };
    let Some(as_of_ms) = as_of_ms else {
        return Ok(());
    };
    let batch = store
        .maintain_expired_history(workspace_id, as_of_ms)
        .map_err(|error| preclaim_maintenance_error(error, "xingshi.formal_history_maintenance_failed"))?;
    if !batch.may_have_more() && let Ok(outbox) = state.notice_outbox.as_ref() {
        let cleanup = (|| {
            let owner = basic_store_recovery_owner(app)?;
            if owner.database_workspace_id != workspace_id {
                return Err("xingshi.notice_source_scope_changed");
            }
            let probe = app
                .state::<DesktopPostgresState>()
                .xingshi_schedule_probe()?;
            outbox.retire_formal_tombstones(
                &owner.person_id,
                &owner.personal_workspace_id,
                |sources| {
                    ensure_basic_store_recovery_owner(app, &owner)?;
                    let existing = probe.failed_notice_sources(workspace_id, sources)?;
                    ensure_basic_store_recovery_owner(app, &owner)?;
                    Ok(existing)
                },
            )
        })();
        if let Err(code) = cleanup {
            // Notification metadata maintenance cannot invalidate business
            // retention or silently delete unknown/unavailable source facts.
            outbox.record_error(None, code);
        }
    }
    let mut inner = state
        .inner
        .lock()
        .map_err(|_| "xingshi.formal_state_unavailable")?;
    inner.last_history_maintenance = Some(maintenance::HistorySweep {
        workspace: workspace_id.to_owned(),
        date: local_date,
        as_of_ms,
        next_page: batch.may_have_more().then(|| Instant::now() + SUPERVISOR_INTERVAL),
    });
    Ok(())
}

fn reconcile_due_periods(
    app: &AppHandle,
    settings: &FormalSettingsRecord,
    binding: &FormalBindingSnapshot,
    person_id: &str,
    workspace_id: &str,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    let postgres = app.state::<DesktopPostgresState>();
    let store = postgres.xingshi_formal()?;
    store
        .reconcile_formal_organizer_receipts(workspace_id, now_unix_ms)
        .map_err(|error| preclaim_maintenance_error(error, "xingshi.organizer_receipt_reconcile_failed"))?;
    if !settings.enabled {
        return Ok(());
    }
    let first_memory_at = store.first_formal_memory_at_unix_ms(workspace_id)
        .map_err(|error| preclaim_maintenance_error(error, "xingshi.organizer_memory_origin_unavailable"))?;
    let all_due = organizer_due_periods_for_origins(
        settings.created_at_unix_ms,
        first_memory_at,
        now_unix_ms,
        &settings.timezone_name,
    )?;
    let cursor_due = all_due.iter().filter(|due|
        !matches!(due.task_kind, OrganizerTaskKind::Weekly | OrganizerTaskKind::Monthly))
        .cloned().collect::<Vec<_>>();
    let reconcile_cursor = store
        .latest_organizer_plan_for_reconciliation(workspace_id)
        .map_err(|error| preclaim_maintenance_error(error, "xingshi.organizer_plan_cursor_failed"))?;
    let cursor_batch = organizer_due_batch_after_plan_for_lane(
        &cursor_due,
        reconcile_cursor.as_ref(),
        true,
        ORGANIZER_PLAN_CATCH_UP_LIMIT,
    );
    let mut remaining = ORGANIZER_PLAN_CATCH_UP_LIMIT.saturating_sub(cursor_batch.len());
    for due in cursor_batch {
        store
            .ensure_organizer_plan(EnsureOrganizerPlanRequest {
                plan_id: organizer_plan_id(workspace_id, due.task_kind, &due.period_key),
                workspace_id: workspace_id.to_owned(),
                task_kind: due.task_kind,
                period_key: due.period_key.clone(),
                cutoff_end_unix_ms: due.cutoff_end_unix_ms,
                due_at_unix_ms: due.due_at_unix_ms,
                now_unix_ms,
            })
            .map_err(|error| preclaim_maintenance_error(error, "xingshi.organizer_plan_persist_failed"))?;
    }
    for journal_kind in [OrganizerTaskKind::Weekly, OrganizerTaskKind::Monthly] {
        if remaining == 0 { break; }
        let periods = all_due.iter().filter(|due| due.task_kind == journal_kind)
            .map(|due| due.period_key.clone()).collect::<Vec<_>>();
        let missing = store.missing_organizer_journal_periods(workspace_id, journal_kind, &periods,
            u32::try_from(remaining).map_err(|_| "xingshi.organizer_plan_cursor_invalid")?)
            .map_err(|error| preclaim_maintenance_error(error, "xingshi.organizer_plan_cursor_failed"))?
            .into_iter().collect::<std::collections::BTreeSet<_>>();
        remaining = remaining.saturating_sub(missing.len());
        for due in all_due.iter().filter(|due| due.task_kind == journal_kind && missing.contains(&due.period_key)) {
            store.ensure_organizer_plan(EnsureOrganizerPlanRequest {
                plan_id: organizer_plan_id(workspace_id, due.task_kind, &due.period_key),
                workspace_id: workspace_id.to_owned(), task_kind: due.task_kind, period_key: due.period_key.clone(),
                cutoff_end_unix_ms: due.cutoff_end_unix_ms, due_at_unix_ms: due.due_at_unix_ms, now_unix_ms,
            }).map_err(|error| preclaim_maintenance_error(error, "xingshi.organizer_plan_persist_failed"))?;
        }
    }
    let maintenance_cursor = store
        .latest_organizer_maintenance_plan_for_reconciliation(workspace_id)
        .map_err(|error| preclaim_maintenance_error(error, "xingshi.organizer_maintenance_cursor_failed"))?;
    for due in organizer_due_batch_after_plan_for_lane(
        &all_due,
        maintenance_cursor.as_ref(),
        false,
        ORGANIZER_PLAN_CATCH_UP_LIMIT,
    ) {
        store
            .ensure_organizer_plan(EnsureOrganizerPlanRequest {
                plan_id: organizer_plan_id(workspace_id, due.task_kind, &due.period_key),
                workspace_id: workspace_id.to_owned(),
                task_kind: due.task_kind,
                period_key: due.period_key.clone(),
                cutoff_end_unix_ms: due.cutoff_end_unix_ms,
                due_at_unix_ms: due.due_at_unix_ms,
                now_unix_ms,
            })
            .map_err(|error| preclaim_maintenance_error(error, "xingshi.organizer_maintenance_plan_persist_failed"))?;
    }

    let admission = store
        .peek_next_organizer_plan(workspace_id, now_unix_ms)
        .map_err(|error| preclaim_maintenance_error(error, "xingshi.organizer_admission_failed"))?;
    let mut next_due = all_due
        .iter()
        .filter(|due| due.due_at_unix_ms > now_unix_ms)
        .map(|due| due.due_at_unix_ms)
        .min();
    let mut waiting_reason = None;
    match admission.disposition {
        OrganizerClaimDisposition::NoEligiblePlan => {}
        OrganizerClaimDisposition::WaitingForUserQuiet => {
            next_due = admission.quiet_until_unix_ms.or(next_due);
            waiting_reason = Some("xingshi.organizer_waiting_user_quiet".to_owned());
        }
        OrganizerClaimDisposition::Busy => {
            waiting_reason = Some("xingshi.organizer_busy".to_owned());
        }
        OrganizerClaimDisposition::Claimed => {
            let plan = admission
                .plan
                .ok_or("xingshi.organizer_admission_invalid")?;
            if plan.task_kind.requires_model() && binding.analysis_route.is_none() {
                waiting_reason = Some("xingshi.formal_route_unavailable".to_owned());
                next_due = Some(plan.due_at_unix_ms);
            } else {
                let task_kind = organizer_formal_task_kind(plan.task_kind)
                    .ok_or("xingshi.organizer_task_adapter_missing")?;
                let window = if task_kind == FormalTaskKind::YearlyJournal {
                    let (start_unix_ms, end_exclusive_unix_ms) = yearly_journal_plan_window(
                        &plan.period_key, &settings.timezone_name, plan.cutoff_end_unix_ms, plan.due_at_unix_ms)
                        .map_err(|_| "xingshi.formal_period_invalid")?;
                    FormalPeriodWindow { period_key: plan.period_key.clone(), start_unix_ms, end_exclusive_unix_ms }
                } else {
                    period_window(task_kind, &plan.period_key, &settings.timezone_name)?
                };
                let lease_id = organizer_plan_lease_id(&plan.plan_id, now_unix_ms);
                let claimed = store
                    .claim_next_organizer_plan(ClaimNextOrganizerPlanRequest {
                        workspace_id: workspace_id.to_owned(),
                        worker_id: ORGANIZER_DESKTOP_WORKER_ID.to_owned(),
                        lease_id: lease_id.clone(),
                        lease_duration_ms: ORGANIZER_FORMAL_LEASE_MS,
                        now_unix_ms,
                    })
                    .map_err(|_| "xingshi.organizer_claim_failed")?;
                if claimed.disposition == OrganizerClaimDisposition::Claimed {
                    let claimed_plan = claimed.plan.ok_or("xingshi.organizer_claim_invalid")?;
                    let result = claim_and_enqueue_formal_period(
                        app,
                        settings,
                        binding,
                        person_id,
                        workspace_id,
                        task_kind,
                        window,
                        None,
                        "scheduled",
                        None,
                        false,
                        None,
                        now_unix_ms,
                    );
                    let result = match result {
                        Ok(result) => result,
                        Err(error_code) => {
                            let failure_receipt_id =
                                organizer_failure_receipt_id(&claimed_plan.plan_id, &lease_id);
                            let _ = store.fail_organizer_plan(FailOrganizerPlanRequest {
                                plan_id: claimed_plan.plan_id.clone(),
                                workspace_id: workspace_id.to_owned(),
                                worker_id: ORGANIZER_DESKTOP_WORKER_ID.to_owned(),
                                lease_id,
                                receipt_id: failure_receipt_id,
                                error_code: error_code.to_owned(),
                                failed_at_unix_ms: now_unix_ms,
                            });
                            return Err(error_code);
                        }
                    };
                    if store
                        .bind_organizer_plan_run(BindOrganizerPlanRunRequest {
                            plan_id: claimed_plan.plan_id.clone(),
                            workspace_id: workspace_id.to_owned(),
                            worker_id: ORGANIZER_DESKTOP_WORKER_ID.to_owned(),
                            lease_id: lease_id.clone(),
                            run_id: result.run_id,
                            bound_at_unix_ms: now_unix_ms,
                        })
                        .is_err()
                    {
                        let failure_receipt_id =
                            organizer_failure_receipt_id(&claimed_plan.plan_id, &lease_id);
                        let _ = store.fail_organizer_plan(FailOrganizerPlanRequest {
                            plan_id: claimed_plan.plan_id.clone(),
                            workspace_id: workspace_id.to_owned(),
                            worker_id: ORGANIZER_DESKTOP_WORKER_ID.to_owned(),
                            lease_id,
                            receipt_id: failure_receipt_id,
                            error_code: "xingshi.organizer_plan_run_bind_failed".to_owned(),
                            failed_at_unix_ms: now_unix_ms,
                        });
                        return Err("xingshi.organizer_plan_run_bind_failed");
                    }
                }
            }
        }
    }
    if let Ok(mut inner) = app.state::<DesktopXingshiFormalState>().inner.lock() {
        inner.health.next_due_at_unix_ms = next_due;
        if waiting_reason.is_some() {
            inner.health.blocked_reason = waiting_reason;
        }
    }
    Ok(())
}

fn organizer_due_batch_after_plan_for_lane<'a>(
    all_due: &'a [DueOrganizerPeriod],
    cursor: Option<&OrganizerPlanRecord>,
    requires_model: bool,
    limit: usize,
) -> Vec<&'a DueOrganizerPeriod> {
    all_due
        .iter()
        .filter(|due| due.task_kind.requires_model() == requires_model)
        .filter(|due| {
            cursor.is_none_or(|cursor| {
                if due.task_kind == OrganizerTaskKind::Yearly && cursor.task_kind == OrganizerTaskKind::Yearly
                    && due.cutoff_end_unix_ms == cursor.cutoff_end_unix_ms && due.due_at_unix_ms == cursor.due_at_unix_ms
                {
                    return false;
                }
                (
                    due.cutoff_end_unix_ms,
                    due.task_kind.priority(),
                    due.due_at_unix_ms,
                    due.period_key.as_str(),
                ) > (
                    cursor.cutoff_end_unix_ms,
                    cursor.priority,
                    cursor.due_at_unix_ms,
                    cursor.period_key.as_str(),
                )
            })
        })
        .take(limit)
        .collect()
}

fn reconcile_backup_recovery(
    app: &AppHandle,
    settings: &FormalSettingsRecord,
    binding: &FormalBindingSnapshot,
    person_id: &str,
    workspace_id: &str,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    let recovery = app.state::<DesktopXingshiRecoveryState>();
    let Some(repair) = recovery.claim_repair_if_due(workspace_id, now_unix_ms)? else {
        return Ok(());
    };
    let period_key = match repair.corrupt_period_key.clone() {
        Some(period_key) => period_key,
        None => {
            let timezone = parse_iana_timezone(&settings.timezone_name)?;
            let now = utc_ms_to_local(now_unix_ms, timezone)?;
            format!("{:04}-{:02}", now.year(), now.month())
        }
    };
    let window = period_window(
        FormalTaskKind::MonthlyBackup,
        &period_key,
        &settings.timezone_name,
    )?;
    let supersedes_run_id = repair.corrupt_run_id.as_deref();
    match claim_and_enqueue_formal_period(
        app,
        settings,
        binding,
        person_id,
        workspace_id,
        FormalTaskKind::MonthlyBackup,
        window,
        None,
        "recovery_repair",
        supersedes_run_id,
        false,
        None,
        now_unix_ms,
    ) {
        Ok(result) if supersedes_run_id.is_some() || !result.duplicate => {
            if recovery
                .mark_repair_scheduled(&repair, &result.run_id)
                .is_err()
            {
                let _ = recovery.mark_repair_claim_failed(&repair, now_unix_ms);
                return Err("xingshi.recovery.repair_schedule_failed");
            }
        }
        Ok(_) | Err(_) => {
            recovery.mark_repair_claim_failed(&repair, now_unix_ms)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct FormalRunCaptureRequest<'a> {
    owner_person_id: &'a str,
    personal_workspace_id: &'a str,
    correlation_id: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn claim_and_enqueue_formal_period<R: Runtime>(
    app: &AppHandle<R>,
    settings: &FormalSettingsRecord,
    binding: &FormalBindingSnapshot,
    person_id: &str,
    workspace_id: &str,
    task_kind: FormalTaskKind,
    window: FormalPeriodWindow,
    source_selection: Option<FormalSourceSelection>,
    trigger_kind: &str,
    supersedes_run_id: Option<&str>,
    sidecar_reentrant_forbidden: bool,
    diagnostic_capture: Option<FormalRunCaptureRequest<'_>>,
    now_unix_ms: u64,
) -> Result<XingshiFormalRunOnceResult, &'static str> {
    validate_manual_formal_period(
        task_kind,
        &window.period_key,
        trigger_kind,
        now_unix_ms,
        &settings.timezone_name,
    )?;
    let postgres = app.state::<DesktopPostgresState>();
    let store = postgres.xingshi_formal()?;
    let queue = postgres.jobs()?;
    let beichen = app.state::<DesktopBeichenState>();
    // Monthly backup is a deterministic host operation. Normalize its stored
    // binding here so every manual, scheduled, and repair entrance records the
    // same script-only execution identity even when a model graph is available.
    let binding = resolve_formal_task_binding(task_kind, || Ok(binding.clone()))?;
    let route = formal_run_route(task_kind, &binding)?;
    let claim_request = ClaimPeriodRequest {
        run_id: format!("xrun_{}", ipc::random_hex(16)?),
        job_id: format!("xjob_{}", ipc::random_hex(16)?),
        workspace_id: workspace_id.to_owned(),
        task_kind,
        period_key: window.period_key,
        trigger_kind: trigger_kind.to_owned(),
        timezone_name: settings.timezone_name.clone(),
        window_start_unix_ms: window.start_unix_ms,
        window_end_exclusive_unix_ms: window.end_exclusive_unix_ms,
        graph_id: binding.graph_id.clone(),
        graph_hash: binding.graph_hash.clone(),
        binding_version: binding.binding_version,
        prompt_bundle_hash: binding.prompt_bundle_hash.clone(),
        output_contract_version: binding.output_contract_version,
        route,
        supersession_kind: supersedes_run_id.map(|_| FormalRunSupersessionKind::ManualRerun),
        supersedes_run_id: supersedes_run_id.map(str::to_owned),
        // The formal-memory bundle is frozen only after the durable run exists,
        // because its identity is bound to that run and retries recover the
        // persisted PostgreSQL source binding.
        source_fingerprint_sha256: None,
        source_selection,
        now_unix_ms,
    };
    let claimed = if sidecar_reentrant_forbidden {
        store
            .claim_period(claim_request)
            .map_err(formal_period_claim_error)?
    } else {
        claim_after_authoritative_formal_timezone_lock(
            &settings.timezone_name,
            |timezone_name| lock_authoritative_formal_timezone(&beichen, timezone_name),
            || resolve_authoritative_formal_timezone(&beichen),
            || {
                store
                    .claim_period(claim_request)
                    .map_err(formal_period_claim_error)
            },
        )?
    };
    if let Some(capture) = diagnostic_capture {
        beichen
            .cognition_chain_diagnostics_recorder()
            .record_formal_run_bound(
                capture.owner_person_id,
                capture.personal_workspace_id,
                capture.correlation_id,
                &claimed.run.run_id,
                now_unix_ms,
            );
    }
    if let Err(code) = enqueue_task_start_for_run(app, &claimed.run, person_id) {
        if !task_boundary_notice_failure_can_defer(code) {
            return Err(code);
        }
        // The durable run is the recovery source. Notification storage must
        // not turn its established claim into an unqueued business task.
        match app.state::<DesktopXingshiFormalState>().notice_outbox.as_ref() {
            Ok(outbox) => outbox.record_error(None, code),
            Err(_) => eprintln!("YICHEN-XINGSHI-NOTICE-UNAVAILABLE:{code}"),
        }
    }
    for superseded_run_id in &claimed.superseded_run_ids {
        let Some(superseded_run) = store
            .get_run(superseded_run_id)
            .map_err(|_| "xingshi.formal_database_unavailable")?
        else {
            return Err("xingshi.formal_run_not_found");
        };
        let Some(superseded_job) = queue
            .get(&superseded_run.job_id)
            .map_err(|_| "xingshi.formal_job_read_failed")?
        else {
            continue;
        };
        if matches!(
            superseded_job.state,
            JobState::Queued | JobState::Running | JobState::PauseRequested | JobState::Paused
        ) {
            queue
                .request_cancel(
                    &superseded_job.job_id,
                    superseded_job.revision,
                    JobCancellation {
                        requested_by: person_id.to_owned(),
                        requested_at_unix_ms: now_unix_ms,
                        reason_key: Some("xingshi.formal.cancel.superseded_generation".to_owned()),
                    },
                    now_unix_ms,
                )
                .map_err(|_| "xingshi.formal_superseded_job_cancel_failed")?;
        }
    }
    if claimed.disposition == ClaimPeriodDisposition::Claimed {
        enqueue_formal_job(
            &queue,
            &claimed.run,
            ipc::fresh_trace()?,
            person_id,
            now_unix_ms,
        )
        .map_err(|_| "xingshi.formal_job_enqueue_failed")?;
    } else {
        match queue
            .get(&claimed.run.job_id)
            .map_err(|_| "xingshi.formal_job_recovery_failed")?
        {
            None if claimed.run.status != FormalRunStatus::Failed => {
                enqueue_formal_job(
                    &queue,
                    &claimed.run,
                    ipc::fresh_trace()?,
                    person_id,
                    now_unix_ms,
                )
                .map_err(|_| "xingshi.formal_job_enqueue_failed")?;
            }
            Some(job)
                if job.state == JobState::Failed
                    && (trigger_kind == "manual" || claimed.run.trigger_kind == "manual") =>
            {
                queue
                    .retry_failed_xingshi_formal(&job.job_id, job.revision, now_unix_ms)
                    .map_err(|_| "xingshi.formal_explicit_retry_rejected")?;
            }
            Some(job) if job.state == JobState::Cancelled => {
                return Err("xingshi.formal_cancelled");
            }
            None | Some(_) => {}
        }
    }
    Ok(XingshiFormalRunOnceResult {
        task_group_id: XINGSHI_FORMAL_TASK_GROUP_ID.to_owned(),
        run_id: claimed.run.run_id,
        job_id: claimed.run.job_id,
        duplicate: claimed.disposition == ClaimPeriodDisposition::Existing,
    })
}

fn task_boundary_notice_failure_can_defer(code: &str) -> bool {
    code.starts_with("xingshi.notice_")
}

fn enqueue_task_start_for_run<R: Runtime>(
    app: &AppHandle<R>, run: &FormalRunRecord, person_id: &str,
) -> Result<(), &'static str> {
    if run.task_kind == FormalTaskKind::MonthlyBackup { return Ok(()); }
    let identity = app.state::<DesktopIdentityState>();
    if identity.authenticated_person_id()?.as_deref() != Some(person_id) {
        return Err("identity.session_changed");
    }
    let personal_workspace = identity.authenticated_workspace_id()?
        .ok_or("identity.authentication_required")?;
    let database_workspace = match identity.authenticated_workspace_database_context()? {
        Some((owner, database_key)) if owner == person_id => database_key,
        Some(_) | None => return Err("resource.manager_session_interrupted"),
    };
    if run.workspace_id != database_workspace { return Err("xingshi.formal.gateway_scope_mismatch"); }
    let state = app.state::<DesktopXingshiFormalState>();
    let outbox = state.notice_outbox.as_ref().map_err(|code| *code)?;
    if run.created_at_unix_ms < outbox.boundary_activation_unix_ms()?
        && matches!(run.status, FormalRunStatus::Completed | FormalRunStatus::CompletedNoop | FormalRunStatus::Cancelled) {
        return Ok(());
    }
    outbox.enqueue(crate::xingshi_task_boundary::task_boundary_start(run, person_id, &personal_workspace)?)
}

fn validate_manual_formal_period(
    task_kind: FormalTaskKind,
    period_key: &str,
    trigger_kind: &str,
    now_unix_ms: u64,
    timezone_name: &str,
) -> Result<(), &'static str> {
    if trigger_kind != "manual" || task_kind != FormalTaskKind::MonthlyBackup {
        return Ok(());
    }
    let timezone = parse_iana_timezone(timezone_name)?;
    let now = utc_ms_to_local(now_unix_ms, timezone)?;
    let current_month = format!("{:04}-{:02}", now.year(), now.month());
    if period_key == current_month {
        Ok(())
    } else {
        Err("xingshi.formal_backup_period_not_current")
    }
}

fn formal_period_claim_error(error: XingshiFormalError) -> &'static str {
    match error.diagnostic_code() {
        "xingshi.manual.in_flight" => "xingshi.manual.in_flight",
        "xingshi.manual.interval_too_short" => "xingshi.manual.interval_too_short",
        "xingshi.manual.period_completed" => "xingshi.manual.period_completed",
        "xingshi.manual.no_memory_yet" => "xingshi.manual.no_memory_yet",
        "xingshi.manual.before_first_memory_period" => "xingshi.manual.before_first_memory_period",
        "xingshi.manual.period_not_closed" => "xingshi.manual.period_not_closed",
        "xingshi.manual.completion_evidence_unavailable" => "xingshi.manual.completion_evidence_unavailable",
        "xingshi.manual.job_state_unavailable" => "xingshi.manual.job_state_unavailable",
        "xingshi.formal.yearly_period_conflict" => "xingshi.formal.yearly_period_conflict",
        _ => "xingshi.formal_period_claim_failed",
    }
}

fn ensure_manual_runtime_admission(
    state: &DesktopXingshiFormalState,
    kind: FormalTaskKind,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    match manual::manual_runtime_disabled_reason(kind, &state.health(now_unix_ms)?) {
        Some("postgres_not_ready") => Err("xingshi.manual.postgres_not_ready"),
        Some("runtime_not_ready") => Err("xingshi.manual.runtime_not_ready"),
        Some("worker_not_ready") => Err("xingshi.manual.worker_not_ready"),
        Some("scheduler_not_ready") => Err("xingshi.manual.scheduler_not_ready"),
        Some("model_not_ready") => Err("xingshi.manual.model_not_ready"),
        Some(_) => Err("xingshi.manual.runtime_not_ready"),
        None => Ok(()),
    }
}

fn formal_run_route(
    task_kind: FormalTaskKind,
    binding: &FormalBindingSnapshot,
) -> Result<Value, &'static str> {
    if task_kind == FormalTaskKind::MonthlyBackup {
        return Ok(json!({
            "kind": "script_only",
            "contract_version": 1,
            "executor": "yichen.desktop",
            "operation": "xingshi.formal.backup",
        }));
    }
    let route = binding
        .analysis_route
        .as_ref()
        .ok_or("xingshi.formal_route_unavailable")?;
    Ok(json!({
        "kind": "model",
        "channel_id": route.channel_id,
        "model_id": route.model_id,
        "generation": route.generation,
    }))
}

fn script_only_backup_binding() -> FormalBindingSnapshot {
    FormalBindingSnapshot {
        graph_id: SCRIPT_ONLY_BACKUP_GRAPH_ID.to_owned(),
        graph_hash: sha256_bytes(b"xingshi.formal.script_only.monthly_backup.graph.v1"),
        prompt_bundle_hash: sha256_bytes(b"xingshi.formal.script_only.monthly_backup.no_prompt.v1"),
        binding_version: 1,
        output_contract_version: 1,
        analysis_route: None,
        ready_node_ids: vec![
            "monthly_backup_trigger".to_owned(),
            "monthly_backup_execute".to_owned(),
        ],
    }
}

fn resolve_formal_task_binding(
    task_kind: FormalTaskKind,
    resolve_model_binding: impl FnOnce() -> Result<FormalBindingSnapshot, &'static str>,
) -> Result<FormalBindingSnapshot, &'static str> {
    if task_kind == FormalTaskKind::MonthlyBackup {
        Ok(script_only_backup_binding())
    } else {
        resolve_model_binding()
    }
}

fn resolve_formal_runtime_binding(
    resolve_model_binding: impl FnOnce() -> Result<FormalBindingSnapshot, &'static str>,
) -> Result<FormalBindingSnapshot, &'static str> {
    match resolve_model_binding() {
        Ok(binding) => Ok(binding),
        Err(FORMAL_DEFAULT_BINDING_UNAVAILABLE) => Ok(script_only_backup_binding()),
        Err(error) => Err(error),
    }
}

fn resolve_formal_binding(
    beichen: &DesktopBeichenState,
    person_id: &str,
) -> Result<FormalBindingSnapshot, &'static str> {
    let trace = ipc::fresh_trace()?;
    let cancellation = AtomicBool::new(false);
    let published = beichen.xingshi_formal_binding(&trace, &cancellation)?;
    let ready_node_ids = published
        .node_bindings
        .iter()
        .map(|binding| binding.node_id.clone())
        .collect::<Vec<_>>();
    if published.profile_id != XINGSHI_FORMAL_BINDING_PROFILE_ID
        || !published.runtime_ready
        || published.graph_id.is_empty()
        || !valid_sha256(&published.graph_hash)
        || published.binding_version == 0
        || !valid_sha256(&published.prompt_bundle_hash)
        || published.formal_system_prompt_revision == 0
        || !valid_sha256(&published.formal_system_prompt_sha256)
        || published.output_contract_version == 0
        || !formal_node_bindings_are_callable(&published.node_bindings)
    {
        return Err(FORMAL_DEFAULT_BINDING_UNAVAILABLE);
    }
    let role_status = match beichen.llm_role_status_observation(person_id, &trace) {
        Ok(status) => Some(status),
        Err(code) if formal_beichen_observation_deferred(code) => return Err(code),
        Err(_) => None,
    };
    let analysis_route = role_status.and_then(|status| {
        let route = status.roles.primary_chat;
        let generation = status.runtime.generation?;
        if !route.enabled || route.availability != "ready" || generation == 0 {
            return None;
        }
        let channel_id = route.channel_id?;
        let model_id = route.model_id?;
        if channel_id.trim().is_empty() || model_id.trim().is_empty() {
            return None;
        }
        Some(FormalAnalysisRoute {
            channel_id,
            model_id,
            generation,
        })
    });
    Ok(FormalBindingSnapshot {
        graph_id: published.graph_id,
        graph_hash: published.graph_hash,
        prompt_bundle_hash: published.prompt_bundle_hash,
        binding_version: published.binding_version,
        output_contract_version: published.output_contract_version,
        analysis_route,
        ready_node_ids,
    })
}

fn formal_node_bindings_are_callable(bindings: &[SidecarFormalNodeBinding]) -> bool {
    formal_node_bindings_are_well_formed(bindings, true)
}

fn formal_node_bindings_are_well_formed(
    bindings: &[SidecarFormalNodeBinding],
    require_runtime_ready: bool,
) -> bool {
    if bindings.is_empty() {
        return false;
    }
    let mut node_ids = BTreeSet::new();
    bindings.iter().all(|binding| {
        let step_binding_is_valid = match binding.executor.as_str() {
            "desktop_host" | "python_sidecar" => binding.step_kind.is_none(),
            "beichen_standard_flow" => binding
                .step_kind
                .as_deref()
                .is_some_and(valid_formal_binding_identifier),
            _ => false,
        };
        (!require_runtime_ready || binding.runtime_ready)
            && valid_formal_binding_identifier(&binding.node_id)
            && node_ids.insert(binding.node_id.as_str())
            && XINGSHI_FORMAL_WORKER_OPERATIONS.contains(&binding.operation.as_str())
            && step_binding_is_valid
    })
}

fn formal_display_graph_matches_binding(
    graph: &SidecarFormalDisplayGraph,
    bindings: &[SidecarFormalNodeBinding],
) -> bool {
    let display_ids = graph
        .nodes
        .iter()
        .map(|node| node.node_id.as_str())
        .collect::<BTreeSet<_>>();
    let binding_ids = bindings
        .iter()
        .map(|binding| binding.node_id.as_str())
        .collect::<BTreeSet<_>>();
    display_ids.len() == graph.nodes.len()
        && display_ids == binding_ids
        && graph.nodes.iter().all(|node| {
            bindings.iter().any(|binding| {
                binding.node_id == node.node_id
                    && binding.executor == node.executor
                    && binding.operation == node.operation
                    && binding.step_kind == node.step_kind
                    && binding.runtime_ready == node.runtime_ready
            })
        })
}

fn valid_formal_binding_identifier(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'.' | b'_' | b':' | b'-'))
}

fn start_formal_worker<R: Runtime>(
    app: &AppHandle<R>,
    state: &DesktopXingshiFormalState,
    person_id: &str,
    workspace_id: &str,
    binding: FormalBindingSnapshot,
    queue: Arc<PostgresJobQueue>,
) -> Result<(), &'static str> {
    if state.offline_recovery_active() {
        return Err("xingshi.offline_recovery_active");
    }
    let recovery_generation = state.offline_recovery_generation.load(Ordering::Acquire);
    let stop = Arc::new(AtomicBool::new(false));
    let debug_sink = Arc::new(FormalDebugSink::new());
    let handler = Arc::new(DesktopFormalJobHandler {
        app: app.clone(),
        artifacts: state.artifact_store.clone(),
        debug_sink: Arc::clone(&debug_sink),
    });
    let registry = Arc::new(JobHandlerRegistry::default());
    for operation in XINGSHI_FORMAL_WORKER_OPERATIONS {
        registry
            .register(operation, handler.clone())
            .map_err(|_| "xingshi.formal_worker_unavailable")?;
    }
    let executor = Arc::new(
        JobExecutor::new_with_external_cancel(
            queue,
            registry,
            JobQueueLimits {
                max_concurrent: 1,
                lease_duration_ms: 30_000,
            },
            Arc::clone(&stop),
        )
        .map_err(|_| "xingshi.formal_worker_unavailable")?,
    );
    let worker = JobWorkerPool::start(executor, 1, Duration::from_millis(250))
        .map_err(|_| "xingshi.formal_worker_unavailable")?;
    let generation = state.hot_reload_generation.load(Ordering::Acquire);
    let mut active = ActiveFormalRuntime {
        person_id: person_id.to_owned(),
        workspace_id: workspace_id.to_owned(),
        generation,
        binding,
        stop,
        worker,
        debug_sink,
    };
    let mut inner = state
        .inner
        .lock()
        .map_err(|_| "xingshi.formal_state_unavailable")?;
    if state.offline_recovery_active()
        || state.offline_recovery_generation.load(Ordering::Acquire) != recovery_generation
    {
        drop(inner);
        active.debug_sink.deactivate();
        active.stop.store(true, Ordering::Release);
        let _ = active.worker.shutdown_timeout(Duration::from_secs(5));
        return Err("xingshi.offline_recovery_active");
    }
    inner.active = Some(active);
    inner.health.worker_alive = true;
    Ok(())
}

fn repair_incomplete_formal_jobs(
    app: &AppHandle,
    state: &DesktopXingshiFormalState,
    store: &PostgresXingshiFormalStore,
    queue: &PostgresJobQueue,
    probe: &PostgresFormalScheduleProbe,
    owner: &BasicStoreRecoveryOwner,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    let workspace_id = &owner.database_workspace_id;
    let person_id = &owner.person_id;
    let after = state
        .incomplete_run_cursor
        .lock()
        .map_err(|_| "xingshi.formal_state_unavailable")?
        .as_ref()
        .filter(|(workspace, _)| workspace == workspace_id)
        .map(|(_, cursor)| cursor.clone())
        .unwrap_or_default();
    let runs = probe.incomplete_runs(workspace_id, &after)?;
    *state
        .incomplete_run_cursor
        .lock()
        .map_err(|_| "xingshi.formal_state_unavailable")? = runs
        .last()
        .map(|run| (workspace_id.clone(), run.run_id.clone()));
    for run in runs {
        let queued = queue
            .get(&run.job_id)
            .map_err(|_| "xingshi.formal_job_recovery_failed")?;
        if run.status == FormalRunStatus::Cancelled {
            if let Some(job) = queued.as_ref().filter(|job| job.state == JobState::Cancelled) {
                observe_formal_model_cancellation(app, &run, job, now_unix_ms);
            }
            continue;
        }
        if let Some(job) = queued.as_ref()
            && matches!(job.state, JobState::Cancelled | JobState::Failed)
            && model_dispatch::require_accounted(job, store, &state.artifact_store, &run).is_err()
        {
            // Preserve this period for reconciliation without blocking the
            // rest of the supervisor page or creating a new business run.
            continue;
        }
        match queued {
            None if run.status != FormalRunStatus::Failed => {
                enqueue_formal_job(queue, &run, ipc::fresh_trace()?, person_id, now_unix_ms)
                    .map_err(|_| "xingshi.formal_job_recovery_failed")?;
            }
            None => {}
            Some(job) if job.state == JobState::Cancelled => {
                let cancelled_run = if run.status == FormalRunStatus::Cancelled { run.clone() } else {
                    store.cancel_run(&run.run_id, "xingshi.formal.cancel.user", now_unix_ms.max(run.updated_at_unix_ms))
                        .map_err(|_| "xingshi.formal_run_cancel_failed")?
                };
                observe_formal_model_cancellation(app, &cancelled_run, &job, now_unix_ms);
                settle_terminal_organizer_plan(
                    store,
                    &cancelled_run,
                    "xingshi.formal.cancel.user",
                    now_unix_ms.max(cancelled_run.updated_at_unix_ms),
                )?;
            }
            Some(job) if job.state == JobState::Failed => {
                // Queue Failed is already durable. Notification admission must
                // neither depend on organizer settlement nor change its outcome.
                match formal_terminal_failure_notice(&run, &job, owner) {
                    Ok(notice) => state.enqueue_terminal_notice(notice),
                    Err(code) => {
                        if let Ok(outbox) = state.notice_outbox.as_ref() {
                            outbox.record_error(None, code);
                        }
                    }
                }
                store
                    .reconcile_terminal_job_failure(
                        workspace_id,
                        &run.run_id,
                        job.revision,
                        now_unix_ms.max(run.updated_at_unix_ms),
                    )
                    .map_err(|_| "xingshi.formal_run_failure_reconcile_failed")?;
                let terminal_run = store
                    .get_run(&run.run_id)
                    .map_err(|_| "xingshi.formal_database_unavailable")?
                    .ok_or("xingshi.formal_run_not_found")?;
                settle_terminal_organizer_plan(
                    store,
                    &terminal_run,
                    "xingshi.formal.queue_failed",
                    now_unix_ms.max(terminal_run.updated_at_unix_ms),
                )?;
            }
            Some(job) if job.state == JobState::Succeeded => {
                return Err("xingshi.formal_queue_run_integrity_mismatch");
            }
            Some(_) => {}
        }
    }
    Ok(())
}

fn formal_terminal_failure_notice(
    run: &FormalRunRecord,
    job: &JobRecord,
    owner: &BasicStoreRecoveryOwner,
) -> Result<crate::xingshi_notice::XingshiNotice, &'static str> {
    let expected_job =
        yichen_xingshi_runtime::build_formal_job(run, job.trace.clone(), &owner.person_id)
            .map_err(|_| "xingshi.notice_terminal_binding_invalid")?;
    if job.state != JobState::Failed
        || job.workspace_id != owner.database_workspace_id
        || run.workspace_id != owner.database_workspace_id
        || run.job_id != job.job_id
        || job.created_by != owner.person_id
        || job.job_type != expected_job.job_type
    {
        return Err("xingshi.notice_terminal_binding_invalid");
    }
    let step = job
        .current_step_id
        .as_ref()
        .and_then(|id| job.steps.iter().find(|step| &step.step_id == id))
        .or_else(|| {
            job.steps
                .iter()
                .rev()
                .find(|step| step.state == yichen_contracts::JobStepState::Failed)
        });
    let code = job
        .error
        .as_ref()
        .map(|error| error.code.as_str())
        .or(run.error_code.as_deref())
        .filter(|code| {
            !code.is_empty()
                && code.len() <= 160
                && code
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
        })
        .unwrap_or("xingshi.formal.failure_detail_unavailable");
    crate::xingshi_notice::XingshiNotice::new(
        "formal_failed",
        format!("{}:{}", job.job_id, job.revision),
        owner.person_id.clone(),
        owner.personal_workspace_id.clone(),
        job.updated_at_unix_ms,
        json!({
            "database_workspace_id": run.workspace_id, "formal_run_id": run.run_id,
            "queue_job_id": job.job_id, "queue_revision": job.revision, "queue_state": "failed",
            "task_kind": run.task_kind, "period_key": run.period_key,
            "step_id": step.map(|step| &step.step_id), "operation": step.map(|step| &step.operation),
            "attempt_count": step.map(|step| step.attempt), "max_attempts": step.map(|step| step.max_attempts),
            "error_code": code,
        }),
    )
}

fn is_uncertain_model_invocation_code(code: &str) -> bool {
    code == HUB_AGENT_MODEL_INVOCATION_UNCERTAIN
}

struct DesktopFormalJobHandler<R: Runtime = tauri::Wry> {
    app: AppHandle<R>,
    artifacts: FormalHostArtifactStore,
    debug_sink: Arc<FormalDebugSink>,
}

#[derive(Clone, Debug)]
struct FormalExecutionFailure {
    code: String,
    step_status: FormalStepStatus,
    category: ErrorCategory,
    retryability: Retryability,
    retry_after_ms: Option<u64>,
    stopped: bool,
}

impl FormalExecutionFailure {
    fn should_finish_formal_step(&self) -> bool {
        self.retryability != Retryability::Automatic
    }

    fn for_script_attempt(mut self) -> Self {
        if is_uncertain_model_invocation_code(&self.code) {
            // The physical invocation remains fail-closed. Only the durable
            // formal step may issue a fresh attempt within the queue's fixed
            // attempt budget. A failed chain is never restarted here.
            self.category = ErrorCategory::DependencyUnavailable;
            self.retryability = Retryability::Automatic;
            self.retry_after_ms = self.retry_after_ms.or(Some(30_000));
        }
        self
    }

    fn failed(code: &'static str) -> Self {
        let (category, retryability, retry_after_ms) = formal_failure_policy(code);
        Self {
            code: code.to_owned(),
            step_status: FormalStepStatus::Failed,
            category,
            retryability,
            retry_after_ms,
            stopped: false,
        }
    }

    fn sidecar(code: String, retryable: bool, retry_after_ms: Option<u64>) -> Self {
        Self {
            code,
            step_status: FormalStepStatus::Failed,
            category: if retryable {
                ErrorCategory::DependencyUnavailable
            } else {
                ErrorCategory::Validation
            },
            retryability: if retryable {
                Retryability::Automatic
            } else {
                Retryability::Manual
            },
            retry_after_ms: if retryable {
                retry_after_ms.or(Some(30_000))
            } else {
                None
            },
            stopped: false,
        }
    }

    fn from_sidecar(failure: XingshiFormalSidecarFailure) -> Self {
        Self::sidecar(failure.code, failure.retryable, failure.retry_after_ms)
    }

    fn from_backup_error(error: XingshiFormalError) -> Self {
        Self::from_backup_error_kind(error.kind(), error.diagnostic_code())
    }

    fn from_backup_error_kind(kind: XingshiFormalErrorKind, diagnostic_code: &'static str) -> Self {
        match kind {
            XingshiFormalErrorKind::StorageUnavailable
            | XingshiFormalErrorKind::BackupUnavailable
            | XingshiFormalErrorKind::SidecarUnavailable => Self {
                code: "xingshi.formal_backup_temporarily_unavailable".to_owned(),
                step_status: FormalStepStatus::Failed,
                category: ErrorCategory::TemporarilyUnavailable,
                retryability: Retryability::Automatic,
                retry_after_ms: Some(30_000),
                stopped: false,
            },
            XingshiFormalErrorKind::Conflict | XingshiFormalErrorKind::InvalidTransition => {
                Self {
                    code: "xingshi.formal_backup_conflict_active_work".to_owned(),
                    // The condition belongs to the attempted backup, not to
                    // the lifetime of its formal run. Leaving this step
                    // blocked makes it look like active work to the next
                    // backup forever; a later organizer attempt is the retry.
                    step_status: FormalStepStatus::Failed,
                    category: ErrorCategory::Conflict,
                    retryability: Retryability::AfterCondition,
                    retry_after_ms: None,
                    stopped: false,
                }
            }
            XingshiFormalErrorKind::StorageIntegrity | XingshiFormalErrorKind::BackupIntegrity => {
                Self::failed(diagnostic_code)
            }
            XingshiFormalErrorKind::NotFound => {
                Self::failed("xingshi.formal_backup_source_not_found")
            }
            XingshiFormalErrorKind::InvalidRequest => {
                Self::failed("xingshi.formal_backup_request_invalid")
            }
            XingshiFormalErrorKind::CognitionQueryUnavailable => {
                Self::failed("xingshi.formal_backup_dependency_unavailable")
            }
        }
    }

    fn stopped() -> Self {
        Self {
            code: "xingshi.formal_job_stopped".to_owned(),
            step_status: FormalStepStatus::Cancelled,
            category: ErrorCategory::Conflict,
            retryability: Retryability::Never,
            retry_after_ms: None,
            stopped: true,
        }
    }
}

fn formal_failure_policy(code: &str) -> (ErrorCategory, Retryability, Option<u64>) {
    match code {
        "xingshi.formal_database_unavailable"
        | "xingshi.formal_artifact_store_unavailable"
        | "xingshi.formal_job_heartbeat_failed"
        | "xingshi.formal_runtime_stopping"
        | "xingshi.formal_sidecar_cancelled"
        | "xingshi.formal_sidecar_timeout"
        | "xingshi.formal.prepare_failed"
        | "xingshi.formal.submit_failed"
        | "xingshi.formal.binding_failed"
        | "beichen.runtime_not_started"
        | "beichen.runtime_unavailable"
        | "beichen.not_running"
        | "beichen.protocol_failed"
        | "beichen.protocol_timed_out"
        | "beichen.protocol_disconnected"
        | "beichen.request_timed_out"
        | "xingshi.formal_host_checkpoint_interrupted" => (
            ErrorCategory::TemporarilyUnavailable,
            Retryability::Automatic,
            Some(if code == "xingshi.formal_host_checkpoint_interrupted" {
                250
            } else {
                30_000
            }),
        ),
        value
            if value.contains("integrity")
                || value.contains("binding_mismatch")
                || value.contains("hash_mismatch") =>
        {
            (ErrorCategory::Integrity, Retryability::Manual, None)
        }
        _ => (ErrorCategory::Validation, Retryability::Manual, None),
    }
}

fn require_execution_lease(context: &JobExecutionContext) -> Result<(), FormalExecutionFailure> {
    context.lease_fence().map_err(|error| {
        formal_worker_diagnostic(
            context,
            "execution_lease_rejected",
            if error.kind() == JobQueueErrorKind::LeaseRejected {
                "lease_rejected"
            } else {
                "queue_failed"
            },
        );
        if error.kind() == JobQueueErrorKind::LeaseRejected || context.execution_cancelled() {
            FormalExecutionFailure::stopped()
        } else {
            FormalExecutionFailure::failed("xingshi.formal_job_heartbeat_failed")
        }
    })
}

fn formal_worker_diagnostic(context: &JobExecutionContext, stage: &str, detail: &str) {
    context.trace_formal_boundary(stage, detail);
}

fn require_execution_lease_guard(
    guard: &JobExecutionLeaseGuard,
) -> Result<(), FormalExecutionFailure> {
    guard.lease_fence().map_err(|error| {
        if error.kind() == JobQueueErrorKind::LeaseRejected || guard.execution_cancelled() {
            FormalExecutionFailure::stopped()
        } else {
            FormalExecutionFailure::failed("xingshi.formal_job_heartbeat_failed")
        }
    })
}

fn execution_lease_fence(
    context: &JobExecutionContext,
    step_kind: FormalStepKind,
) -> FormalExecutionLeaseFence {
    FormalExecutionLeaseFence {
        job_id: context.job().job_id.clone(),
        worker_id: context.worker_id().to_owned(),
        step_id: context.step().step_id.clone(),
        step_kind,
        attempt: context.step().attempt,
    }
}

struct FormalStepCompletion {
    status: FormalStepStatus,
    output_sha256: String,
    output_artifact_ref: Option<String>,
    beichen_run_id: Option<String>,
}

impl<R: Runtime> JobStepHandler for DesktopFormalJobHandler<R> {
    fn preserve_cancellation_on_success(&self) -> bool { true }

    fn diagnostic_enabled(&self) -> bool {
        self.debug_sink.enabled()
    }

    fn diagnostic(&self, event: JobStepDiagnostic<'_>) {
        self.debug_sink
            .record(event.stage, Some(&event), event.reason_code);
    }

    fn execute(&self, context: &mut JobExecutionContext) -> JobStepOutcome {
        formal_worker_diagnostic(context, "handler_enter", "");
        let _online_operation = match self
            .app
            .state::<DesktopXingshiFormalState>()
            .begin_online_operation()
        {
            Ok(operation) => operation,
            Err(code) => {
                formal_worker_diagnostic(context, "online_gate_stopped", code);
                return JobStepOutcome::Stopped;
            }
        };
        let progress =
            match TaskProgress::new(0, Some(1), Some("xingshi.formal.running".to_owned())) {
                Ok(progress) => progress,
                Err(_) => {
                    return self.failed_outcome(
                        &context.job().trace,
                        FormalExecutionFailure::failed("xingshi.formal_progress_invalid"),
                    );
                }
            };
        let checkpoint_ref = context.step().checkpoint_ref.clone();
        formal_worker_diagnostic(context, "handler_safe_point_begin", "");
        match context.safe_point(progress, checkpoint_ref) {
            Ok(JobControl::Paused) => return JobStepOutcome::Stopped,
            Ok(JobControl::Cancelled) => {
                let result = cancel_formal_run_for_job(
                    &self.app,
                    &context.job().job_id,
                    "xingshi.formal.cancel.user",
                    ipc::unix_time_ms().unwrap_or(context.job().updated_at_unix_ms),
                );
                return match result {
                    Ok(()) => JobStepOutcome::Stopped,
                    Err(code) => self
                        .failed_outcome(&context.job().trace, FormalExecutionFailure::failed(code)),
                };
            }
            Ok(JobControl::Continue) => {}
            Err(error) => {
                formal_worker_diagnostic(
                    context,
                    "handler_safe_point_failed",
                    &format!("{:?}", error.kind()),
                );
                return self.failed_outcome(
                    &context.job().trace,
                    FormalExecutionFailure::failed("xingshi.formal_job_heartbeat_failed"),
                );
            }
        }
        formal_worker_diagnostic(context, "handler_safe_point_ready", "");
        if context.execution_cancelled() {
            formal_worker_diagnostic(context, "handler_cancelled", "");
            return JobStepOutcome::Stopped;
        }
        // Resolve the immutable formal execution identity once for this leased
        // step. Health publication may run hundreds of times while a model is
        // pending, so it must never rediscover the run through PostgreSQL.
        let run = match self.run(context) {
            Ok(run) => run,
            Err(error) => return self.failed_outcome(&context.job().trace, error),
        };
        if let Err(code) = enqueue_task_start_for_run(&self.app, &run, &context.job().created_by) {
            if !task_boundary_notice_failure_can_defer(code) {
                return self.failed_outcome(&context.job().trace, FormalExecutionFailure::failed(code));
            }
            match self.app.state::<DesktopXingshiFormalState>().notice_outbox.as_ref() {
                Ok(outbox) => outbox.record_error(None, code),
                Err(_) => eprintln!("YICHEN-XINGSHI-NOTICE-UNAVAILABLE:{code}"),
            }
        }
        self.update_health(context, &run.run_id);
        let operation = context.step().operation.clone();
        let result = match operation.as_str() {
            "xingshi.formal.preflight" => self.execute_preflight(context, &run),
            "xingshi.formal.source_manifest" => self.execute_source_manifest(context, &run),
            "xingshi.formal.daily_event"
            | "xingshi.formal.daily_cognition_and_temporary_knowledge"
            | "xingshi.formal.daily_relationship_and_organization"
            | "xingshi.formal.weekly_journal_write"
            | "xingshi.formal.monthly_journal_write"
            | "xingshi.formal.yearly_journal_write" => self.execute_business_node(context, &run),
            "xingshi.formal.commit" => self.execute_commit(context, &run),
            "xingshi.formal.backup" => self.execute_backup(context, &run),
            "xingshi.formal.finalize" => self.execute_finalize(context, &run),
            _ => Err(FormalExecutionFailure::failed(
                "xingshi.formal_operation_unsupported",
            )),
        };
        if yichen_jobs::has_pending_effect_dispatch(context.job()) {
            self.clear_current_health();
            return JobStepOutcome::Stopped;
        }
        if result.is_err() && !context.execution_cancelled() && context.take_queue_control_requested() {
            match context.safe_point(context.job().progress.clone(), None) {
                Ok(JobControl::Cancelled) => {
                    let _ = cancel_formal_run_for_job(&self.app, &context.job().job_id,
                        "xingshi.formal.cancel.user", ipc::unix_time_ms().unwrap_or(context.job().updated_at_unix_ms));
                    return JobStepOutcome::Stopped;
                }
                Ok(JobControl::Paused) => return JobStepOutcome::Stopped,
                Ok(JobControl::Continue) => {}
                Err(_) if context.execution_cancelled() => return JobStepOutcome::Stopped,
                Err(_) => return self.failed_outcome(&context.job().trace,
                    FormalExecutionFailure::failed("xingshi.formal_job_heartbeat_failed")),
            }
        }
        match result {
            Ok(()) => {
                self.clear_current_health();
                JobStepOutcome::Succeeded(
                    TaskProgress::new(1, Some(1), Some("xingshi.formal.step_completed".to_owned()))
                        .expect("static formal progress is valid"),
                )
            }
            Err(error) if error.stopped => {
                formal_worker_diagnostic(context, "handler_stopped", &error.code);
                JobStepOutcome::Stopped
            }
            Err(error) => {
                formal_worker_diagnostic(context, "handler_failed", &error.code);
                self.failed_outcome(&context.job().trace, error)
            }
        }
    }
}

impl<R: Runtime> DesktopFormalJobHandler<R> {
    fn save_model_recovery_checkpoint(
        &self, context: &JobExecutionContext, checkpoint: &mut FormalRunCheckpoint,
    ) -> Result<(), FormalExecutionFailure> {
        context.lease_guard().with_recovery_checkpoint_fence(|| self.artifacts.save_checkpoint(checkpoint))
            .map_err(|_| FormalExecutionFailure::stopped())?
            .map_err(FormalExecutionFailure::failed)
    }

    fn save_json_fenced(
        &self,
        context: &JobExecutionContext,
        value: &Value,
    ) -> Result<(String, String), FormalExecutionFailure> {
        context
            .lease_guard()
            .with_lease_fence(|| self.artifacts.save_json(value))
            .map_err(|error| {
                if error.kind() == JobQueueErrorKind::LeaseRejected || context.execution_cancelled()
                {
                    FormalExecutionFailure::stopped()
                } else {
                    FormalExecutionFailure::failed("xingshi.formal_job_heartbeat_failed")
                }
            })?
            .map_err(FormalExecutionFailure::failed)
    }

    fn save_checkpoint_fenced(
        &self,
        context: &JobExecutionContext,
        checkpoint: &mut FormalRunCheckpoint,
    ) -> Result<(), FormalExecutionFailure> {
        context
            .lease_guard()
            .with_lease_fence(|| self.artifacts.save_checkpoint(checkpoint))
            .map_err(|error| {
                if error.kind() == JobQueueErrorKind::LeaseRejected || context.execution_cancelled()
                {
                    FormalExecutionFailure::stopped()
                } else {
                    FormalExecutionFailure::failed("xingshi.formal_job_heartbeat_failed")
                }
            })?
            .map_err(FormalExecutionFailure::failed)
    }

    fn run(
        &self,
        context: &JobExecutionContext,
    ) -> Result<FormalRunRecord, FormalExecutionFailure> {
        self.app
            .state::<DesktopPostgresState>()
            .xingshi_formal()
            .map_err(FormalExecutionFailure::failed)?
            .get_run_by_job_id(&context.job().job_id)
            .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_database_unavailable"))?
            .ok_or_else(|| FormalExecutionFailure::failed("xingshi.formal_run_not_found"))
    }

    fn execute_preflight(
        &self,
        context: &mut JobExecutionContext,
        run: &FormalRunRecord,
    ) -> Result<(), FormalExecutionFailure> {
        let input = step_input_sha256(&json!({
            "run_id": run.run_id,
            "task_kind": run.task_kind,
            "period_key": run.period_key,
            "route": run.route,
        }))?;
        let postgres = self.app.state::<DesktopPostgresState>();
        let store = postgres
            .xingshi_formal()
            .map_err(FormalExecutionFailure::failed)?;
        self.execute_store_step(
            &store,
            context.lease_guard(),
            run,
            context.step().step_id.clone(),
            context.step().attempt,
            FormalStepKind::Preflight,
            input,
            Vec::new(),
            || {
                let value = json!({
                    "run_id": run.run_id,
                    "task_kind": run.task_kind,
                    "period_key": run.period_key,
                    "preflight": "satisfied",
                });
                let (artifact_ref, output_sha256) = self.save_json_fenced(context, &value)?;
                Ok(FormalStepCompletion {
                    status: FormalStepStatus::Completed,
                    output_sha256,
                    output_artifact_ref: Some(artifact_ref),
                    beichen_run_id: None,
                })
            },
        )?;
        Ok(())
    }

    fn execute_source_manifest(
        &self,
        context: &mut JobExecutionContext,
        run: &FormalRunRecord,
    ) -> Result<(), FormalExecutionFailure> {
        execute_source_manifest_step(self, context, run)
    }

    fn execute_business_node(
        &self,
        context: &mut JobExecutionContext,
        run: &FormalRunRecord,
    ) -> Result<(), FormalExecutionFailure> {
        execute_business_node_step(self, context, run)
    }

    fn execute_commit(
        &self,
        context: &mut JobExecutionContext,
        run: &FormalRunRecord,
    ) -> Result<(), FormalExecutionFailure> {
        execute_staged_commit_step(self, context, run)
    }

    fn execute_backup(
        &self,
        context: &mut JobExecutionContext,
        run: &FormalRunRecord,
    ) -> Result<(), FormalExecutionFailure> {
        let repair_run = (run.trigger_kind == "recovery_repair")
            .then(|| (run.workspace_id.clone(), run.run_id.clone()));
        let result = execute_backup_step(self, context, run);
        if result.is_err()
            && let Some((workspace_id, run_id)) = repair_run
        {
            let _ = self
                .app
                .state::<DesktopXingshiRecoveryState>()
                .mark_repair_failed(
                    &workspace_id,
                    Some(&run_id),
                    ipc::unix_time_ms().unwrap_or(1),
                );
        }
        result
    }

    fn execute_finalize(
        &self,
        context: &mut JobExecutionContext,
        run: &FormalRunRecord,
    ) -> Result<(), FormalExecutionFailure> {
        let context = &*context;
        finalize_before_followup(
            || execute_finalize_step(self, context, run),
            || {
                if run.task_kind == FormalTaskKind::DailyCognitionAndTemporaryKnowledge {
                    execute_completed_cognition_followup(self, context, run)
                } else {
                    Ok(())
                }
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_store_step<F>(
        &self,
        store: &PostgresXingshiFormalStore,
        lease_guard: JobExecutionLeaseGuard,
        run: &FormalRunRecord,
        step_id: String,
        attempt: u32,
        step_kind: FormalStepKind,
        input_sha256: String,
        input_artifact_refs: Vec<String>,
        operation: F,
    ) -> Result<yichen_xingshi_runtime::FormalStepRecord, FormalExecutionFailure>
    where
        F: FnOnce() -> Result<FormalStepCompletion, FormalExecutionFailure>,
    {
        require_execution_lease_guard(&lease_guard)?;
        let execution_fence = FormalExecutionLeaseFence {
            job_id: lease_guard.job_id().to_owned(),
            worker_id: lease_guard.worker_id().to_owned(),
            step_id: lease_guard.step_id().to_owned(),
            step_kind,
            attempt,
        };
        let started = store
            .start_step_fenced(
                StartStepRequest {
                    run_id: run.run_id.clone(),
                    step_id: step_id.clone(),
                    step_kind,
                    attempt,
                    input_sha256: input_sha256.clone(),
                    input_artifact_refs,
                    now_unix_ms: ipc::unix_time_ms().map_err(FormalExecutionFailure::failed)?,
                },
                &execution_fence,
            )
            .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_step_start_failed"))?;
        if matches!(
            started.status,
            FormalStepStatus::Completed | FormalStepStatus::CompletedNoop
        ) {
            return Ok(started);
        }
        match operation() {
            Ok(completion) => {
                require_execution_lease_guard(&lease_guard)?;
                store
                    .finish_step_fenced(
                        FinishStepRequest {
                            run_id: run.run_id.clone(),
                            step_id,
                            attempt,
                            input_sha256,
                            status: completion.status,
                            output_sha256: Some(completion.output_sha256),
                            output_artifact_ref: completion.output_artifact_ref,
                            beichen_run_id: completion.beichen_run_id,
                            error_code: None,
                            now_unix_ms: ipc::unix_time_ms()
                                .map_err(FormalExecutionFailure::failed)?,
                        },
                        &execution_fence,
                    )
                    .map_err(|_| {
                        FormalExecutionFailure::failed("xingshi.formal_step_finish_failed")
                    })
            }
            Err(error) => {
                let error = error.for_script_attempt();
                if error.stopped || lease_guard.execution_cancelled() {
                    return Err(FormalExecutionFailure::stopped());
                }
                require_execution_lease_guard(&lease_guard)?;
                // The queue owns automatic retry state. Keep the formal step
                // running while fail_step decides whether its attempt budget
                // permits a retry. The supervisor reconciles an exhausted
                // queue failure instead of extending that budget.
                if error.should_finish_formal_step() {
                    let settled_at_unix_ms = ipc::unix_time_ms().unwrap_or(1);
                    let fallback_error_code = error.code.clone();
                    store
                        .finish_step_fenced(
                            FinishStepRequest {
                                run_id: run.run_id.clone(),
                                step_id,
                                attempt,
                                input_sha256,
                                status: error.step_status,
                                output_sha256: None,
                                output_artifact_ref: None,
                                beichen_run_id: None,
                                error_code: Some(error.code.to_owned()),
                                now_unix_ms: settled_at_unix_ms,
                            },
                            &execution_fence,
                        )
                        .map_err(|_| {
                            FormalExecutionFailure::failed("xingshi.formal_step_finish_failed")
                        })?;
                    observe_current_cognition_chain(
                        &self.app,
                        |recorder, person_id, workspace_id, observed| {
                            recorder.record_formal_terminated_before_commit(
                                person_id,
                                workspace_id,
                                &run.run_id,
                                observed,
                            );
                        },
                    );
                    if let Ok(Some(terminal_run)) = store.get_run(&run.run_id)
                        && let Err(code) = settle_terminal_organizer_plan(
                            store,
                            &terminal_run,
                            &fallback_error_code,
                            settled_at_unix_ms,
                        )
                    {
                        self.debug_sink.record(
                            "organizer_terminal_settle_failed",
                            Some(&JobStepDiagnostic {
                                stage: "organizer_terminal_settle_failed",
                                reason_code: code,
                                job_id: lease_guard.job_id(),
                                step_id: lease_guard.step_id(),
                                attempt,
                            }),
                            code,
                        );
                    }
                }
                Err(error)
            }
        }
    }

    fn update_health(&self, context: &JobExecutionContext, run_id: &str) {
        let state = self.app.state::<DesktopXingshiFormalState>();
        let now = ipc::unix_time_ms().unwrap_or(1);
        let current_job_id = context.job().job_id.clone();
        if let Ok(mut inner) = state.inner.lock() {
            inner.health.worker_heartbeat_unix_ms = Some(now);
            inner.health.current_job_id = Some(current_job_id);
            inner.health.current_run_id = Some(run_id.to_owned());
            inner.health.current_lease_observed_unix_ms = Some(now);
        }
    }

    fn clear_current_health(&self) {
        let state = self.app.state::<DesktopXingshiFormalState>();
        if let Ok(mut inner) = state.inner.lock() {
            inner.health.current_job_id = None;
            inner.health.current_run_id = None;
            inner.health.current_lease_observed_unix_ms = None;
            inner.health.last_success_unix_ms = ipc::unix_time_ms().ok();
        }
    }

    fn failed_outcome(
        &self,
        trace: &TraceContext,
        failure: FormalExecutionFailure,
    ) -> JobStepOutcome {
        if let Ok(mut inner) = self.app.state::<DesktopXingshiFormalState>().inner.lock() {
            inner.health.last_error_code = Some(failure.code.clone());
            inner.health.blocked_reason =
                (failure.step_status == FormalStepStatus::Blocked).then(|| failure.code.clone());
        }
        let error = formal_failure_envelope(trace, &failure);
        JobStepOutcome::Failed {
            error,
            retry_after_ms: failure.retry_after_ms,
        }
    }
}

fn formal_failure_envelope(
    trace: &TraceContext,
    failure: &FormalExecutionFailure,
) -> ErrorEnvelope {
    let code = if failure.code.starts_with("HUB-") {
        "xingshi.formal.sidecar_failed"
    } else {
        failure.code.as_str()
    };
    let mut error = ErrorEnvelope::new(
        code,
        failure.category,
        format!("error.{code}"),
        failure.retryability,
        ErrorSeverity::Error,
        trace.trace_id.clone(),
    )
    .unwrap_or_else(|_| {
        ErrorEnvelope::new(
            "xingshi.formal.execution_failed",
            ErrorCategory::Internal,
            "error.xingshi.formal.execution_failed",
            Retryability::Manual,
            ErrorSeverity::Error,
            trace.trace_id.clone(),
        )
        .expect("static formal error envelope is valid")
    });
    if error.code != failure.code {
        error.cause_code = Some(failure.code.clone());
        if error.validate().is_err() {
            error.cause_code = None;
        }
    }
    error
}

fn step_input_sha256(value: &Value) -> Result<String, FormalExecutionFailure> {
    canonical_value_sha256(value)
}

fn execute_source_manifest_step<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &mut JobExecutionContext,
    run: &FormalRunRecord,
) -> Result<(), FormalExecutionFailure> {
    formal_worker_diagnostic(context, "source_enter", "");
    let postgres = handler.app.state::<DesktopPostgresState>();
    let store = postgres
        .xingshi_formal()
        .map_err(FormalExecutionFailure::failed)?;
    let mut checkpoint = handler
        .artifacts
        .load_or_new_checkpoint(&run.run_id)
        .map_err(FormalExecutionFailure::failed)?;
    let recovered_source = if let Some(source) = checkpoint.source_binding.clone() {
        Some(source)
    } else {
        formal_worker_diagnostic(context, "source_binding_read_begin", "");
        let source = store
            .get_source_binding(&run.run_id)
            .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_source_recovery_failed"))?;
        formal_worker_diagnostic(
            context,
            "source_binding_read_end",
            if source.is_some() { "found" } else { "absent" },
        );
        if let Some(source) = source.as_ref() {
            checkpoint.source_binding = Some(source.clone());
            handler.save_checkpoint_fenced(context, &mut checkpoint)?;
        }
        source
    };
    let formal_memory_source_task = matches!(
        run.task_kind,
        FormalTaskKind::WeeklyJournal
            | FormalTaskKind::MonthlyJournal
            | FormalTaskKind::YearlyJournal
            | FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization
    );
    if let Some(source) = recovered_source.as_ref() {
        let compatible = match run.task_kind {
            FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization => {
                matches!(
                    source,
                    FormalSourceBindingReceipt::FormalMemoryBundle { .. }
                )
            }
            FormalTaskKind::WeeklyJournal => matches!(
                source,
                FormalSourceBindingReceipt::FormalMemoryBundle { .. }
            ),
            FormalTaskKind::MonthlyJournal | FormalTaskKind::YearlyJournal => {
                matches!(
                    source,
                    FormalSourceBindingReceipt::HostBusinessBundle { .. }
                )
            }
            FormalTaskKind::MonthlyBackup => false,
        };
        if !compatible {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_source_binding_mismatch",
            ));
        }
    }

    let host_business_source_task = matches!(
        run.task_kind,
        FormalTaskKind::MonthlyJournal | FormalTaskKind::YearlyJournal
    );
    // Every reflection period freezes its own concrete memories. Month/year
    // additionally freeze any valid lower-level journals into the same source.
    let prepared_memory_bundle: Option<AcceptedFormalMemoryBundleReceipt> =
        if recovered_source.is_none() && formal_memory_source_task {
            require_execution_lease(context)?;
            formal_worker_diagnostic(context, "source_freeze_begin", "");
            let freeze_started = Instant::now();
            Some(
                postgres
                    .xingshi_business_sources()
                    .map_err(FormalExecutionFailure::failed)?
                    .freeze_accepted_formal_memory_source_bundle(&run.run_id)
                    .map_err(|error| {
                        formal_worker_diagnostic(
                            context,
                            "source_freeze_failed",
                            &format!(
                                "reason={} stage={} elapsed_ms={}",
                                error.diagnostic_code(),
                                error.diagnostic_stage().unwrap_or("unspecified"),
                                freeze_started.elapsed().as_millis(),
                            ),
                        );
                        FormalExecutionFailure::failed("xingshi.formal_memory_source_freeze_failed")
                    })?,
            )
        } else {
            None
        };
    formal_worker_diagnostic(
        context,
        "source_freeze_end",
        if prepared_memory_bundle.is_some() {
            "prepared"
        } else {
            "not_needed"
        },
    );
    let prepared_business_bundle = if recovered_source.is_none() && host_business_source_task {
        let memory_bundle = prepared_memory_bundle.as_ref().ok_or_else(|| {
            FormalExecutionFailure::failed("xingshi.formal_memory_source_missing")
        })?;
        let freeze_started = Instant::now();
        Some(
            postgres
                .xingshi_business_sources()
                .map_err(FormalExecutionFailure::failed)?
                .freeze_with_accepted_memory_bundle(
                    postgres
                        .xingshi_schedule_probe()
                        .map_err(FormalExecutionFailure::failed)?
                        .business_source_freeze_request(run, memory_bundle.receipt())?,
                    memory_bundle,
                )
                .map_err(|error| {
                    formal_worker_diagnostic(
                        context,
                        "business_source_freeze_failed",
                        &format!(
                            "reason={} stage={} elapsed_ms={}",
                            error.diagnostic_code(),
                            error.diagnostic_stage().unwrap_or("unspecified"),
                            freeze_started.elapsed().as_millis(),
                        ),
                    );
                    FormalExecutionFailure::failed("xingshi.formal_business_source_freeze_failed")
                })?,
        )
    } else {
        None
    };
    let accepted_prepare_request: Option<AcceptedFormalPrepareRequest> = if let Some(bundle) =
        prepared_business_bundle.as_ref()
    {
        Some(
            FormalPrepareRequest::for_accepted_host_business_bundle(run, bundle).map_err(|_| {
                FormalExecutionFailure::failed("xingshi.formal_prepare_request_invalid")
            })?,
        )
    } else if let Some(bundle) = prepared_memory_bundle.as_ref() {
        Some(
            FormalPrepareRequest::for_accepted_formal_memory_source_bundle(run, bundle).map_err(
                |_| FormalExecutionFailure::failed("xingshi.formal_prepare_request_invalid"),
            )?,
        )
    } else {
        None
    };
    let prepare_request = if let Some(source) = recovered_source.as_ref() {
        match source {
            FormalSourceBindingReceipt::FormalMemoryBundle { bundle, .. } => Some(
                FormalPrepareRequest::for_persisted_formal_memory_source_bundle(run, bundle)
                    .map_err(|_| {
                        FormalExecutionFailure::failed("xingshi.formal_prepare_request_invalid")
                    })?,
            ),
            FormalSourceBindingReceipt::HostBusinessBundle { bundle, .. } => Some(
                FormalPrepareRequest::for_persisted_host_business_bundle(run, bundle).map_err(
                    |_| FormalExecutionFailure::failed("xingshi.formal_prepare_request_invalid"),
                )?,
            ),
        }
    } else if let Some(accepted) = accepted_prepare_request.as_ref() {
        Some(accepted.request().clone())
    } else {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_prepare_request_invalid",
        ));
    };
    let input_value = if let Some(request) = prepare_request.as_ref() {
        serde_json::to_value(request)
    } else if let Some(source) = recovered_source.as_ref() {
        serde_json::to_value(source)
    } else {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_prepare_request_invalid",
        ));
    }
    .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_prepare_request_invalid"))?;
    let input_sha256 = step_input_sha256(&input_value)?;
    let input_refs = prepare_request
        .as_ref()
        .and_then(|request| {
            request
                .formal_memory_source_bundle
                .as_ref()
                .map(|bundle| bundle.bundle_id.clone())
                .or_else(|| {
                    request
                        .host_business_bundle
                        .as_ref()
                        .map(|bundle| bundle.bundle_id.clone())
                })
        })
        .map(|bundle_id| vec![bundle_id])
        .unwrap_or_default();
    formal_worker_diagnostic(context, "source_store_step_begin", "");
    handler.execute_store_step(
        &store,
        context.lease_guard(),
        run,
        context.step().step_id.clone(),
        context.step().attempt,
        FormalStepKind::SourceManifest,
        input_sha256.clone(),
        input_refs,
        || {
            let source = if let Some(source) = recovered_source.clone() {
                source
            } else {
                let prepare_request = prepare_request.as_ref().ok_or_else(|| {
                    FormalExecutionFailure::failed("xingshi.formal_prepare_request_invalid")
                })?;
                let response = handler
                    .app
                    .state::<DesktopBeichenState>()
                    .xingshi_formal_prepare(
                        &context.job().trace,
                        prepare_request,
                        context.cancellation_token().as_ref(),
                    )
                    .map_err(FormalExecutionFailure::from_sidecar)?;
                let source = match (run.task_kind, response) {
                    (
                        FormalTaskKind::WeeklyJournal
                        | FormalTaskKind::DailyEvent
                        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
                        | FormalTaskKind::DailyRelationshipAndOrganization,
                        FormalPrepareResponse::SidecarManifest(receipt),
                    ) => {
                        let accepted_request =
                            accepted_prepare_request.as_ref().ok_or_else(|| {
                                FormalExecutionFailure::failed(
                                    "xingshi.formal_prepare_request_invalid",
                                )
                            })?;
                        let receipt = validate_sidecar_manifest_receipt_for_accepted_request(
                            accepted_request,
                            *receipt,
                        )
                        .map_err(|_| {
                            FormalExecutionFailure::failed("xingshi.formal_prepare_receipt_invalid")
                        })?
                        .into_receipt();
                        let bundle = prepared_memory_bundle.clone().ok_or_else(|| {
                            FormalExecutionFailure::failed("xingshi.formal_memory_source_missing")
                        })?;
                        FormalSourceBindingReceipt::FormalMemoryBundle {
                            bundle: Box::new(bundle.into_receipt()),
                            manifest: Box::new(receipt),
                        }
                    }
                    (
                        FormalTaskKind::MonthlyJournal | FormalTaskKind::YearlyJournal,
                        FormalPrepareResponse::HostBusinessProjection(reading_view),
                    ) => {
                        let bundle = prepared_business_bundle.clone().ok_or_else(|| {
                            FormalExecutionFailure::failed("xingshi.formal_business_source_missing")
                        })?;
                        validate_restricted_reading_view(
                            &reading_view,
                            &bundle.receipt().bundle_id,
                            &bundle.receipt().bundle_sha256,
                        )
                        .map_err(|_| {
                            FormalExecutionFailure::failed("xingshi.formal_prepare_receipt_invalid")
                        })?;
                        FormalSourceBindingReceipt::HostBusinessBundle {
                            bundle: Box::new(bundle.into_receipt()),
                            reading_view,
                        }
                    }
                    _ => {
                        return Err(FormalExecutionFailure::failed(
                            "xingshi.formal_prepare_receipt_kind_mismatch",
                        ));
                    }
                };
                checkpoint.source_binding = Some(source.clone());
                handler.save_checkpoint_fenced(context, &mut checkpoint)?;
                source
            };
            let now = ipc::unix_time_ms().map_err(FormalExecutionFailure::failed)?;
            let bind_revision = store
                .get_run(&run.run_id)
                .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_database_unavailable"))?
                .ok_or_else(|| FormalExecutionFailure::failed("xingshi.formal_run_not_found"))?
                .revision;
            let updated = store
                .bind_formal_source_fenced(
                    BindFormalSourceRequest {
                        run_id: run.run_id.clone(),
                        expected_run_revision: bind_revision,
                        source: source.clone(),
                        now_unix_ms: now,
                    },
                    &execution_lease_fence(context, FormalStepKind::SourceManifest),
                )
                .map_err(|error| {
                    FormalExecutionFailure::failed(match error.kind() {
                        XingshiFormalErrorKind::InvalidRequest
                        | XingshiFormalErrorKind::InvalidTransition => {
                            "xingshi.formal_source_bind_invalid"
                        }
                        XingshiFormalErrorKind::Conflict => "xingshi.formal_source_bind_conflict",
                        XingshiFormalErrorKind::StorageIntegrity => {
                            "xingshi.formal_source_bind_integrity"
                        }
                        _ => "xingshi.formal_source_bind_failed",
                    })
                })?;
            let (reading_view, source_receipt_ref) = match &source {
                FormalSourceBindingReceipt::FormalMemoryBundle { manifest, .. } => {
                    (&manifest.reading_view, manifest.receipt_sha256.clone())
                }
                FormalSourceBindingReceipt::HostBusinessBundle { reading_view, .. } => {
                    (reading_view.as_ref(), reading_view.receipt_sha256.clone())
                }
            };
            if updated.source_manifest_sha256.as_deref()
                != Some(reading_view.projection_sha256.as_str())
            {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_source_hash_mismatch",
                ));
            }
            if let FormalSourceBindingReceipt::HostBusinessBundle { bundle, .. } = &source {
                let (barrier_kind, barrier_id, upstream_kind, period_head_count) =
                    match run.task_kind {
                        FormalTaskKind::MonthlyJournal => (
                            FormalBarrierKind::WeeklyRunsComplete,
                            "weekly-runs-complete",
                            "weekly_journal",
                            bundle.source_period_keys.len(),
                        ),
                        FormalTaskKind::YearlyJournal => (
                            FormalBarrierKind::DecemberMonthlyComplete,
                            "december-monthly-complete",
                            "monthly_journal",
                            bundle.source_monthly_period_keys.len(),
                        ),
                        _ => {
                            return Err(FormalExecutionFailure::failed(
                                "xingshi.formal_source_binding_mismatch",
                            ));
                        }
                    };
                let memory_record_count = bundle
                    .formal_memory_source_bundle
                    .as_deref()
                    .map_or(0, |memory| memory.organizer_input_manifest.members.len());
                store
                    .record_barrier_fenced(
                        RecordBarrierRequest {
                            run_id: run.run_id.clone(),
                            barrier_id: barrier_id.to_owned(),
                            barrier_kind,
                            status: BarrierStatus::Satisfied,
                            evidence: json!({
                                "period_key": run.period_key,
                                "checked_at_unix_ms": now,
                                "policy": "period_reflection_v2",
                                "upstream_required": false,
                                "source_frozen": true,
                                "upstream_kind": upstream_kind,
                                "upstream_period_head_count": period_head_count,
                                "upstream_journal_record_count": bundle.journals.len(),
                                "formal_memory_record_count": memory_record_count,
                                "projection_sha256": reading_view.projection_sha256,
                            }),
                            now_unix_ms: now,
                        },
                        &execution_lease_fence(context, FormalStepKind::SourceManifest),
                    )
                    .map_err(|_| {
                        FormalExecutionFailure::failed("xingshi.formal_barrier_record_failed")
                    })?;
            }
            store
                .record_barrier_fenced(
                    RecordBarrierRequest {
                        run_id: run.run_id.clone(),
                        barrier_id: "source-frozen".to_owned(),
                        barrier_kind: FormalBarrierKind::SourceFrozen,
                        status: BarrierStatus::Satisfied,
                        evidence: json!({
                            "projection_policy_id": reading_view.projection_policy_id,
                            "projection_sha256": reading_view.projection_sha256,
                            "receipt_sha256": reading_view.receipt_sha256,
                            "source_receipt_ref": source_receipt_ref,
                            "batch_count": reading_view.batches.len(),
                            "allowed_source_ref_count": reading_view.allowed_source_refs.len(),
                        }),
                        now_unix_ms: now,
                    },
                    &execution_lease_fence(context, FormalStepKind::SourceManifest),
                )
                .map_err(|_| {
                    FormalExecutionFailure::failed("xingshi.formal_barrier_record_failed")
                })?;
            let receipt_value = serde_json::to_value(&source).map_err(|_| {
                FormalExecutionFailure::failed("xingshi.formal_source_receipt_invalid")
            })?;
            let (artifact_ref, _) = handler.save_json_fenced(context, &receipt_value)?;
            Ok(FormalStepCompletion {
                status: FormalStepStatus::Completed,
                output_sha256: reading_view.projection_sha256.clone(),
                output_artifact_ref: Some(artifact_ref),
                beichen_run_id: None,
            })
        },
    )?;
    Ok(())
}

#[derive(Clone, Copy)]
struct BusinessNodeConfig {
    sidecar_step_kind: SidecarFormalStepKind,
    formal_step_kind: FormalStepKind,
}

fn business_node_config(
    run: &FormalRunRecord,
    step_id: &str,
) -> Result<BusinessNodeConfig, FormalExecutionFailure> {
    let config = match (run.task_kind, step_id) {
        (FormalTaskKind::DailyEvent, "03-daily-event") => BusinessNodeConfig {
            sidecar_step_kind: SidecarFormalStepKind::DailyEvent,
            formal_step_kind: FormalStepKind::DailyEvent,
        },
        (
            FormalTaskKind::DailyCognitionAndTemporaryKnowledge,
            "03-daily-cognition-and-temporary-knowledge",
        ) => BusinessNodeConfig {
            sidecar_step_kind: SidecarFormalStepKind::DailyCognitionAndTemporaryKnowledge,
            formal_step_kind: FormalStepKind::DailyCognitionAndTemporaryKnowledge,
        },
        (
            FormalTaskKind::DailyRelationshipAndOrganization,
            "03-daily-relationship-and-organization",
        ) => BusinessNodeConfig {
            sidecar_step_kind: SidecarFormalStepKind::DailyRelationshipAndOrganization,
            formal_step_kind: FormalStepKind::DailyRelationshipAndOrganization,
        },
        (FormalTaskKind::WeeklyJournal, "03-weekly-journal-write") => BusinessNodeConfig {
            sidecar_step_kind: SidecarFormalStepKind::WeeklyJournalWrite,
            formal_step_kind: FormalStepKind::WeeklyJournalWrite,
        },
        (FormalTaskKind::MonthlyJournal, "03-monthly-journal-write") => BusinessNodeConfig {
            sidecar_step_kind: SidecarFormalStepKind::MonthlyJournalWrite,
            formal_step_kind: FormalStepKind::MonthlyJournalWrite,
        },
        (FormalTaskKind::YearlyJournal, "03-yearly-journal-write") => BusinessNodeConfig {
            sidecar_step_kind: SidecarFormalStepKind::YearlyJournalWrite,
            formal_step_kind: FormalStepKind::YearlyJournalWrite,
        },
        _ => {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_business_node_invalid",
            ));
        }
    };
    Ok(config)
}

fn expected_journal_binding(
    run: &FormalRunRecord,
) -> Result<(JournalKind, String, String, String), FormalExecutionFailure> {
    let timezone =
        parse_iana_timezone(&run.timezone_name).map_err(FormalExecutionFailure::failed)?;
    let start = utc_ms_to_local(run.window_start_unix_ms, timezone)
        .map_err(FormalExecutionFailure::failed)?
        .date_naive();
    let end = utc_ms_to_local(run.window_end_exclusive_unix_ms.saturating_sub(1), timezone)
        .map_err(FormalExecutionFailure::failed)?
        .date_naive();
    let (kind, journal_id) = match run.task_kind {
        FormalTaskKind::WeeklyJournal => (JournalKind::Weekly, run.period_key.clone()),
        FormalTaskKind::MonthlyJournal => (JournalKind::Monthly, run.period_key.clone()),
        FormalTaskKind::YearlyJournal => (JournalKind::Yearly, run.period_key.clone()),
        FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization
        | FormalTaskKind::MonthlyBackup => {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_journal_task_invalid",
            ));
        }
    };
    Ok((
        kind,
        journal_id,
        start.format("%Y-%m-%d").to_string(),
        end.format("%Y-%m-%d").to_string(),
    ))
}

fn validate_business_node_proposal(
    run: &FormalRunRecord,
    config: BusinessNodeConfig,
    source: &FormalSourceMaterial,
    envelope: &ProposalEnvelope,
) -> Result<bool, FormalExecutionFailure> {
    if envelope.run_id != run.run_id || envelope.source_manifest_sha256 != source.projection_sha256
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_proposal_binding_mismatch",
        ));
    }
    let has_cognition = !envelope.cognitions.is_empty() || !envelope.cognition_revisions.is_empty();
    match config.formal_step_kind {
        FormalStepKind::DailyEvent => {
            if !has_cognition
                && envelope.relationships.is_empty()
                && envelope.temporary_knowledge.is_empty()
                && envelope.organizations.is_empty()
                && envelope.organization_memberships.is_empty()
                && envelope.journals.is_empty()
            {
                // valid daily event output
            } else {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_node_output_invalid",
                ));
            }
        }
        FormalStepKind::DailyCognitionAndTemporaryKnowledge => {
            if !envelope.events.is_empty()
                || !envelope.relationships.is_empty()
                || !envelope.organizations.is_empty()
                || !envelope.organization_memberships.is_empty()
                || !envelope.journals.is_empty()
            {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_node_output_invalid",
                ));
            }
        }
        FormalStepKind::DailyRelationshipAndOrganization => {
            let occurred_week = expected_relationship_occurred_week(run)?;
            if !envelope.events.is_empty()
                || has_cognition
                || !envelope.temporary_knowledge.is_empty()
                || !envelope.journals.is_empty()
                || envelope
                    .relationships
                    .iter()
                    .any(|relationship| relationship.occurred_week != occurred_week)
            {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_node_output_invalid",
                ));
            }
        }
        FormalStepKind::WeeklyJournalWrite
        | FormalStepKind::MonthlyJournalWrite
        | FormalStepKind::YearlyJournalWrite => {
            let journal_count_valid = envelope.journals.len() == 1;
            if !envelope.events.is_empty()
                || has_cognition
                || !envelope.relationships.is_empty()
                || !envelope.temporary_knowledge.is_empty()
                || !envelope.organizations.is_empty()
                || !envelope.organization_memberships.is_empty()
                || !journal_count_valid
            {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_node_output_invalid",
                ));
            }
            if let Some(journal) = envelope.journals.first() {
                let (kind, journal_id, period_start, period_end) = expected_journal_binding(run)?;
                if journal.kind != kind
                    || journal.journal_id != journal_id
                    || journal.period_start != period_start
                    || journal.period_end != period_end
                {
                    return Err(FormalExecutionFailure::failed(
                        "xingshi.formal_journal_period_mismatch",
                    ));
                }
            }
        }
        _ => {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_business_node_invalid",
            ));
        }
    }
    Ok(proposal_item_count(envelope) == 0)
}

fn expected_relationship_occurred_week(
    run: &FormalRunRecord,
) -> Result<String, FormalExecutionFailure> {
    match run.task_kind {
        FormalTaskKind::DailyRelationshipAndOrganization => {
            let iso = parse_day_key(&run.period_key)
                .map_err(FormalExecutionFailure::failed)?
                .iso_week();
            Ok(format!("{:04}-W{:02}", iso.year(), iso.week()))
        }
        FormalTaskKind::WeeklyJournal => Ok(run.period_key.clone()),
        _ => Err(FormalExecutionFailure::failed(
            "xingshi.formal_relationship_candidate_mismatch",
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_autonomous_business_node_step<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &mut JobExecutionContext,
    run: &FormalRunRecord,
    store: &PostgresXingshiFormalStore,
    source: &FormalSourceMaterial,
    source_binding: &FormalSourceBindingReceipt,
    checkpoint: &mut FormalRunCheckpoint,
    config: BusinessNodeConfig,
) -> Result<(), FormalExecutionFailure> {
    let step_id = context.step().step_id.clone();
    let input_sha256 = source.projection_sha256.clone();
    let mut request = formal_submit_request(
        context,
        run,
        source,
        step_id.clone(),
        config.sidecar_step_kind,
        "xingshi.proposal.v1",
        source.batch_refs.clone(),
    )?;
    if config.formal_step_kind == FormalStepKind::DailyCognitionAndTemporaryKnowledge {
        let (reflection_context, evidence_bundle) = prepare_task_bound_reflection_context(
            handler, context, run, store, source, checkpoint, &step_id,
        )?;
        request.reflection_task_context = Some(reflection_context);
        request.reflection_evidence_bundle = evidence_bundle;
    }
    prepare_formal_target_snapshot(
        handler, context, run, store, source_binding, &step_id, &mut request, checkpoint,
    ).map_err(|error| model_dispatch::preserve_unverified_ticket(context, checkpoint, error))?;
    model_dispatch::bind(context, &request, checkpoint)?;
    handler.execute_store_step(
        store,
        context.lease_guard(),
        run,
        step_id.clone(),
        context.step().attempt,
        config.formal_step_kind,
        input_sha256.clone(),
        vec![source.binding_id.clone()],
        || {
            let output =
                run_formal_model_step(handler, context, &step_id, request, "proposal", checkpoint)?;
            let envelope: ProposalEnvelope = serde_json::from_value(output.output.clone())
                .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_proposal_invalid"))?;
            if envelope.step_id != step_id || !envelope.is_task_bound_direct() {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_proposal_binding_mismatch",
                ));
            }
            validate_task_bound_reflection_proposal(run, checkpoint, &envelope)?;
            let validated = validate_proposal_envelope(envelope.clone())
                .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_proposal_invalid"))?;
            if validated.output_sha256() != output.output_sha256 {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_output_hash_mismatch",
                ));
            }
            let noop = validate_business_node_proposal(run, config, source, &envelope)?;
            accept_formal_model_step(handler, context, &step_id, checkpoint)?;
            let saved = checkpoint
                .completed_model_steps
                .get(&step_id)
                .ok_or_else(|| {
                    FormalExecutionFailure::failed("xingshi.formal_checkpoint_integrity_mismatch")
                })?;
            Ok(FormalStepCompletion {
                status: if noop {
                    FormalStepStatus::CompletedNoop
                } else {
                    FormalStepStatus::Completed
                },
                output_sha256: output.output_sha256,
                output_artifact_ref: Some(saved.host_artifact_ref.clone()),
                beichen_run_id: (!output.beichen_run_id.is_empty())
                    .then_some(output.beichen_run_id),
            })
        },
    )?;
    Ok(())
}

fn execute_business_node_step<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &mut JobExecutionContext,
    run: &FormalRunRecord,
) -> Result<(), FormalExecutionFailure> {
    let step_id = context.step().step_id.clone();
    let config = business_node_config(run, &step_id)?;
    let store = handler
        .app
        .state::<DesktopPostgresState>()
        .xingshi_formal()
        .map_err(FormalExecutionFailure::failed)?;
    let mut checkpoint = model_dispatch::recover(context, &store, &handler.artifacts, run, config.formal_step_kind)?;
    let source_binding = checkpoint
        .source_binding
        .clone()
        .or_else(|| store.get_source_binding(&run.run_id).ok().flatten())
        .ok_or_else(|| FormalExecutionFailure::failed("xingshi.formal_source_not_bound"))?;
    if checkpoint.source_binding.is_none() || checkpoint.checkpoint_revision == 0 {
        checkpoint.source_binding = Some(source_binding.clone());
        handler.save_checkpoint_fenced(context, &mut checkpoint)?;
    }
    let source = formal_source_material(run, &source_binding)?;
    execute_autonomous_business_node_step(
        handler,
        context,
        run,
        &store,
        &source,
        &source_binding,
        &mut checkpoint,
        config,
    )
}

fn proposal_item_count(envelope: &ProposalEnvelope) -> usize {
    envelope
        .events
        .len()
        .saturating_add(envelope.cognitions.len())
        .saturating_add(envelope.cognition_revisions.len())
        .saturating_add(envelope.relationships.len())
        .saturating_add(envelope.temporary_knowledge.len())
        .saturating_add(envelope.organizations.len())
        .saturating_add(envelope.organization_memberships.len())
        .saturating_add(envelope.journals.len())
}

fn observe_current_cognition_chain<R: Runtime>(
    app: &AppHandle<R>,
    observe: impl FnOnce(
        &crate::cognition_chain_diagnostics::CognitionChainDiagnostics,
        &str,
        &str,
        u64,
    ),
) {
    let beichen = app.state::<DesktopBeichenState>();
    let recorder = beichen.cognition_chain_diagnostics_recorder();
    let Ok((person_id, personal_workspace_id)) = beichen.cognition_chain_observation_scope() else {
        recorder.record_observation_gap();
        return;
    };
    match ipc::unix_time_ms() {
        Ok(observed_at_unix_ms) => observe(
            recorder,
            &person_id,
            &personal_workspace_id,
            observed_at_unix_ms,
        ),
        Err(_) => recorder.record_observation_gap(),
    }
}

fn execute_staged_commit_step<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &mut JobExecutionContext,
    run: &FormalRunRecord,
) -> Result<(), FormalExecutionFailure> {
    let result = execute_staged_commit_step_for_run(handler, context, run);
    observe_failed_formal_commit(result, &run.run_id, |run_id| {
        observe_current_cognition_chain(
            &handler.app,
            |recorder, person_id, workspace_id, observed| {
                recorder.record_formal_commit_finished(FormalCommitFinishedObservation {
                    owner_person_id: person_id,
                    personal_workspace_id: workspace_id,
                    run_id,
                    barrier_applied: false,
                    outcome: "failed",
                    error_code: Some("xingshi.formal.commit_observation_failed"),
                    observed_at_unix_ms: observed,
                });
            },
        );
    })
}

fn execute_staged_commit_step_for_run<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &mut JobExecutionContext,
    run: &FormalRunRecord,
) -> Result<(), FormalExecutionFailure> {
    let store = handler
        .app
        .state::<DesktopPostgresState>()
        .xingshi_formal()
        .map_err(FormalExecutionFailure::failed)?;
    let mut checkpoint = handler
        .artifacts
        .load_or_new_checkpoint(&run.run_id)
        .map_err(FormalExecutionFailure::failed)?;
    let source_binding = checkpoint
        .source_binding
        .clone()
        .or_else(|| store.get_source_binding(&run.run_id).ok().flatten())
        .ok_or_else(|| FormalExecutionFailure::failed("xingshi.formal_source_not_bound"))?;
    let source = formal_source_material(run, &source_binding)?;
    let proposal_step_id = match run.task_kind {
        FormalTaskKind::DailyEvent => "03-daily-event",
        FormalTaskKind::DailyCognitionAndTemporaryKnowledge => {
            "03-daily-cognition-and-temporary-knowledge"
        }
        FormalTaskKind::DailyRelationshipAndOrganization => {
            "03-daily-relationship-and-organization"
        }
        FormalTaskKind::WeeklyJournal => "03-weekly-journal-write",
        FormalTaskKind::MonthlyJournal => "03-monthly-journal-write",
        FormalTaskKind::YearlyJournal => "03-yearly-journal-write",
        FormalTaskKind::MonthlyBackup => {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_commit_task_invalid",
            ));
        }
    };
    let proposal_step_ids = [proposal_step_id];
    let saved = checkpoint
        .completed_model_steps
        .get(proposal_step_id)
        .cloned()
        .ok_or_else(|| {
            FormalExecutionFailure::failed("xingshi.formal_proposal_checkpoint_missing")
        })?;
    if saved.output_kind != "proposal" {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_proposal_checkpoint_invalid",
        ));
    }
    let proposal_value = handler
        .artifacts
        .load_json(&saved.host_artifact_ref, &saved.host_artifact_file_sha256)
        .map_err(|_| {
            FormalExecutionFailure::failed("xingshi.formal_checkpoint_integrity_mismatch")
        })?;
    if canonical_value_sha256(&proposal_value)? != saved.output_sha256 {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_checkpoint_integrity_mismatch",
        ));
    }
    let envelope: ProposalEnvelope = serde_json::from_value(proposal_value)
        .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_proposal_invalid"))?;
    if envelope.step_id != proposal_step_id || !envelope.is_task_bound_direct() {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_proposal_binding_mismatch",
        ));
    }
    let integrated_reflection =
        run.task_kind == FormalTaskKind::DailyCognitionAndTemporaryKnowledge;
    if integrated_reflection {
        validate_task_bound_reflection_proposal(run, &checkpoint, &envelope)?;
        if saved.beichen_run_id.is_empty() {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_reflection_task_run_missing",
            ));
        }
    } else if envelope.self_reflection.is_some() {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_reflection_task_invalid",
        ));
    }
    let config = business_node_config(run, proposal_step_id)?;
    validate_business_node_proposal(run, config, &source, &envelope)?;
    let validated = validate_proposal_envelope(envelope)
        .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_proposal_invalid"))?;
    if validated.output_sha256() != saved.output_sha256 {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_checkpoint_integrity_mismatch",
        ));
    }
    let proposal_count = proposal_item_count(validated.envelope());
    observe_current_cognition_chain(
        &handler.app,
        |recorder, person_id, workspace_id, observed| {
            recorder.record_formal_commit_started(
                person_id,
                workspace_id,
                &run.run_id,
                &context.step().step_id,
                context.step().attempt,
                Some(&source.projection_sha256),
                run.source_fingerprint_sha256.as_deref(),
                u32::try_from(proposal_count).unwrap_or(u32::MAX),
                observed,
            );
        },
    );
    let input_artifact_refs = vec![saved.host_artifact_ref.clone()];
    let nodes = vec![StagedProposalNode {
        run_id: run.run_id.clone(),
        source_manifest_sha256: source.projection_sha256.clone(),
        parent_step_id: proposal_step_id.to_owned(),
        parent_output_sha256: saved.output_sha256,
        batches: vec![validated],
    }];
    let aggregate_sha256 = staged_proposal_aggregate_sha256(&nodes)
        .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_proposal_invalid"))?;
    let step_id = context.step().step_id.clone();
    let mut commit_receipt_value = None;
    let noop_artifact_ref = input_artifact_refs.first().cloned();
    handler.execute_store_step(
        &store,
        context.lease_guard(),
        run,
        step_id.clone(),
        context.step().attempt,
        FormalStepKind::ContributionCommit,
        aggregate_sha256.clone(),
        input_artifact_refs,
        || {
            require_execution_lease(context)?;
            let now = ipc::unix_time_ms().map_err(FormalExecutionFailure::failed)?;
            store
                .record_barrier_fenced(
                    RecordBarrierRequest {
                        run_id: run.run_id.clone(),
                        barrier_id: "proposal-validated".to_owned(),
                        barrier_kind: FormalBarrierKind::ProposalValidated,
                        status: BarrierStatus::Satisfied,
                        evidence: json!({
                            "aggregate_proposal_sha256": aggregate_sha256,
                            "proposal_step_ids": proposal_step_ids,
                            "proposal_count": proposal_count,
                        }),
                        now_unix_ms: now,
                    },
                    &execution_lease_fence(context, FormalStepKind::ContributionCommit),
                )
                .map_err(|_| {
                    FormalExecutionFailure::failed("xingshi.formal_barrier_record_failed")
                })?;
            if proposal_count == 0 {
                checkpoint.commit_output_sha256 = Some(aggregate_sha256.clone());
                checkpoint.commit_was_noop = Some(true);
                handler.save_checkpoint_fenced(context, &mut checkpoint)?;
                return Ok(FormalStepCompletion {
                    status: FormalStepStatus::CompletedNoop,
                    output_sha256: aggregate_sha256.clone(),
                    output_artifact_ref: noop_artifact_ref.clone(),
                    beichen_run_id: None,
                });
            }
            let receipt = store
                .commit_staged_proposals_fenced(
                    &nodes,
                    &step_id,
                    &execution_lease_fence(context, FormalStepKind::ContributionCommit),
                    now,
                )
                .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_commit_failed"))?;
            let value = serde_json::to_value(&receipt).map_err(|_| {
                FormalExecutionFailure::failed("xingshi.formal_commit_receipt_invalid")
            })?;
            let (artifact_ref, file_sha256) = handler.save_json_fenced(context, &value)?;
            checkpoint.commit_artifact_ref = Some(artifact_ref.clone());
            checkpoint.commit_artifact_file_sha256 = Some(file_sha256);
            checkpoint.commit_output_sha256 = Some(receipt.commit_sha256.clone());
            checkpoint.commit_was_noop = Some(false);
            handler.save_checkpoint_fenced(context, &mut checkpoint)?;
            commit_receipt_value = Some(value);
            Ok(FormalStepCompletion {
                status: FormalStepStatus::Completed,
                output_sha256: receipt.commit_sha256,
                output_artifact_ref: Some(artifact_ref),
                beichen_run_id: None,
            })
        },
    )?;
    if proposal_count != 0 && commit_receipt_value.is_none() {
        let artifact_ref = checkpoint.commit_artifact_ref.as_ref().ok_or_else(|| {
            FormalExecutionFailure::failed("xingshi.formal_checkpoint_integrity_mismatch")
        })?;
        let file_sha256 = checkpoint
            .commit_artifact_file_sha256
            .as_ref()
            .ok_or_else(|| {
                FormalExecutionFailure::failed("xingshi.formal_checkpoint_integrity_mismatch")
            })?;
        commit_receipt_value = Some(
            handler
                .artifacts
                .load_json(artifact_ref, file_sha256)
                .map_err(FormalExecutionFailure::failed)?,
        );
    }
    // Preserve satisfied legacy barrier evidence without running any new
    // reflection effects before the cognition transaction is finalized.
    let reflection_application = if integrated_reflection {
        checkpoint.reflection_application_receipt.clone()
    } else {
        None
    };
    let commit_receipt_sha256 = commit_receipt_value
        .as_ref()
        .and_then(|value| value.get("commit_sha256"))
        .and_then(Value::as_str);
    let committed_row_count = commit_receipt_value
        .as_ref()
        .and_then(|value| value.get("row_counts"))
        .and_then(Value::as_object)
        .map(|counts| {
            counts
                .values()
                .filter_map(Value::as_u64)
                .fold(0_u64, u64::saturating_add)
        })
        .unwrap_or(0);
    observe_current_cognition_chain(
        &handler.app,
        |recorder, person_id, workspace_id, observed| {
            recorder.record_formal_commit_applied(FormalCommitAppliedObservation {
                owner_person_id: person_id,
                personal_workspace_id: workspace_id,
                run_id: &run.run_id,
                commit_noop: proposal_count == 0,
                commit_receipt_sha256,
                committed_row_count: u32::try_from(committed_row_count).unwrap_or(u32::MAX),
                observed_at_unix_ms: observed,
            });
        },
    );
    store
        .record_barrier_fenced(
            RecordBarrierRequest {
                run_id: run.run_id.clone(),
                barrier_id: "commit-applied".to_owned(),
                barrier_kind: FormalBarrierKind::CommitApplied,
                status: BarrierStatus::Satisfied,
                evidence: json!({
                    "aggregate_proposal_sha256": aggregate_sha256,
                    "proposal_step_ids": proposal_step_ids,
                    "proposal_count": proposal_count,
                    "commit_receipt": commit_receipt_value,
                    "noop": proposal_count == 0,
                    "self_reflection_application": reflection_application,
                }),
                now_unix_ms: ipc::unix_time_ms().map_err(FormalExecutionFailure::failed)?,
            },
            &execution_lease_fence(context, FormalStepKind::ContributionCommit),
        )
        .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_barrier_record_failed"))?;
    observe_current_cognition_chain(
        &handler.app,
        |recorder, person_id, workspace_id, observed| {
            recorder.record_formal_commit_finished(FormalCommitFinishedObservation {
                owner_person_id: person_id,
                personal_workspace_id: workspace_id,
                run_id: &run.run_id,
                barrier_applied: true,
                outcome: if proposal_count == 0 {
                    "noop"
                } else {
                    "committed"
                },
                error_code: None,
                observed_at_unix_ms: observed,
            });
        },
    );
    Ok(())
}

fn observe_failed_formal_commit<T>(
    result: Result<T, FormalExecutionFailure>,
    run_id: &str,
    observe: impl FnOnce(&str),
) -> Result<T, FormalExecutionFailure> {
    if result.is_err() {
        observe(run_id);
    }
    result
}

const REFLECTION_EVIDENCE_BATCH_MAX_BYTES: usize = 512 * 1024;
const REFLECTION_EVIDENCE_BATCH_HARD_MAX_BYTES: usize = 4_194_304;

fn reflection_daily_cutoff_unix_ms(
    period_end_exclusive_unix_ms: u64,
    checked_at_unix_ms: u64,
) -> u64 {
    period_end_exclusive_unix_ms.min(checked_at_unix_ms)
}

fn prepare_task_bound_reflection_evidence(
    preview: &XingshiReflectionTaskPreviewReceipt,
    saved_bundle: Option<Value>,
    freeze: impl FnOnce(&str) -> Result<DailySelfReflectionEvidenceSnapshot, FormalExecutionFailure>,
) -> Result<Option<Value>, FormalExecutionFailure> {
    if preview.blank || !preview.mature_strictly_over_7d || preview.already_reviewed {
        return Ok(None);
    }
    if let Some(saved) = saved_bundle {
        return Ok(Some(saved));
    }
    let window_start = preview.target.modified_at.as_deref().ok_or_else(|| {
        FormalExecutionFailure::failed("xingshi.formal_reflection_preview_response_invalid")
    })?;
    build_reflection_evidence_bundle(freeze(window_start)?, window_start, &preview.daily_cutoff)
        .map(Some)
}

fn prepare_task_bound_reflection_context<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &JobExecutionContext,
    run: &FormalRunRecord,
    store: &PostgresXingshiFormalStore,
    source: &FormalSourceMaterial,
    checkpoint: &mut FormalRunCheckpoint,
    step_id: &str,
) -> Result<(XingshiReflectionTaskContext, Option<Value>), FormalExecutionFailure> {
    if run.task_kind != FormalTaskKind::DailyCognitionAndTemporaryKnowledge {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_reflection_task_invalid",
        ));
    }
    let preview_request = if let Some(preview) = checkpoint.reflection_task_preview.as_ref() {
        XingshiReflectionTaskPreviewRequest {
            schema_version: 1,
            formal_run_id: run.run_id.clone(),
            formal_step_id: step_id.to_owned(),
            daily_source_manifest_sha256: source.projection_sha256.clone(),
            checked_at: preview.checked_at.clone(),
            daily_cutoff: preview.daily_cutoff.clone(),
        }
    } else {
        let checked_at_unix_ms = ipc::unix_time_ms().map_err(FormalExecutionFailure::failed)?;
        XingshiReflectionTaskPreviewRequest {
            schema_version: 1,
            formal_run_id: run.run_id.clone(),
            formal_step_id: step_id.to_owned(),
            daily_source_manifest_sha256: source.projection_sha256.clone(),
            checked_at: utc_ms_to_rfc3339(checked_at_unix_ms)?,
            daily_cutoff: utc_ms_to_rfc3339(reflection_daily_cutoff_unix_ms(
                run.window_end_exclusive_unix_ms,
                checked_at_unix_ms,
            ))?,
        }
    };
    let preview = if let Some(saved) = checkpoint.reflection_task_preview.clone() {
        validate_reflection_task_preview_receipt(&preview_request, &saved)?;
        saved
    } else {
        let received = handler
            .app
            .state::<DesktopBeichenState>()
            .xingshi_formal_reflection_task_preview(
                &context.job().trace,
                &preview_request,
                context.cancellation_token().as_ref(),
            )
            .map_err(FormalExecutionFailure::from_sidecar)?;
        validate_reflection_task_preview_receipt(&preview_request, &received)?;
        checkpoint.reflection_task_preview = Some(received.clone());
        handler.save_checkpoint_fenced(context, checkpoint)?;
        received
    };

    let evidence_bundle = prepare_task_bound_reflection_evidence(
        &preview,
        checkpoint.reflection_evidence_bundle.clone(),
        |window_start| {
            let start_unix_ms = rfc3339_to_utc_ms(window_start)?;
            let local_day =
                parse_day_key(&run.period_key).map_err(FormalExecutionFailure::failed)?;
            let evidence_week_start = local_day
                - ChronoDuration::days(i64::from(local_day.weekday().num_days_from_monday()));
            let evidence_week_start_unix_ms = local_date_time_ms(
                evidence_week_start,
                0,
                parse_iana_timezone(&run.timezone_name).map_err(FormalExecutionFailure::failed)?,
            )
            .map_err(FormalExecutionFailure::failed)?;
            store
                .freeze_daily_self_reflection_evidence(
                    &run.workspace_id,
                    &run.run_id,
                    preview.target.revision,
                    evidence_week_start_unix_ms,
                    start_unix_ms,
                    run.window_end_exclusive_unix_ms,
                )
                .map_err(|_| {
                    FormalExecutionFailure::failed(
                        "xingshi.formal_reflection_evidence_freeze_failed",
                    )
                })
        },
    )?;
    let evidence_coverage_sha256 = evidence_bundle
        .as_ref()
        .and_then(|bundle| bundle.get("coverage_sha256"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let eligibility = if preview.blank {
        "empty"
    } else if !preview.mature_strictly_over_7d {
        "not_mature"
    } else if preview.already_reviewed {
        "already_reviewed"
    } else if evidence_coverage_sha256.is_some() {
        "due"
    } else {
        "evidence_unavailable"
    };
    let task_context = XingshiReflectionTaskContext {
        schema_version: 1,
        eligibility: eligibility.to_owned(),
        preview,
        evidence_available: evidence_coverage_sha256.is_some(),
        evidence_coverage_sha256,
    };
    validate_reflection_task_context(&task_context, evidence_bundle.as_ref())?;
    if checkpoint.reflection_task_context.as_ref() != Some(&task_context)
        || checkpoint.reflection_evidence_bundle != evidence_bundle
    {
        checkpoint.reflection_task_context = Some(task_context.clone());
        checkpoint.reflection_evidence_bundle = evidence_bundle.clone();
        handler.save_checkpoint_fenced(context, checkpoint)?;
    }
    Ok((task_context, evidence_bundle))
}

fn validate_task_bound_reflection_proposal(
    run: &FormalRunRecord,
    checkpoint: &FormalRunCheckpoint,
    envelope: &ProposalEnvelope,
) -> Result<(), FormalExecutionFailure> {
    let task_context = checkpoint.reflection_task_context.as_ref();
    if run.task_kind != FormalTaskKind::DailyCognitionAndTemporaryKnowledge {
        if envelope.self_reflection.is_some() {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_reflection_task_invalid",
            ));
        }
        return Ok(());
    }
    let task_context = task_context.ok_or_else(|| {
        FormalExecutionFailure::failed("xingshi.formal_reflection_context_missing")
    })?;
    if task_context.eligibility == "due" && envelope.self_reflection.is_none() {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_reflection_draft_required",
        ));
    }
    if let Some(draft) = envelope.self_reflection.as_ref() {
        if draft.preview_receipt_sha256 != task_context.preview.preview_receipt_sha256
            || draft.evidence_coverage_sha256 != task_context.evidence_coverage_sha256
        {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_reflection_draft_binding_mismatch",
            ));
        }
    }
    Ok(())
}

fn save_task_bound_reflection_application<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &JobExecutionContext,
    checkpoint: &mut FormalRunCheckpoint,
    receipt: Value,
) -> Result<Value, FormalExecutionFailure> {
    checkpoint.reflection_application_receipt = Some(receipt.clone());
    handler.save_checkpoint_fenced(context, checkpoint)?;
    Ok(receipt)
}

fn task_bound_reflection_notebook_compatible(
    task_context: &XingshiReflectionTaskContext,
    draft: &TaskBoundReflectionDraft,
) -> bool {
    match task_context.eligibility.as_str() {
        "due" => matches!(
            (draft.score, draft.disposition),
            (Some(1..=8), TaskBoundReflectionDisposition::NoChange)
                | (Some(1..=8), TaskBoundReflectionDisposition::UpdateReference)
                | (
                    Some(9..=10),
                    TaskBoundReflectionDisposition::ReplacePersonaPrompt
                )
                | (
                    Some(9..=10),
                    TaskBoundReflectionDisposition::ReplaceWorkModePrompt
                )
        ),
        "empty" => {
            draft.score.is_none()
                && draft.disposition == TaskBoundReflectionDisposition::UpdateReference
                && draft
                    .reference_content
                    .as_deref()
                    .is_some_and(|content| !content.trim().is_empty())
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_task_bound_reflection_after_commit<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &JobExecutionContext,
    run: &FormalRunRecord,
    source: &FormalSourceMaterial,
    checkpoint: &mut FormalRunCheckpoint,
    draft: Option<&TaskBoundReflectionDraft>,
    beichen_run_id: Option<&str>,
) -> Result<Value, FormalExecutionFailure> {
    if let Some(saved) = checkpoint.reflection_application_receipt.clone() {
        return Ok(saved);
    }
    let task_context = checkpoint.reflection_task_context.clone().ok_or_else(|| {
        FormalExecutionFailure::failed("xingshi.formal_reflection_context_missing")
    })?;
    let commit_binding_sha256 = checkpoint.commit_output_sha256.clone().ok_or_else(|| {
        FormalExecutionFailure::failed("xingshi.formal_commit_checkpoint_missing")
    })?;
    if !valid_sha256(&commit_binding_sha256) {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_commit_checkpoint_missing",
        ));
    }
    let base_receipt = |state: &str| {
        json!({
            "schema_version": 1,
            "state": state,
            "eligibility": task_context.eligibility,
            "preview_receipt_sha256": task_context.preview.preview_receipt_sha256,
            "daily_commit_receipt_sha256": commit_binding_sha256,
        })
    };
    let Some(draft) = draft else {
        if task_context.eligibility == "due" {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_reflection_draft_required",
            ));
        }
        return save_task_bound_reflection_application(
            handler,
            context,
            checkpoint,
            base_receipt("skipped_not_due"),
        );
    };
    if draft.preview_receipt_sha256 != task_context.preview.preview_receipt_sha256
        || draft.evidence_coverage_sha256 != task_context.evidence_coverage_sha256
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_reflection_draft_binding_mismatch",
        ));
    }
    if matches!(
        task_context.eligibility.as_str(),
        "not_mature" | "already_reviewed"
    ) || (task_context.eligibility == "empty"
        && draft.disposition == TaskBoundReflectionDisposition::NoChange)
    {
        let mut receipt = base_receipt("skipped_no_change");
        receipt["disposition"] = json!(draft.disposition);
        return save_task_bound_reflection_application(handler, context, checkpoint, receipt);
    }
    if !task_bound_reflection_notebook_compatible(&task_context, draft) {
        let mut receipt = base_receipt("deferred_notebook_contract");
        receipt["disposition"] = json!(draft.disposition);
        receipt["score"] = json!(draft.score);
        return save_task_bound_reflection_application(handler, context, checkpoint, receipt);
    }

    let preview = task_context.preview.clone();
    let target_request = XingshiReflectionTargetRequest {
        schema_version: 1,
        formal_run_id: run.run_id.clone(),
        formal_step_id: preview.formal_step_id.clone(),
        daily_commit_receipt_sha256: commit_binding_sha256.clone(),
        daily_source_manifest_sha256: source.projection_sha256.clone(),
        checked_at: preview.checked_at.clone(),
        daily_cutoff: preview.daily_cutoff.clone(),
    };
    let actual_target = if let Some(saved) = checkpoint.reflection_target_receipt.clone() {
        validate_reflection_target_receipt(&target_request, &saved)?;
        saved
    } else {
        require_execution_lease(context)?;
        let received = handler
            .app
            .state::<DesktopBeichenState>()
            .xingshi_formal_reflection_target(
                &context.job().trace,
                &target_request,
                context.cancellation_token().as_ref(),
            )
            .map_err(FormalExecutionFailure::from_sidecar)?;
        validate_reflection_target_receipt(&target_request, &received)?;
        checkpoint.reflection_target_receipt = Some(received.clone());
        handler.save_checkpoint_fenced(context, checkpoint)?;
        received
    };
    if actual_target.target != preview.target
        || actual_target.blank != preview.blank
        || actual_target.mature_strictly_over_7d != preview.mature_strictly_over_7d
    {
        let mut receipt = base_receipt("deferred_target_drift");
        receipt["observed_target_revision"] = json!(actual_target.target.revision);
        return save_task_bound_reflection_application(handler, context, checkpoint, receipt);
    }

    let evidence_bundle = if task_context.eligibility == "due" {
        checkpoint
            .reflection_evidence_bundle
            .clone()
            .ok_or_else(|| {
                FormalExecutionFailure::failed("xingshi.formal_reflection_evidence_missing")
            })?
    } else {
        Value::Null
    };
    let evidence = (!evidence_bundle.is_null()).then_some(&evidence_bundle);
    let evidence_artifact = evidence
        .map(|bundle| {
            require_execution_lease(context)?;
            handler
                .app
                .state::<DesktopBeichenState>()
                .xingshi_formal_upload_json_artifact(
                    &context.job().trace,
                    "reflection_evidence_bundle",
                    bundle,
                    context.cancellation_token().as_ref(),
                )
                .map_err(FormalExecutionFailure::from_sidecar)
        })
        .transpose()?;
    let prepare_request = XingshiReflectionPrepareRequest {
        schema_version: 1,
        formal_run_id: target_request.formal_run_id.clone(),
        formal_step_id: target_request.formal_step_id.clone(),
        daily_commit_receipt_sha256: target_request.daily_commit_receipt_sha256.clone(),
        daily_source_manifest_sha256: target_request.daily_source_manifest_sha256.clone(),
        checked_at: target_request.checked_at.clone(),
        daily_cutoff: target_request.daily_cutoff.clone(),
        target_receipt: actual_target,
        evidence_artifact,
    };
    let prepare = if let Some(saved) = checkpoint.reflection_prepare_receipt.clone() {
        validate_reflection_prepare_receipt(&prepare_request, evidence, &saved)?;
        saved
    } else {
        require_execution_lease(context)?;
        match handler
            .app
            .state::<DesktopBeichenState>()
            .xingshi_formal_reflection_prepare(
                &context.job().trace,
                &prepare_request,
                context.cancellation_token().as_ref(),
            ) {
            Ok(received) => {
                validate_reflection_prepare_receipt(&prepare_request, evidence, &received)?;
                checkpoint.reflection_prepare_receipt = Some(received.clone());
                handler.save_checkpoint_fenced(context, checkpoint)?;
                received
            }
            Err(failure) if failure.code == "notebook.reflection_target_drift" => {
                return save_task_bound_reflection_application(
                    handler,
                    context,
                    checkpoint,
                    base_receipt("deferred_target_drift"),
                );
            }
            Err(failure) => return Err(FormalExecutionFailure::from_sidecar(failure)),
        }
    };
    if !matches!(
        (
            task_context.eligibility.as_str(),
            prepare.eligibility.as_str()
        ),
        ("due", "due" | "already_reviewed") | ("empty", "empty")
    ) {
        let mut receipt = base_receipt("deferred_prepare_state_changed");
        receipt["prepare_eligibility"] = json!(prepare.eligibility);
        return save_task_bound_reflection_application(handler, context, checkpoint, receipt);
    }

    let beichen_run_id = beichen_run_id.ok_or_else(|| {
        FormalExecutionFailure::failed("xingshi.formal_reflection_task_run_missing")
    })?;
    let response_value = if let Some(saved) = checkpoint.reflection_task_submit_receipt.clone() {
        saved
    } else {
        require_execution_lease(context)?;
        let request = XingshiReflectionDraftSubmitRequest {
            schema_version: 1,
            beichen_run_id: beichen_run_id.to_owned(),
            prepare_receipt: prepare.clone(),
            draft: draft.clone(),
        };
        let response = match handler
            .app
            .state::<DesktopBeichenState>()
            .xingshi_formal_reflection_submit_draft(
                &context.job().trace,
                &request,
                context.cancellation_token().as_ref(),
            ) {
            Ok(response) => response,
            Err(failure)
                if matches!(
                    failure.code.as_str(),
                    "xingshi.formal.self_reflection_target_missing"
                        | "xingshi.formal.self_reflection_candidate_invalid"
                        | "notebook.reflection_score_not_allowed"
                        | "notebook.reflection_score_required"
                        | "notebook.reflection_governance_not_allowed"
                        | "notebook.reflection_governance_document_required"
                ) =>
            {
                let mut receipt = base_receipt("deferred_notebook_rejected");
                receipt["rejection_code"] = json!(failure.code);
                return save_task_bound_reflection_application(
                    handler, context, checkpoint, receipt,
                );
            }
            Err(failure) => return Err(FormalExecutionFailure::from_sidecar(failure)),
        };
        let expected_score = (prepare.eligibility != "already_reviewed")
            .then_some(draft.score)
            .flatten();
        validate_reflection_submit_response(
            &prepare,
            &json!({"score": expected_score}),
            &response,
        )?;
        let value = serde_json::to_value(response).map_err(|_| {
            FormalExecutionFailure::failed("xingshi.formal_reflection_submit_response_invalid")
        })?;
        checkpoint.reflection_task_submit_receipt = Some(value.clone());
        handler.save_checkpoint_fenced(context, checkpoint)?;
        value
    };
    let response: XingshiReflectionSubmitResponse = serde_json::from_value(response_value.clone())
        .map_err(|_| {
            FormalExecutionFailure::failed("xingshi.formal_reflection_submit_response_invalid")
        })?;
    let expected_score = (prepare.eligibility != "already_reviewed")
        .then_some(draft.score)
        .flatten();
    validate_reflection_submit_response(&prepare, &json!({"score": expected_score}), &response)?;
    let governance_submission = if response.governance_request_id.is_some() {
        if let Some(saved) = checkpoint.reflection_governance_submission.clone() {
            Some(saved)
        } else {
            let submitted = submit_reflection_governance(handler, context, &prepare.execution_id)?;
            checkpoint.reflection_governance_submission = Some(submitted.clone());
            handler.save_checkpoint_fenced(context, checkpoint)?;
            Some(submitted)
        }
    } else {
        None
    };
    let mut receipt = base_receipt("applied");
    receipt["execution_id"] = json!(prepare.execution_id);
    receipt["prepare_receipt_sha256"] = json!(prepare.receipt_sha256);
    receipt["submit_receipt_sha256"] = json!(response.receipt_sha256);
    receipt["submit_state"] = json!(response.state);
    receipt["governance_submission"] = governance_submission.unwrap_or(Value::Null);
    save_task_bound_reflection_application(handler, context, checkpoint, receipt)
}

fn submit_reflection_governance<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &JobExecutionContext,
    execution_id: &str,
) -> Result<Value, FormalExecutionFailure> {
    require_execution_lease(context)?;
    let beichen = handler.app.state::<DesktopBeichenState>();
    let prepared = beichen
        .xingshi_formal_reflection_governance(
            &context.job().trace,
            &json!({"execution_id": execution_id}),
            context.cancellation_token().as_ref(),
        )
        .map_err(FormalExecutionFailure::from_sidecar)?;
    let field = |name: &str| {
        prepared.get(name).and_then(Value::as_str).ok_or_else(|| {
            FormalExecutionFailure::failed("xingshi.formal_reflection_governance_invalid")
        })
    };
    let frozen: crate::beichen::GovernanceContentFreezeResult = serde_json::from_value(
        prepared.get("candidate").cloned().unwrap_or(Value::Null),
    )
    .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_reflection_governance_invalid"))?;
    let kind = match field("kind")? {
        "persona_update" => yichen_xingshi_runtime::GovernanceProposalKind::PersonaUpdate,
        "work_mode_update" => yichen_xingshi_runtime::GovernanceProposalKind::WorkModeUpdate,
        _ => {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_reflection_governance_invalid",
            ));
        }
    };
    require_execution_lease(context)?;
    let governance = handler
        .app
        .state::<DesktopPostgresState>()
        .governance()
        .map_err(|_| {
            FormalExecutionFailure::failed("xingshi.formal_reflection_governance_unavailable")
        })?;
    let proposal = governance
        .create_reflection_governance_proposal(
            &yichen_xingshi_runtime::CreateGovernanceProposalRequest {
                kind,
                reason: field("reason")?.to_owned(),
                candidate_ref: frozen.candidate_ref,
                candidate_sha256: frozen.candidate_sha256,
                candidate_byte_length: frozen.candidate_byte_length,
                base_revision: frozen.base_revision,
                target_person_id: None,
                target_identity_person_id: None,
                desired_beichen_core_enabled: None,
                removal_destination_group_id: None,
                requested_by_person_id: None,
            },
            field("governance_request_id")?,
            field("document_sha256")?,
        )
        .map_err(|_| {
            FormalExecutionFailure::failed("xingshi.formal_reflection_governance_create_failed")
        })?;
    if proposal.proposal_id != field("proposal_id")? {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_reflection_governance_invalid",
        ));
    }
    require_execution_lease(context)?;
    let submitted = beichen
        .xingshi_formal_reflection_governance(
            &context.job().trace,
            &json!({
                "execution_id": execution_id,
                "proposal_id": proposal.proposal_id,
                "candidate_sha256": proposal.candidate_sha256,
            }),
            context.cancellation_token().as_ref(),
        )
        .map_err(FormalExecutionFailure::from_sidecar)?;
    if submitted.get("submitted").and_then(Value::as_bool) != Some(true)
        || submitted.get("proposal_id").and_then(Value::as_str)
            != Some(proposal.proposal_id.as_str())
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_reflection_governance_invalid",
        ));
    }
    Ok(submitted)
}

fn build_reflection_evidence_bundle(
    snapshot: DailySelfReflectionEvidenceSnapshot,
    window_start: &str,
    window_end_exclusive: &str,
) -> Result<Value, FormalExecutionFailure> {
    let mut entries =
        Vec::with_capacity(snapshot.records.len() + snapshot.supporting_records.len());
    for record in snapshot.records {
        let record_ref = format!(
            "formal-memory:{}:r{}",
            record.canonical_memory_id, record.revision
        );
        let encoded = serde_json::to_string(&json!({
            "evidence_kind": "formal_memory",
            "payload": record,
        }))
        .map_err(|_| {
            FormalExecutionFailure::failed("xingshi.formal_reflection_evidence_invalid")
        })?;
        entries.push((record_ref, encoded));
    }
    for record in snapshot.supporting_records {
        let record_ref = record.record_ref.clone();
        let encoded = serde_json::to_string(&record).map_err(|_| {
            FormalExecutionFailure::failed("xingshi.formal_reflection_evidence_invalid")
        })?;
        entries.push((record_ref, encoded));
    }

    let mut batches = Vec::new();
    let mut current_records = Vec::new();
    let mut current_refs = Vec::new();
    let mut current_bytes = 0_usize;
    for (record_ref, encoded) in entries {
        let added = encoded.len() + usize::from(!current_records.is_empty());
        if encoded.len() > REFLECTION_EVIDENCE_BATCH_HARD_MAX_BYTES {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_reflection_evidence_too_large",
            ));
        }
        if !current_records.is_empty()
            && current_bytes.saturating_add(added) > REFLECTION_EVIDENCE_BATCH_MAX_BYTES
        {
            batches.push(reflection_evidence_batch(
                batches.len(),
                &current_refs,
                &current_records,
            )?);
            current_records.clear();
            current_refs.clear();
            current_bytes = 0;
        }
        current_refs.push(record_ref);
        current_bytes =
            current_bytes.saturating_add(encoded.len() + usize::from(!current_records.is_empty()));
        current_records.push(encoded);
    }
    if !current_records.is_empty() {
        batches.push(reflection_evidence_batch(
            batches.len(),
            &current_refs,
            &current_records,
        )?);
    }
    let p0_batch_refs = batches
        .iter()
        .filter_map(|batch| batch.get("batch_ref").and_then(Value::as_str))
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    let record_count = batches
        .iter()
        .filter_map(|batch| batch.get("record_refs").and_then(Value::as_array))
        .map(Vec::len)
        .sum::<usize>();
    let mut body = json!({
        "schema_version": 1,
        "field_key": "self_reflection_reference",
        "target_revision": snapshot.target_revision,
        "window_start": window_start,
        "window_end_exclusive": window_end_exclusive,
        "record_count": record_count,
        "source_fingerprint_sha256": snapshot.source_fingerprint_sha256,
        "p0_batch_refs": p0_batch_refs,
        "p0_batches": batches,
        "coverage_complete": true,
    });
    let coverage_sha256 = canonical_value_sha256(&body)?;
    body.as_object_mut()
        .expect("static reflection evidence body is an object")
        .insert("coverage_sha256".to_owned(), Value::String(coverage_sha256));
    Ok(body)
}

fn reflection_evidence_batch(
    ordinal: usize,
    record_refs: &[String],
    records: &[String],
) -> Result<Value, FormalExecutionFailure> {
    let content = records.join("\n");
    if content.len() > REFLECTION_EVIDENCE_BATCH_HARD_MAX_BYTES {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_reflection_evidence_too_large",
        ));
    }
    let batch_sha256 = sha256_bytes(content.as_bytes());
    Ok(json!({
        "batch_ref": format!("reflection-p0:{ordinal}:{batch_sha256}"),
        "record_refs": record_refs,
        "content": content,
        "batch_sha256": batch_sha256,
    }))
}

fn validate_reflection_target_receipt(
    request: &XingshiReflectionTargetRequest,
    receipt: &XingshiReflectionTargetReceipt,
) -> Result<(), FormalExecutionFailure> {
    let input = serde_json::to_value(request).map_err(|_| {
        FormalExecutionFailure::failed("xingshi.formal_reflection_target_response_invalid")
    })?;
    let mut receipt_body = serde_json::to_value(receipt).map_err(|_| {
        FormalExecutionFailure::failed("xingshi.formal_reflection_target_response_invalid")
    })?;
    receipt_body
        .as_object_mut()
        .ok_or_else(|| {
            FormalExecutionFailure::failed("xingshi.formal_reflection_target_response_invalid")
        })?
        .remove("target_receipt_sha256");
    if receipt.schema_version != 1
        || receipt.formal_run_id != request.formal_run_id
        || receipt.formal_step_id != request.formal_step_id
        || receipt.daily_commit_receipt_sha256 != request.daily_commit_receipt_sha256
        || receipt.daily_source_manifest_sha256 != request.daily_source_manifest_sha256
        || receipt.checked_at != request.checked_at
        || receipt.daily_cutoff != request.daily_cutoff
        || receipt.target.field_key != "self_reflection_reference"
        || receipt.blank != receipt.target.content.trim().is_empty()
        || (receipt.blank && receipt.mature_strictly_over_7d)
        || receipt.target.content_sha256 != sha256_bytes(receipt.target.content.as_bytes())
        || receipt.input_sha256 != canonical_value_sha256(&input)?
        || receipt.target_receipt_sha256 != canonical_value_sha256(&receipt_body)?
        || !valid_sha256(&receipt.input_sha256)
        || !valid_sha256(&receipt.target_receipt_sha256)
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_reflection_target_response_invalid",
        ));
    }
    Ok(())
}

fn validate_reflection_submit_response(
    prepare: &XingshiReflectionPrepareReceipt,
    expected: &Value,
    response: &XingshiReflectionSubmitResponse,
) -> Result<(), FormalExecutionFailure> {
    let expected_score = expected.get("score").and_then(Value::as_u64);
    if response.schema_version != 1
        || response.execution_id != prepare.execution_id
        || response.score.map(u64::from) != expected_score
        || response.decision.trim().is_empty()
        || response.state.trim().is_empty()
        || response.result_artifact_ref.trim().is_empty()
        || !valid_sha256(&response.result_artifact_sha256)
        || !valid_sha256(&response.receipt_sha256)
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_reflection_submit_response_invalid",
        ));
    }
    let mut receipt = serde_json::to_value(response).map_err(|_| {
        FormalExecutionFailure::failed("xingshi.formal_reflection_submit_response_invalid")
    })?;
    receipt
        .as_object_mut()
        .ok_or_else(|| {
            FormalExecutionFailure::failed("xingshi.formal_reflection_submit_response_invalid")
        })?
        .remove("receipt_sha256");
    if canonical_value_sha256(&receipt)? != response.receipt_sha256 {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_reflection_submit_response_invalid",
        ));
    }
    Ok(())
}

fn validate_reflection_task_preview_receipt(
    request: &XingshiReflectionTaskPreviewRequest,
    receipt: &XingshiReflectionTaskPreviewReceipt,
) -> Result<(), FormalExecutionFailure> {
    let input = serde_json::to_value(request).map_err(|_| {
        FormalExecutionFailure::failed("xingshi.formal_reflection_preview_response_invalid")
    })?;
    let mut body = serde_json::to_value(receipt).map_err(|_| {
        FormalExecutionFailure::failed("xingshi.formal_reflection_preview_response_invalid")
    })?;
    body.as_object_mut()
        .ok_or_else(|| {
            FormalExecutionFailure::failed("xingshi.formal_reflection_preview_response_invalid")
        })?
        .remove("preview_receipt_sha256");
    if receipt.schema_version != 1
        || receipt.formal_run_id != request.formal_run_id
        || receipt.formal_step_id != request.formal_step_id
        || receipt.daily_source_manifest_sha256 != request.daily_source_manifest_sha256
        || receipt.checked_at != request.checked_at
        || receipt.daily_cutoff != request.daily_cutoff
        || receipt.target.field_key != "self_reflection_reference"
        || receipt.blank != receipt.target.content.trim().is_empty()
        || (receipt.blank && receipt.mature_strictly_over_7d)
        || receipt.target.content_sha256 != sha256_bytes(receipt.target.content.as_bytes())
        || receipt.input_sha256 != canonical_value_sha256(&input)?
        || receipt.preview_receipt_sha256 != canonical_value_sha256(&body)?
        || !valid_sha256(&receipt.input_sha256)
        || !valid_sha256(&receipt.preview_receipt_sha256)
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_reflection_preview_response_invalid",
        ));
    }
    Ok(())
}

fn validate_reflection_task_context(
    context: &XingshiReflectionTaskContext,
    evidence_bundle: Option<&Value>,
) -> Result<(), FormalExecutionFailure> {
    let expected_eligibility = if context.preview.blank {
        "empty"
    } else if !context.preview.mature_strictly_over_7d {
        "not_mature"
    } else if context.preview.already_reviewed {
        "already_reviewed"
    } else if evidence_bundle.is_some() {
        "due"
    } else {
        "evidence_unavailable"
    };
    let evidence_valid = match evidence_bundle {
        Some(bundle) => {
            context.evidence_available
                && context.evidence_coverage_sha256.as_deref()
                    == bundle.get("coverage_sha256").and_then(Value::as_str)
                && bundle.get("field_key").and_then(Value::as_str)
                    == Some(context.preview.target.field_key.as_str())
                && bundle.get("target_revision").and_then(Value::as_u64)
                    == Some(context.preview.target.revision)
                && bundle.get("window_start").and_then(Value::as_str)
                    == context.preview.target.modified_at.as_deref()
                && bundle.get("window_end_exclusive").and_then(Value::as_str)
                    == Some(context.preview.daily_cutoff.as_str())
                && context
                    .evidence_coverage_sha256
                    .as_deref()
                    .is_some_and(valid_sha256)
        }
        None => !context.evidence_available && context.evidence_coverage_sha256.is_none(),
    };
    if context.schema_version != 1
        || context.eligibility != expected_eligibility
        || !evidence_valid
        || (context.eligibility == "due") != evidence_bundle.is_some()
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_reflection_context_invalid",
        ));
    }
    Ok(())
}

fn validate_reflection_prepare_receipt(
    request: &XingshiReflectionPrepareRequest,
    evidence_bundle: Option<&Value>,
    receipt: &XingshiReflectionPrepareReceipt,
) -> Result<(), FormalExecutionFailure> {
    let mut body = serde_json::to_value(receipt).map_err(|_| {
        FormalExecutionFailure::failed("xingshi.formal_reflection_prepare_response_invalid")
    })?;
    body.as_object_mut()
        .ok_or_else(|| {
            FormalExecutionFailure::failed("xingshi.formal_reflection_prepare_response_invalid")
        })?
        .remove("receipt_sha256");
    let eligibility_valid = matches!(
        receipt.eligibility.as_str(),
        "empty" | "not_mature" | "already_reviewed" | "evidence_unavailable" | "due"
    );
    let evidence_valid = match (evidence_bundle, receipt.evidence_window.as_ref()) {
        (Some(bundle), Some(window)) if receipt.score_allowed => {
            window.window_start.as_deref() == bundle["window_start"].as_str()
                && window.window_end_exclusive.as_deref() == bundle["window_end_exclusive"].as_str()
                && window.record_count == bundle["record_count"].as_u64()
                && window.source_fingerprint_sha256.as_deref()
                    == bundle["source_fingerprint_sha256"].as_str()
                && window.p0_batch_refs.as_ref()
                    == serde_json::from_value::<Vec<String>>(bundle["p0_batch_refs"].clone())
                        .ok()
                        .as_ref()
                && window.coverage_sha256.as_deref() == bundle["coverage_sha256"].as_str()
        }
        (_, None) if !receipt.score_allowed => true,
        _ => false,
    };
    if receipt.schema_version != 1
        || receipt.formal_run_id != request.formal_run_id
        || receipt.formal_step_id != request.formal_step_id
        || receipt.daily_commit_receipt_sha256 != request.daily_commit_receipt_sha256
        || receipt.daily_source_manifest_sha256 != request.daily_source_manifest_sha256
        || receipt.checked_at != request.checked_at
        || receipt.daily_cutoff != request.daily_cutoff
        || receipt.target != request.target_receipt.target
        || !eligibility_valid
        || receipt.score_allowed != (receipt.eligibility == "due")
        || receipt.review_id.is_some() != receipt.score_allowed
        || !evidence_valid
        || !valid_sha256(&receipt.input_sha256)
        || !valid_sha256(&receipt.receipt_sha256)
        || receipt.receipt_sha256 != canonical_value_sha256(&body)?
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_reflection_prepare_response_invalid",
        ));
    }
    Ok(())
}

fn execute_backup_step<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &mut JobExecutionContext,
    run: &FormalRunRecord,
) -> Result<(), FormalExecutionFailure> {
    if run.task_kind != FormalTaskKind::MonthlyBackup {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_backup_task_invalid",
        ));
    }
    let postgres = handler.app.state::<DesktopPostgresState>();
    let store = postgres
        .xingshi_formal()
        .map_err(FormalExecutionFailure::failed)?;
    let backup = postgres
        .xingshi_formal_backup()
        .map_err(FormalExecutionFailure::failed)?;
    let mut checkpoint = handler
        .artifacts
        .load_or_new_checkpoint(&run.run_id)
        .map_err(FormalExecutionFailure::failed)?;
    let backup_id = format!(
        "xbackup_{}",
        sha256_parts(&[&run.workspace_id, &run.period_key, &run.run_id])
    );
    let input_value = json!({
        "backup_id": backup_id,
        "run_id": run.run_id,
        "workspace_id": run.workspace_id,
        "period_key": run.period_key,
    });
    let input_sha256 = canonical_value_sha256(&input_value)?;
    let step_id = context.step().step_id.clone();
    let attempt = context.step().attempt;
    handler.execute_store_step(
        &store,
        context.lease_guard(),
        run,
        step_id,
        attempt,
        FormalStepKind::Backup,
        input_sha256,
        Vec::new(),
        || {
            require_execution_lease(context)?;
            // The backup request is an idempotent operation identity. Reuse
            // the run's durable creation time across worker/lease retries;
            // recomputing wall-clock time would make a completed baseline
            // look like a conflicting backup on replay.
            let created_at_unix_ms = run.created_at_unix_ms;
            let receipt = backup
                .create_incremental_backup_fenced(
                    BackupRequest {
                        backup_id,
                        run_id: run.run_id.clone(),
                        workspace_id: run.workspace_id.clone(),
                        period_key: run.period_key.clone(),
                        created_at_unix_ms,
                    },
                    &execution_lease_fence(context, FormalStepKind::Backup),
                    created_at_unix_ms,
                )
                .map_err(|error| {
                    if error.kind() == XingshiFormalErrorKind::Conflict
                        && (context.execution_cancelled() || context.lease_fence().is_err())
                    {
                        FormalExecutionFailure::stopped()
                    } else {
                        FormalExecutionFailure::from_backup_error(error)
                    }
                })?;
            require_execution_lease(context)?;
            let notebook_request = XingshiFormalNotebookBackupRequest {
                schema_version: 1,
                run_id: run.run_id.clone(),
                workspace_id: run.workspace_id.clone(),
                period_key: run.period_key.clone(),
                postgres_manifest_sha256: receipt.manifest_sha256.clone(),
            };
            let notebook_response = handler
                .app
                .state::<DesktopBeichenState>()
                .xingshi_formal_notebook_backup(
                    &ipc::fresh_trace().map_err(FormalExecutionFailure::failed)?,
                    &notebook_request,
                    context.cancellation_token().as_ref(),
                )
                .map_err(FormalExecutionFailure::from_sidecar)?;
            validate_notebook_backup_response(&notebook_request, &notebook_response)?;
            require_execution_lease(context)?;
            let value = serde_json::to_value(&receipt).map_err(|_| {
                FormalExecutionFailure::failed("xingshi.formal_backup_receipt_invalid")
            })?;
            let notebook_value = serde_json::to_value(&notebook_response).map_err(|_| {
                FormalExecutionFailure::failed("xingshi.formal_notebook_backup_receipt_invalid")
            })?;
            let (artifact_ref, file_sha256) = handler.save_json_fenced(context, &value)?;
            checkpoint.backup_artifact_ref = Some(artifact_ref.clone());
            checkpoint.backup_artifact_file_sha256 = Some(file_sha256);
            checkpoint.backup_manifest_sha256 = Some(receipt.manifest_sha256.clone());
            checkpoint.notebook_backup_receipt = Some(notebook_value);
            checkpoint.notebook_backup_receipt_sha256 =
                Some(notebook_response.receipt_sha256.clone());
            checkpoint.notebook_backup_chain_sha256 = Some(notebook_response.chain_sha256.clone());
            checkpoint.notebook_backup_segment_count = Some(notebook_response.segment_count);
            handler.save_checkpoint_fenced(context, &mut checkpoint)?;
            let output_sha256 = canonical_value_sha256(&json!({
                "postgres_manifest_sha256": receipt.manifest_sha256,
                "notebook_receipt_sha256": notebook_response.receipt_sha256,
                "notebook_chain_sha256": notebook_response.chain_sha256,
                "notebook_segment_count": notebook_response.segment_count,
            }))?;
            Ok(FormalStepCompletion {
                status: FormalStepStatus::Completed,
                output_sha256,
                output_artifact_ref: Some(artifact_ref),
                beichen_run_id: None,
            })
        },
    )?;
    let artifact_ref = checkpoint.backup_artifact_ref.as_ref().ok_or_else(|| {
        FormalExecutionFailure::failed("xingshi.formal_checkpoint_integrity_mismatch")
    })?;
    let file_sha256 = checkpoint
        .backup_artifact_file_sha256
        .as_ref()
        .ok_or_else(|| {
            FormalExecutionFailure::failed("xingshi.formal_checkpoint_integrity_mismatch")
        })?;
    let receipt_value = handler
        .artifacts
        .load_json(artifact_ref, file_sha256)
        .map_err(FormalExecutionFailure::failed)?;
    let receipt = serde_json::from_value::<XingshiIncrementalBackupReceipt>(receipt_value.clone())
        .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_backup_receipt_invalid"))?;
    if checkpoint.backup_manifest_sha256.as_deref() != Some(receipt.manifest_sha256.as_str()) {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_backup_checkpoint_integrity_mismatch",
        ));
    }
    let notebook_value = checkpoint.notebook_backup_receipt.clone().ok_or_else(|| {
        FormalExecutionFailure::failed("xingshi.formal_notebook_backup_checkpoint_missing")
    })?;
    let notebook_receipt =
        serde_json::from_value::<XingshiFormalNotebookBackupResponse>(notebook_value.clone())
            .map_err(|_| {
                FormalExecutionFailure::failed("xingshi.formal_notebook_backup_receipt_invalid")
            })?;
    let notebook_request = XingshiFormalNotebookBackupRequest {
        schema_version: 1,
        run_id: run.run_id.clone(),
        workspace_id: run.workspace_id.clone(),
        period_key: run.period_key.clone(),
        postgres_manifest_sha256: receipt.manifest_sha256.clone(),
    };
    validate_notebook_backup_response(&notebook_request, &notebook_receipt)?;
    if checkpoint.notebook_backup_receipt_sha256.as_deref()
        != Some(notebook_receipt.receipt_sha256.as_str())
        || checkpoint.notebook_backup_chain_sha256.as_deref()
            != Some(notebook_receipt.chain_sha256.as_str())
        || checkpoint.notebook_backup_segment_count != Some(notebook_receipt.segment_count)
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_notebook_backup_checkpoint_integrity_mismatch",
        ));
    }
    store
        .record_barrier_fenced(
            RecordBarrierRequest {
                run_id: run.run_id.clone(),
                barrier_id: "backup-verified".to_owned(),
                barrier_kind: FormalBarrierKind::BackupVerified,
                status: BarrierStatus::Satisfied,
                evidence: json!({
                    "incremental_backup_receipt": receipt_value,
                    "manifest_sha256": checkpoint.backup_manifest_sha256,
                    "notebook_backup_receipt": notebook_value,
                    "notebook_receipt_sha256": checkpoint.notebook_backup_receipt_sha256,
                    "notebook_chain_sha256": checkpoint.notebook_backup_chain_sha256,
                    "notebook_segment_count": checkpoint.notebook_backup_segment_count,
                }),
                now_unix_ms: ipc::unix_time_ms().map_err(FormalExecutionFailure::failed)?,
            },
            &execution_lease_fence(context, FormalStepKind::Backup),
        )
        .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_barrier_record_failed"))?;
    if let Some(baseline) = receipt.baseline_backup.as_ref() {
        require_execution_lease(context)?;
        handler
            .app
            .state::<DesktopXingshiRecoveryState>()
            .reconcile_after_backup(
                &handler.app,
                baseline,
                (run.trigger_kind == "recovery_repair").then_some(run.run_id.as_str()),
                ipc::unix_time_ms().map_err(FormalExecutionFailure::failed)?,
            )
            .map_err(|_| FormalExecutionFailure::failed("xingshi.recovery.reconcile_failed"))?;
    }
    Ok(())
}

fn validate_notebook_backup_response(
    request: &XingshiFormalNotebookBackupRequest,
    response: &XingshiFormalNotebookBackupResponse,
) -> Result<(), FormalExecutionFailure> {
    if request.schema_version != 1
        || response.schema_version != 1
        || response.run_id != request.run_id
        || response.workspace_id != request.workspace_id
        || response.period_key != request.period_key
        || response.postgres_manifest_sha256 != request.postgres_manifest_sha256
        || !response.verified
        || !valid_sha256(&response.postgres_manifest_sha256)
        || !valid_sha256(&response.receipt_sha256)
        || !valid_sha256(&response.chain_sha256)
        || !valid_notebook_backup_target_id(&response.target_id)
        || parse_month_key(&response.period_key).is_err()
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_notebook_backup_receipt_invalid",
        ));
    }
    match response.status {
        XingshiFormalNotebookBackupStatus::Completed => {
            if response.from_change_seq == 0
                || response.to_change_seq < response.from_change_seq
                || response.segment_count == 0
                || response.entry_count
                    != response
                        .to_change_seq
                        .checked_sub(response.from_change_seq)
                        .and_then(|span| span.checked_add(1))
                        .ok_or_else(|| {
                            FormalExecutionFailure::failed(
                                "xingshi.formal_notebook_backup_receipt_invalid",
                            )
                        })?
                || !notebook_artifact_fields_are_complete(response)
            {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_notebook_backup_receipt_invalid",
                ));
            }
        }
        XingshiFormalNotebookBackupStatus::Noop => {
            if response.from_change_seq != response.to_change_seq
                || response.entry_count != 0
                || response.segment_file.is_some()
                || response.segment_sha256.is_some()
                || response.manifest_file.is_some()
                || response.manifest_sha256.is_some()
            {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_notebook_backup_receipt_invalid",
                ));
            }
        }
    }
    let mut unsigned = serde_json::to_value(response).map_err(|_| {
        FormalExecutionFailure::failed("xingshi.formal_notebook_backup_receipt_invalid")
    })?;
    let receipt_sha256 = unsigned
        .as_object_mut()
        .and_then(|object| object.remove("receipt_sha256"))
        .and_then(|value| value.as_str().map(str::to_owned))
        .ok_or_else(|| {
            FormalExecutionFailure::failed("xingshi.formal_notebook_backup_receipt_invalid")
        })?;
    if receipt_sha256 != response.receipt_sha256
        || canonical_value_sha256(&unsigned)? != response.receipt_sha256
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_notebook_backup_receipt_invalid",
        ));
    }
    Ok(())
}

fn notebook_artifact_fields_are_complete(response: &XingshiFormalNotebookBackupResponse) -> bool {
    let files = [
        response.segment_file.as_deref(),
        response.manifest_file.as_deref(),
    ];
    let hashes = [
        response.segment_sha256.as_deref(),
        response.manifest_sha256.as_deref(),
    ];
    files.into_iter().all(|value| {
        value.is_some_and(|value| {
            !value.is_empty()
                && value.len() <= 4_096
                && value != "."
                && value != ".."
                // The sidecar owns the backup root.  A receipt may name only
                // one artifact below it, never a path that can escape it.
                && !value.chars().any(|character| {
                    matches!(character, '\0' | '\r' | '\n' | '/' | '\\' | ':')
                })
        })
    }) && hashes
        .into_iter()
        .all(|value| value.is_some_and(valid_sha256))
}

fn valid_notebook_backup_target_id(value: &str) -> bool {
    let mut bytes = value.bytes();
    matches!(bytes.next(), Some(byte) if byte.is_ascii_alphanumeric())
        && value.len() <= 160
        && bytes
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'))
}

fn finalize_before_followup(
    finalize: impl FnOnce() -> Result<(), FormalExecutionFailure>,
    followup: impl FnOnce() -> Result<(), FormalExecutionFailure>,
) -> Result<(), FormalExecutionFailure> {
    finalize()?;
    followup()
}

#[cfg(test)]
#[path = "xingshi_reflection_followup_tests.rs"]
mod reflection_followup_tests;

fn execute_completed_cognition_followup<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &JobExecutionContext,
    original_run: &FormalRunRecord,
) -> Result<(), FormalExecutionFailure> {
    require_execution_lease(context)?;
    let store = handler.app.state::<DesktopPostgresState>()
        .xingshi_formal().map_err(FormalExecutionFailure::failed)?;
    let (run, job, receipt) = store
        .get_run_completion(&original_run.workspace_id, &context.job().created_by, &original_run.run_id)
        .map_err(|error| FormalExecutionFailure::failed(map_formal_status_source_error_kind(error.kind())))?
        .ok_or_else(|| FormalExecutionFailure::failed("xingshi.formal_run_not_found"))?;
    if !completed_cognition_run(&run) || receipt.is_none()
        || job.job_id != context.job().job_id
        || context.step().step_id != "05-finalize"
    {
        return Err(FormalExecutionFailure::failed("xingshi.formal_finalize_integrity_mismatch"));
    }
    let mut checkpoint = handler.artifacts.load_or_new_checkpoint(&run.run_id)
        .map_err(FormalExecutionFailure::failed)?;
    if checkpoint.reflection_application_receipt.is_some() {
        return Ok(());
    }
    let source_binding = match checkpoint.source_binding.clone() {
        Some(saved) => saved,
        None => store.get_source_binding(&run.run_id)
            .map_err(|error| FormalExecutionFailure::failed(map_formal_status_source_error_kind(error.kind())))?
            .ok_or_else(|| FormalExecutionFailure::failed("xingshi.formal_source_not_bound"))?,
    };
    let source = formal_source_material(&run, &source_binding)?;
    let proposal_step_id = "03-daily-cognition-and-temporary-knowledge";
    let saved = checkpoint.completed_model_steps.get(proposal_step_id).cloned()
        .filter(|saved| saved.output_kind == "proposal" && !saved.beichen_run_id.is_empty())
        .ok_or_else(|| FormalExecutionFailure::failed("xingshi.formal_proposal_checkpoint_missing"))?;
    let value = handler.artifacts.load_json(&saved.host_artifact_ref, &saved.host_artifact_file_sha256)
        .map_err(FormalExecutionFailure::failed)?;
    if canonical_value_sha256(&value)? != saved.output_sha256 {
        return Err(FormalExecutionFailure::failed("xingshi.formal_checkpoint_integrity_mismatch"));
    }
    let proposal: ProposalEnvelope = serde_json::from_value(value)
        .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_proposal_invalid"))?;
    if proposal.run_id != run.run_id || proposal.step_id != proposal_step_id
        || proposal.source_manifest_sha256 != source.projection_sha256
        || !proposal.is_task_bound_direct()
    {
        return Err(FormalExecutionFailure::failed("xingshi.formal_proposal_binding_mismatch"));
    }
    validate_task_bound_reflection_proposal(&run, &checkpoint, &proposal)?;
    apply_task_bound_reflection_after_commit(handler, context, &run, &source,
        &mut checkpoint, proposal.self_reflection.as_ref(), Some(&saved.beichen_run_id))?;
    Ok(())
}

fn execute_finalize_step<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &JobExecutionContext,
    run: &FormalRunRecord,
) -> Result<(), FormalExecutionFailure> {
    let postgres = handler.app.state::<DesktopPostgresState>();
    let store = postgres
        .xingshi_formal()
        .map_err(FormalExecutionFailure::failed)?;
    let checkpoint = handler
        .artifacts
        .load_or_new_checkpoint(&run.run_id)
        .map_err(FormalExecutionFailure::failed)?;
    let (
        final_status,
        commit_sha256,
        backup_manifest_sha256,
        notebook_backup_receipt_sha256,
        notebook_backup_chain_sha256,
        notebook_backup_segment_count,
    ) = match run.task_kind {
        FormalTaskKind::MonthlyBackup => {
            let manifest_sha256 = checkpoint
                .backup_manifest_sha256
                .clone()
                .filter(|value| valid_sha256(value))
                .ok_or_else(|| {
                    FormalExecutionFailure::failed("xingshi.formal_backup_checkpoint_missing")
                })?;
            let notebook_value = checkpoint.notebook_backup_receipt.clone().ok_or_else(|| {
                FormalExecutionFailure::failed("xingshi.formal_notebook_backup_checkpoint_missing")
            })?;
            let notebook_receipt =
                serde_json::from_value::<XingshiFormalNotebookBackupResponse>(notebook_value)
                    .map_err(|_| {
                        FormalExecutionFailure::failed(
                            "xingshi.formal_notebook_backup_receipt_invalid",
                        )
                    })?;
            validate_notebook_backup_response(
                &XingshiFormalNotebookBackupRequest {
                    schema_version: 1,
                    run_id: run.run_id.clone(),
                    workspace_id: run.workspace_id.clone(),
                    period_key: run.period_key.clone(),
                    postgres_manifest_sha256: manifest_sha256.clone(),
                },
                &notebook_receipt,
            )?;
            let notebook_receipt_sha256 = checkpoint
                .notebook_backup_receipt_sha256
                .clone()
                .filter(|value| valid_sha256(value))
                .ok_or_else(|| {
                    FormalExecutionFailure::failed(
                        "xingshi.formal_notebook_backup_checkpoint_missing",
                    )
                })?;
            if notebook_receipt.receipt_sha256 != notebook_receipt_sha256 {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_notebook_backup_checkpoint_integrity_mismatch",
                ));
            }
            if checkpoint.notebook_backup_chain_sha256.as_deref()
                != Some(notebook_receipt.chain_sha256.as_str())
                || checkpoint.notebook_backup_segment_count != Some(notebook_receipt.segment_count)
            {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_notebook_backup_checkpoint_integrity_mismatch",
                ));
            }
            (
                FormalRunStatus::Completed,
                None,
                Some(manifest_sha256),
                Some(notebook_receipt_sha256),
                Some(notebook_receipt.chain_sha256),
                Some(notebook_receipt.segment_count),
            )
        }
        FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization
        | FormalTaskKind::WeeklyJournal
        | FormalTaskKind::MonthlyJournal
        | FormalTaskKind::YearlyJournal => match checkpoint.commit_was_noop {
            Some(true) => (FormalRunStatus::CompletedNoop, None, None, None, None, None),
            Some(false) => (
                FormalRunStatus::Completed,
                Some(checkpoint.commit_output_sha256.clone().ok_or_else(|| {
                    FormalExecutionFailure::failed("xingshi.formal_commit_checkpoint_missing")
                })?),
                None,
                None,
                None,
                None,
            ),
            None => {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_commit_checkpoint_missing",
                ));
            }
        },
    };
    if matches!(
        run.status,
        FormalRunStatus::Completed | FormalRunStatus::CompletedNoop
    ) {
        if run.status == final_status {
            return Ok(());
        }
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_finalize_integrity_mismatch",
        ));
    }
    let result = json!({
        "schema_version": 1,
        "run_id": run.run_id,
        "task_kind": run.task_kind,
        "period_key": run.period_key,
        "status": final_status,
        "source_manifest_sha256": run.source_manifest_sha256,
        "commit_sha256": commit_sha256,
        "backup_manifest_sha256": backup_manifest_sha256,
        "backup_notebook_receipt_sha256": notebook_backup_receipt_sha256,
        "backup_notebook_chain_sha256": notebook_backup_chain_sha256,
        "backup_notebook_segment_count": notebook_backup_segment_count,
    });
    let result_sha256 = canonical_value_sha256(&result)?;
    let (artifact_ref, _) = handler.save_json_fenced(context, &result)?;
    let step_id = context.step().step_id.clone();
    let attempt = context.step().attempt;
    let finalize_fence = execution_lease_fence(context, FormalStepKind::Finalize);
    let started = store
        .start_step_fenced(
            StartStepRequest {
                run_id: run.run_id.clone(),
                step_id: step_id.clone(),
                step_kind: FormalStepKind::Finalize,
                attempt,
                input_sha256: result_sha256.clone(),
                input_artifact_refs: vec![artifact_ref.clone()],
                now_unix_ms: ipc::unix_time_ms().map_err(FormalExecutionFailure::failed)?,
            },
            &finalize_fence,
        )
        .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_step_start_failed"))?;
    if matches!(
        started.status,
        FormalStepStatus::Completed | FormalStepStatus::CompletedNoop
    ) {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_finalize_integrity_mismatch",
        ));
    }
    require_execution_lease(context)?;
    // `finalize_run_fenced` owns the receipt, period-head advance, run terminal
    // state, and finalize-step completion in one PostgreSQL transaction.
    store
        .finalize_run_fenced(
            &run.run_id,
            final_status,
            result,
            &finalize_fence,
            ipc::unix_time_ms().map_err(FormalExecutionFailure::failed)?,
        )
        .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_finalize_failed"))?;
    Ok(())
}

struct FormalModelOutput {
    output: Value,
    output_sha256: String,
    beichen_run_id: String,
}

fn accept_formal_model_step<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &JobExecutionContext,
    checkpoint_key: &str,
    checkpoint: &mut FormalRunCheckpoint,
) -> Result<(), FormalExecutionFailure> {
    if checkpoint
        .completed_model_steps
        .contains_key(checkpoint_key)
    {
        return Ok(());
    }
    let pending = checkpoint
        .prepared_model_steps
        .remove(checkpoint_key)
        .ok_or_else(|| FormalExecutionFailure::failed("xingshi.formal_model_checkpoint_missing"))?;
    checkpoint
        .completed_model_steps
        .insert(checkpoint_key.to_owned(), pending);
    handler.save_checkpoint_fenced(context, checkpoint)
}

#[derive(Clone)]
struct FormalSourceMaterial {
    binding_id: String,
    projection_sha256: String,
    p0_receipt_sha256: String,
    source_manifest_ref: Option<String>,
    batch_refs: Vec<String>,
    business_source_bundle: Option<Value>,
    formal_table_rows: Option<Value>,
    relationship_subjects: Option<Value>,
    source_fingerprint_sha256: String,
    target_journal_binding: XingshiTargetJournalBinding,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FrozenFormalRoute {
    #[serde(default)]
    kind: Option<String>,
    channel_id: String,
    model_id: String,
    generation: u64,
}

fn formal_source_material(
    run: &FormalRunRecord,
    source: &FormalSourceBindingReceipt,
) -> Result<FormalSourceMaterial, FormalExecutionFailure> {
    let source_fingerprint_sha256 = source.source_fingerprint_sha256().to_owned();
    let target_journal_binding = source.target_journal_binding().clone();
    let (binding_id, reading_view, source_manifest_ref, business_source_bundle) = match source {
        FormalSourceBindingReceipt::FormalMemoryBundle { manifest, .. } => (
            manifest.reading_view.projection_ref.clone(),
            &manifest.reading_view,
            Some(manifest.manifest_ref.clone()),
            // The full PostgreSQL bundle is transferred only at prepare time.
            // Subsequent typed submits consume the sidecar-owned frozen P0
            // evidence batches, never a host-business source bundle.
            None,
        ),
        FormalSourceBindingReceipt::HostBusinessBundle {
            bundle,
            reading_view,
        } => (
            reading_view.projection_ref.clone(),
            reading_view.as_ref(),
            None,
            Some(serde_json::to_value(bundle).map_err(|_| {
                FormalExecutionFailure::failed("xingshi.formal_business_source_invalid")
            })?),
        ),
    };
    if reading_view.projection_sha256
        != run
            .source_manifest_sha256
            .as_deref()
            .ok_or_else(|| FormalExecutionFailure::failed("xingshi.formal_source_not_bound"))?
        || reading_view.projection_policy_id != P0_READING_VIEW_POLICY_ID
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_source_binding_mismatch",
        ));
    }
    let mut batches = reading_view.batches.clone();
    batches.sort_by(|left, right| {
        left.ordinal
            .cmp(&right.ordinal)
            .then_with(|| left.batch_ref.cmp(&right.batch_ref))
    });
    if batches
        .windows(2)
        .any(|values| values[0].ordinal == values[1].ordinal)
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_source_binding_mismatch",
        ));
    }
    let batch_refs = batches
        .iter()
        .map(|batch| batch.batch_ref.clone())
        .collect::<Vec<_>>();
    let batch_stored_bytes = batches
        .iter()
        .map(|batch| (batch.batch_ref.clone(), batch.stored_bytes))
        .collect::<BTreeMap<_, _>>();
    if batch_stored_bytes.len() != batch_refs.len()
        || batch_stored_bytes
            .values()
            .any(|stored_bytes| *stored_bytes == 0 || *stored_bytes > MAX_FORMAL_BATCH_STORED_BYTES)
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_source_batch_budget_invalid",
        ));
    }
    Ok(FormalSourceMaterial {
        binding_id,
        projection_sha256: reading_view.projection_sha256.clone(),
        p0_receipt_sha256: reading_view.receipt_sha256.clone(),
        source_manifest_ref,
        batch_refs,
        business_source_bundle,
        formal_table_rows: None,
        relationship_subjects: None,
        source_fingerprint_sha256,
        target_journal_binding,
    })
}

fn frozen_relationship_subject_from_record(
    record: &RuntimeRelationshipHit,
) -> Result<(String, Value), FormalExecutionFailure> {
    if record.person_id.trim().is_empty()
        || record.record_id.trim().is_empty()
        || record.revision == 0
        || record
            .channel_identity_index
            .iter()
            .any(|(key, value)| key.trim().is_empty() || value.trim().is_empty())
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_relationship_subject_integrity",
        ));
    }
    let identity = format!("person:{}", record.person_id);
    let mut names = record
        .objective_identity_attributes
        .values()
        .filter(|value| !value.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    let mut current_values = json!({
        "objective_identity_attributes": record.objective_identity_attributes,
        "channel_identities": record.channel_identities,
        "objective_relationships": record.objective_relationships,
        "subjective_relationships": record.subjective_relationships,
        "subjective_affinity": record.subjective_affinity,
        "knowledge_and_experiences": record.knowledge_and_experiences,
        "long_term_summary": record.long_term_summary,
        "person_relationships": record.person_relationships,
        "occurred_week": record.occurred_week,
    });
    if let Some(notes) = record.temporary_notes.as_ref() {
        current_values["temporary_notes"] = json!(notes);
    }
    Ok((
        identity.clone(),
        json!({
            "sort_key": identity,
            "candidate_id": format!(
                "candidate_existing_{}",
                &sha256_bytes(record.record_id.as_bytes())[..32]
            ),
            "person_id": record.person_id,
            "revision": record.revision,
            "channel_identity_index": record.channel_identity_index,
            "current_channel_identity_index": record.channel_identity_index,
            "names": names,
            "current_values": current_values,
        }),
    ))
}

fn merge_frozen_relationship_subject(
    subjects: &mut BTreeMap<String, Value>,
    identity: String,
    candidate: Value,
) -> Result<(), FormalExecutionFailure> {
    let Some(existing) = subjects.get_mut(&identity) else {
        subjects.insert(identity, candidate);
        return Ok(());
    };
    if existing.get("person_id") != candidate.get("person_id")
        || existing.get("revision") != candidate.get("revision")
        || existing.get("current_channel_identity_index")
            != candidate.get("current_channel_identity_index")
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_relationship_subject_integrity",
        ));
    }
    let current_values_match =
        if existing["person_id"].is_null() && candidate["person_id"].is_null() {
            merge_frozen_new_channel_references(existing, &candidate)?
        } else {
            existing.get("current_values") == candidate.get("current_values")
        };
    if !current_values_match {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_relationship_subject_integrity",
        ));
    }
    let existing_names = existing["names"].as_array_mut().ok_or_else(|| {
        FormalExecutionFailure::failed("xingshi.formal_relationship_subject_integrity")
    })?;
    for name in candidate["names"].as_array().into_iter().flatten() {
        if !existing_names.contains(name) {
            existing_names.push(name.clone());
        }
    }
    existing_names.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
    let existing_channels = existing["channel_identity_index"]
        .as_object_mut()
        .ok_or_else(|| {
            FormalExecutionFailure::failed("xingshi.formal_relationship_subject_integrity")
        })?;
    for (key, value) in candidate["channel_identity_index"]
        .as_object()
        .into_iter()
        .flatten()
    {
        if existing_channels
            .get(key)
            .is_some_and(|existing_value| existing_value != value)
        {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_relationship_subject_integrity",
            ));
        }
        existing_channels.insert(key.clone(), value.clone());
    }
    Ok(())
}

fn merge_frozen_new_channel_references(
    existing: &mut Value,
    candidate: &Value,
) -> Result<bool, FormalExecutionFailure> {
    // Mutable nicknames enrich a new exact-account candidate; they are never
    // an identity key or a reason to reject another event from that account.
    let mut old_values = existing["current_values"].clone();
    let mut new_values = candidate["current_values"].clone();
    let Some(old_object) = old_values.as_object_mut() else {
        return Ok(false);
    };
    let Some(new_object) = new_values.as_object_mut() else {
        return Ok(false);
    };
    let mut old_channels: yichen_xingshi_runtime::ChannelIdentities = serde_json::from_value(
        old_object
            .remove("channel_identities")
            .unwrap_or_else(|| json!({})),
    )
    .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_relationship_subject_integrity"))?;
    let new_channels: yichen_xingshi_runtime::ChannelIdentities = serde_json::from_value(
        new_object
            .remove("channel_identities")
            .unwrap_or_else(|| json!({})),
    )
    .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_relationship_subject_integrity"))?;
    if old_values != new_values || old_channels.len() != new_channels.len() {
        return Ok(false);
    }
    for (key, incoming) in new_channels {
        let Some(current) = old_channels.get_mut(&key) else {
            return Ok(false);
        };
        if current.account_ids != incoming.account_ids || current.attributes != incoming.attributes
        {
            return Ok(false);
        }
        current.nicknames.extend(incoming.nicknames);
        current.nicknames.sort();
        current.nicknames.dedup();
    }
    if !old_channels.is_empty() {
        existing["current_values"]["channel_identities"] = json!(old_channels);
    }
    Ok(true)
}

enum FormalTargetSnapshotFailure {
    Runtime(yichen_xingshi_runtime::XingshiFormalError),
    Host(FormalExecutionFailure),
}

impl From<yichen_xingshi_runtime::XingshiFormalError> for FormalTargetSnapshotFailure {
    fn from(error: yichen_xingshi_runtime::XingshiFormalError) -> Self {
        Self::Runtime(error)
    }
}

fn formal_relationship_account_sources(
    source: &FormalSourceBindingReceipt,
) -> Result<
    Vec<(
        &yichen_xingshi_runtime::FormalMemoryZones,
        yichen_xingshi_runtime::FormalRelationshipAccountFreezeRequest,
    )>,
    FormalExecutionFailure,
> {
    let FormalSourceBindingReceipt::FormalMemoryBundle { bundle, .. } = source else {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_relationship_source_invalid",
        ));
    };
    let mut accounts = Vec::new();
    for member in &bundle.organizer_input_manifest.members {
        let zones = &member.organizer_input.zones;
        let Some(actor) = zones.source_identity.actor.as_object() else {
            continue;
        };
        if actor.get("kind").and_then(Value::as_str) != Some("human") {
            continue;
        }
        let Some(channel_account_id) = actor
            .get("channel_account_id")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
        else {
            continue;
        };
        let account_key = yichen_xingshi_runtime::runtime_identity_account_key(
            &zones.path.ingress_domain,
            &zones.path.stable_endpoint,
            channel_account_id,
        )
        .map_err(|_| {
            FormalExecutionFailure::failed("xingshi.formal_relationship_subject_invalid")
        })?;
        let names = actor
            .get("display_name_snapshot")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(|value| vec![value.to_owned()])
            .unwrap_or_default();
        accounts.push((
            zones,
            yichen_xingshi_runtime::FormalRelationshipAccountFreezeRequest {
                account_key,
                account_value: channel_account_id.to_owned(),
                observed_names: names,
                max_name_candidates: 32,
            },
        ));
    }
    Ok(accounts)
}

fn frozen_relationship_subject_from_source_actor(
    zones: &yichen_xingshi_runtime::FormalMemoryZones,
    account: &yichen_xingshi_runtime::FormalRelationshipAccountFreezeRequest,
    matches: &yichen_xingshi_runtime::RelationshipCandidateMatches,
) -> Result<(String, Value), FormalExecutionFailure> {
    let actor = zones.source_identity.actor.as_object().ok_or_else(|| {
        FormalExecutionFailure::failed("xingshi.formal_relationship_subject_invalid")
    })?;
    let account_key = &account.account_key;
    let channel_account_id = &account.account_value;
    let mut names = account.observed_names.clone();
    let current = matches
        .exact_account_record_id
        .as_ref()
        .map(|record_id| {
            matches
                .records
                .iter()
                .find(|record| &record.record_id == record_id)
                .ok_or_else(|| {
                    FormalExecutionFailure::failed("xingshi.formal_relationship_subject_integrity")
                })
        })
        .transpose()?;
    if let Some(record) = current {
        names.extend(record.objective_identity_attributes.values().cloned());
    }
    names.sort();
    names.dedup();
    let identity = current
        .map(|record| format!("person:{}", record.person_id))
        .unwrap_or_else(|| format!("candidate:{account_key}"));
    let current_channel_identity_index = current
        .map(|record| record.channel_identity_index.clone())
        .unwrap_or_default();
    let mut channel_identity_index = current_channel_identity_index.clone();
    channel_identity_index.insert(account_key.clone(), channel_account_id.to_owned());
    let current_values = current
        .map(|record| {
            let mut value = json!({
                "objective_identity_attributes": record.objective_identity_attributes,
                "channel_identities": record.channel_identities,
                "objective_relationships": record.objective_relationships,
                "subjective_relationships": record.subjective_relationships,
                "subjective_affinity": record.subjective_affinity,
                "knowledge_and_experiences": record.knowledge_and_experiences,
                "long_term_summary": record.long_term_summary,
                "person_relationships": record.person_relationships,
                "occurred_week": record.occurred_week,
            });
            if let Some(notes) = record.temporary_notes.as_ref() {
                value["temporary_notes"] = json!(notes);
            }
            value
        })
        .unwrap_or_else(|| {
            let details = yichen_xingshi_runtime::ChannelIdentityDetails {
                account_ids: vec![yichen_xingshi_runtime::ChannelAccountIdentity {
                    account_id: channel_account_id.to_owned(),
                    account_key: account_key.clone(),
                    ingress_domain: Some(zones.path.ingress_domain.clone()),
                    stable_endpoint: Some(zones.path.stable_endpoint.clone()),
                }],
                nicknames: actor
                    .get("display_name_snapshot")
                    .and_then(Value::as_str)
                    .filter(|name| !name.trim().is_empty())
                    .map(|name| vec![name.to_owned()])
                    .unwrap_or_default(),
                attributes: BTreeMap::new(),
            };
            let group = yichen_xingshi_runtime::channel_identity_group_key(
                &zones.path.ingress_domain,
                &zones.path.stable_endpoint,
            );
            json!({"channel_identities": BTreeMap::from([(group, details)])})
        });
    let candidate_id = format!("candidate_{account_key}");
    let candidate = json!({
        "sort_key": identity,
        "candidate_id": candidate_id,
        "person_id": current.map(|record| record.person_id.clone()),
        "revision": current.map(|record| record.revision),
        "channel_identity_index": channel_identity_index,
        "current_channel_identity_index": current_channel_identity_index,
        "names": names,
        "current_values": current_values,
    });
    Ok((identity, candidate))
}

fn formal_table_datasets(
    task_kind: FormalTaskKind,
) -> Option<&'static [(&'static str, &'static str)]> {
    match task_kind {
        FormalTaskKind::DailyEvent => Some(&[("events", "daily_events")]),
        FormalTaskKind::DailyCognitionAndTemporaryKnowledge => {
            Some(&[("temporary_knowledge", "temporary_knowledge")])
        }
        FormalTaskKind::DailyRelationshipAndOrganization => Some(&[
            ("organizations", "social_organizations"),
            (
                "organization_memberships",
                "social_organization_memberships",
            ),
        ]),
        _ => None,
    }
}

fn target_artifact_size(value: &Value) -> Result<u64, FormalExecutionFailure> {
    yichen_xingshi_runtime::formal_target_artifact_json_size(value)
        .map_err(|error| FormalExecutionFailure::failed(error.diagnostic_code()))
}

fn merge_bounded_frozen_relationship_subject(
    subjects: &mut BTreeMap<String, Value>,
    artifact_bytes: &mut u64,
    identity: String,
    candidate: Value,
) -> Result<(), FormalExecutionFailure> {
    let old_bytes = subjects.get(&identity).map(target_artifact_size).transpose()?;
    let new_entry = old_bytes.is_none();
    merge_frozen_relationship_subject(subjects, identity.clone(), candidate)?;
    let new_bytes = target_artifact_size(subjects.get(&identity).ok_or_else(|| {
        FormalExecutionFailure::failed("xingshi.formal_relationship_subject_integrity")
    })?)?;
    *artifact_bytes = artifact_bytes.checked_sub(old_bytes.unwrap_or(0))
        .and_then(|bytes| bytes.checked_add(new_bytes))
        .and_then(|bytes| bytes.checked_add(u64::from(new_entry && subjects.len() > 1)))
        .filter(|bytes| *bytes <= yichen_xingshi_runtime::FORMAL_TARGET_ARTIFACT_MAX_BYTES)
        .ok_or_else(|| FormalExecutionFailure::failed("xingshi.formal.target_artifact_bytes_exceeded"))?;
    Ok(())
}

fn freeze_formal_target_materials(
    run: &FormalRunRecord,
    source: &FormalSourceBindingReceipt,
    store: &PostgresXingshiFormalStore,
) -> Result<(Option<Value>, Option<Value>), FormalExecutionFailure> {
    if formal_table_datasets(run.task_kind).is_none() {
        return Ok((None, None));
    }
    let accounts = if run.task_kind == FormalTaskKind::DailyRelationshipAndOrganization {
        formal_relationship_account_sources(source)?
    } else {
        Vec::new()
    };
    let requests = accounts.iter().map(|(_, request)| request.clone()).collect::<Vec<_>>();
    let mut subjects = BTreeMap::new();
    let mut relationship_bytes = target_artifact_size(&json!({"subjects": []}))?;
    let tables = store.freeze_formal_task_targets(
        &run.workspace_id, run.task_kind, &requests,
        |entry| -> Result<(), FormalTargetSnapshotFailure> {
            let subject = match entry {
                yichen_xingshi_runtime::FormalRelationshipSnapshotEntry::CurrentRecord(record) => {
                    frozen_relationship_subject_from_record(&record)
                }
                yichen_xingshi_runtime::FormalRelationshipSnapshotEntry::ExternalAccount { request_index, matches } => {
                    let (zones, account) = accounts.get(request_index).ok_or_else(|| {
                        FormalTargetSnapshotFailure::Host(FormalExecutionFailure::failed(
                            "xingshi.formal_relationship_subject_integrity",
                        ))
                    })?;
                    frozen_relationship_subject_from_source_actor(zones, account, &matches)
                }
            }.map_err(FormalTargetSnapshotFailure::Host)?;
            merge_bounded_frozen_relationship_subject(
                &mut subjects, &mut relationship_bytes, subject.0, subject.1,
            ).map_err(FormalTargetSnapshotFailure::Host)
        },
    ).map_err(|failure| match failure {
        FormalTargetSnapshotFailure::Host(failure) => failure,
        FormalTargetSnapshotFailure::Runtime(error) => {
            FormalExecutionFailure::failed(error.diagnostic_code())
        }
    })?;
    let relationships = (run.task_kind == FormalTaskKind::DailyRelationshipAndOrganization)
        .then(|| json!({"subjects": subjects.into_values().collect::<Vec<_>>() }));
    if let Some(value) = relationships.as_ref() {
        if target_artifact_size(value)? != relationship_bytes {
            return Err(FormalExecutionFailure::failed("xingshi.formal_relationship_subject_integrity"));
        }
    }
    Ok((tables, relationships))
}

fn validate_formal_target_retry_tickets(
    checkpoint: &FormalRunCheckpoint,
    checkpoint_key: &str,
    request: &SidecarFormalSubmitRequest,
) -> Result<String, FormalExecutionFailure> {
    let request_binding_sha256 = formal_submit_recovery_binding_sha256(request)?;
    let journal_sha256 = canonical_value_sha256(
        &serde_json::to_value(&request.target_journal_binding).map_err(|_| {
            FormalExecutionFailure::failed("xingshi.formal_submit_binding_invalid")
        })?,
    )?;
    for ticket in checkpoint.pending_model_steps.get(checkpoint_key).into_iter().chain(
        checkpoint.model_step_attempt_history.get(checkpoint_key)
            .into_iter().flatten().map(|history| &history.ticket),
    ) {
        // A legacy failure is still bound to its original input. Validate
        // before any retry helper can archive or replace that ticket.
        validate_recovered_model_ticket(
            request, "proposal", &request_binding_sha256, &journal_sha256, ticket,
        )?;
    }
    Ok(request_binding_sha256)
}

fn restore_formal_target_snapshot(
    artifacts: &FormalHostArtifactStore,
    saved: &FormalTargetSnapshotCheckpoint,
    checkpoint_key: &str,
    request: &mut SidecarFormalSubmitRequest,
) -> Result<(), FormalExecutionFailure> {
    if saved.schema_version != 1
        || saved.run_id != request.run_id
        || saved.job_id != request.job_id
        || saved.workspace_id != request.workspace_id
        || saved.step_id != request.step_id
        || saved.step_id != checkpoint_key
        || saved.generation != request.generation
        || saved.source_manifest_sha256 != request.source_manifest_sha256
        || !valid_sha256(&saved.request_binding_sha256)
        || saved.formal_table_rows.is_none()
        || (saved.relationship_subjects.is_some()
            != (request.task_kind == "daily_relationship_and_organization"))
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_checkpoint_integrity_mismatch",
        ));
    }
    request.formal_table_rows = saved.formal_table_rows.as_ref()
        .map(|artifact| artifacts.load_target_json(artifact))
        .transpose().map_err(FormalExecutionFailure::failed)?;
    request.relationship_subjects = saved.relationship_subjects.as_ref()
        .map(|artifact| artifacts.load_target_json(artifact))
        .transpose().map_err(FormalExecutionFailure::failed)?;
    if formal_submit_recovery_binding_sha256(request)? != saved.request_binding_sha256 {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_checkpoint_integrity_mismatch",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn prepare_formal_target_snapshot<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &JobExecutionContext,
    run: &FormalRunRecord,
    store: &PostgresXingshiFormalStore,
    source_binding: &FormalSourceBindingReceipt,
    checkpoint_key: &str,
    request: &mut SidecarFormalSubmitRequest,
    checkpoint: &mut FormalRunCheckpoint,
) -> Result<(), FormalExecutionFailure> {
    if formal_table_datasets(run.task_kind).is_none()
        || checkpoint.completed_model_steps.contains_key(checkpoint_key)
        || checkpoint.prepared_model_steps.contains_key(checkpoint_key)
    {
        // Older output checkpoints have no frozen target input. Their existing
        // output and proposal checks remain authoritative; do not query live rows.
        return Ok(());
    }
    if let Some(saved) = checkpoint.frozen_target_snapshots.get(checkpoint_key) {
        restore_formal_target_snapshot(&handler.artifacts, saved, checkpoint_key, request)?;
        validate_formal_target_retry_tickets(checkpoint, checkpoint_key, request)?;
        return Ok(());
    }
    require_execution_lease(context)?;
    let (tables, relationships) = freeze_formal_target_materials(run, source_binding, store)?;
    request.formal_table_rows = tables;
    request.relationship_subjects = relationships;
    let request_binding_sha256 = validate_formal_target_retry_tickets(
        checkpoint, checkpoint_key, request,
    )?;
    let mut save = |value: &Value| -> Result<FormalFrozenTargetArtifact, FormalExecutionFailure> {
        let total_bytes = target_artifact_size(value)?;
        let (artifact_ref, file_sha256) = handler.save_json_fenced(context, value)?;
        Ok(FormalFrozenTargetArtifact { artifact_ref, file_sha256, total_bytes })
    };
    let saved = FormalTargetSnapshotCheckpoint {
        schema_version: 1,
        run_id: request.run_id.clone(),
        job_id: request.job_id.clone(),
        workspace_id: request.workspace_id.clone(),
        step_id: request.step_id.clone(),
        generation: request.generation,
        source_manifest_sha256: request.source_manifest_sha256.clone(),
        request_binding_sha256,
        formal_table_rows: request.formal_table_rows.as_ref().map(&mut save).transpose()?,
        relationship_subjects: request.relationship_subjects.as_ref().map(&mut save).transpose()?,
    };
    checkpoint.frozen_target_snapshots.insert(checkpoint_key.to_owned(), saved);
    // Both immutable artifacts and the fenced step binding precede submission.
    handler.save_checkpoint_fenced(context, checkpoint)
}

#[allow(clippy::too_many_arguments)]
fn formal_submit_request(
    context: &JobExecutionContext,
    run: &FormalRunRecord,
    source: &FormalSourceMaterial,
    step_id: String,
    step_kind: SidecarFormalStepKind,
    output_contract_version: &str,
    source_batch_refs: Vec<String>,
) -> Result<SidecarFormalSubmitRequest, FormalExecutionFailure> {
    let route: FrozenFormalRoute = serde_json::from_value(run.route.clone())
        .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_route_binding_invalid"))?;
    if route.kind.as_deref().is_some_and(|kind| kind != "model")
        || route.channel_id.trim().is_empty()
        || route.model_id.trim().is_empty()
        || route.generation == 0
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_route_binding_invalid",
        ));
    }
    Ok(SidecarFormalSubmitRequest {
        run_id: run.run_id.clone(),
        job_id: run.job_id.clone(),
        step_id,
        attempt: context.step().attempt,
        continuation_source_beichen_run_id: None,
        workspace_id: run.workspace_id.clone(),
        actor_id: context.job().created_by.clone(),
        task_kind: formal_task_name(run.task_kind).to_owned(),
        period_key: run.period_key.clone(),
        timezone_name: run.timezone_name.clone(),
        window_start_unix_ms: run.window_start_unix_ms,
        window_end_exclusive_unix_ms: run.window_end_exclusive_unix_ms,
        generation: run.generation,
        supersedes_run_id: run.supersedes_run_id.clone(),
        supersession_kind: run.supersession_kind,
        source_fingerprint_sha256: source.source_fingerprint_sha256.clone(),
        target_journal_binding: source.target_journal_binding.clone(),
        step_kind,
        graph_hash: run.graph_hash.clone(),
        binding_version: run.binding_version,
        prompt_bundle_hash: run.prompt_bundle_hash.clone(),
        output_contract_version: output_contract_version.to_owned(),
        source_manifest_sha256: source.projection_sha256.clone(),
        p0_policy_id: P0_READING_VIEW_POLICY_ID.to_owned(),
        p0_receipt_sha256: Some(source.p0_receipt_sha256.clone()),
        source_manifest_ref: source.source_manifest_ref.clone(),
        source_batch_refs,
        business_source_bundle: source.business_source_bundle.clone(),
        formal_table_rows: source.formal_table_rows.clone(),
        relationship_subjects: source.relationship_subjects.clone(),
        reflection_task_context: None,
        reflection_evidence_bundle: None,
        channel_id: route.channel_id,
        model_id: route.model_id,
        route_generation: route.generation,
    })
}

fn formal_submit_recovery_binding_sha256(
    request: &SidecarFormalSubmitRequest,
) -> Result<String, FormalExecutionFailure> {
    let mut value = serde_json::to_value(request)
        .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_submit_binding_invalid"))?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| FormalExecutionFailure::failed("xingshi.formal_submit_binding_invalid"))?;
    object.insert("attempt".to_owned(), Value::from(0_u64));
    object.remove("continuation_source_beichen_run_id");
    canonical_value_sha256(&value)
}

fn validate_recovered_model_ticket(
    request: &SidecarFormalSubmitRequest,
    expected_output_kind: &str,
    request_binding_sha256: &str,
    target_journal_binding_sha256: &str,
    ticket: &FormalModelStepTicket,
) -> Result<(), FormalExecutionFailure> {
    let job_ref = &ticket.job_ref;
    if ticket.request_binding_sha256 != request_binding_sha256
        || ticket.expected_output_kind != expected_output_kind
        || job_ref.run_id != request.run_id
        || job_ref.job_id != request.job_id
        || job_ref.step_id != request.step_id
        || job_ref.timezone_name != request.timezone_name
        || job_ref.window_start_unix_ms != request.window_start_unix_ms
        || job_ref.window_end_exclusive_unix_ms != request.window_end_exclusive_unix_ms
        || job_ref.generation != request.generation
        || job_ref.supersedes_run_id != request.supersedes_run_id
        || job_ref.supersession_kind != request.supersession_kind
        || job_ref.source_fingerprint_sha256 != request.source_fingerprint_sha256
        || job_ref.target_journal_binding_sha256 != target_journal_binding_sha256
        || job_ref.beichen_run_id.is_empty()
        || !valid_sha256(&job_ref.input_sha256)
    {
        return Err(FormalExecutionFailure::failed(
            "xingshi.formal_checkpoint_integrity_mismatch",
        ));
    }
    Ok(())
}

fn archive_failed_model_ticket_for_retry(
    checkpoint: &mut FormalRunCheckpoint,
    checkpoint_key: &str,
    attempt: u32,
    now_unix_ms: u64,
) -> bool {
    let Some(ticket) = checkpoint.pending_model_steps.get(checkpoint_key) else {
        return false;
    };
    if ticket.terminal_error_code.is_none() || attempt <= ticket.job_ref.attempt {
        return false;
    }
    let Some(ticket) = checkpoint.pending_model_steps.remove(checkpoint_key) else {
        return false;
    };
    checkpoint
        .model_step_attempt_history
        .entry(checkpoint_key.to_owned())
        .or_default()
        .push(FormalModelStepAttemptHistory {
            terminal_error_code: ticket.terminal_error_code.clone(),
            ticket,
            terminal_state: "failed".to_owned(),
            retryable: false,
            cancel_confirmed: false,
            archived_at_unix_ms: now_unix_ms,
        });
    true
}

fn formal_retry_continuation_source(
    checkpoint: &FormalRunCheckpoint,
    checkpoint_key: &str,
    attempt: u32,
) -> Option<String> {
    checkpoint
        .model_step_attempt_history
        .get(checkpoint_key)?
        .iter()
        .filter(|item| {
            ((item.retryable || (item.terminal_state == "timed_out" && item.cancel_confirmed))
                || (item.terminal_state == "failed"
                    && item
                        .terminal_error_code
                        .as_deref()
                        .is_some_and(is_uncertain_model_invocation_code)))
                && item.ticket.job_ref.attempt < attempt
        })
        .max_by_key(|item| item.ticket.job_ref.attempt)
        .map(|item| item.ticket.job_ref.beichen_run_id.clone())
}

#[allow(clippy::too_many_arguments)]
fn restore_legacy_unconfirmed_timeout_ticket(
    checkpoint: &mut FormalRunCheckpoint,
    checkpoint_key: &str,
    request: &SidecarFormalSubmitRequest,
    expected_output_kind: &str,
    request_binding_sha256: &str,
    target_journal_binding_sha256: &str,
) -> Result<bool, FormalExecutionFailure> {
    if checkpoint.pending_model_steps.contains_key(checkpoint_key) {
        return Ok(false);
    }
    let Some((history_index, ticket)) = checkpoint
        .model_step_attempt_history
        .get(checkpoint_key)
        .and_then(|history| {
            history
                .iter()
                .enumerate()
                .filter(|(_, item)| item.ticket.job_ref.attempt < request.attempt)
                .max_by_key(|(_, item)| item.ticket.job_ref.attempt)
                .filter(|(_, item)| {
                    item.terminal_state == "timed_out"
                        && !item.retryable
                        && !item.cancel_confirmed
                        && item.terminal_error_code.as_deref()
                            == Some("xingshi.formal_sidecar_timeout")
                        && item.ticket.terminal_error_code.is_none()
                })
                .map(|(index, item)| (index, item.ticket.clone()))
        })
    else {
        return Ok(false);
    };

    validate_recovered_model_ticket(
        request,
        expected_output_kind,
        request_binding_sha256,
        target_journal_binding_sha256,
        &ticket,
    )?;
    let remove_empty_history = {
        let history = checkpoint
            .model_step_attempt_history
            .get_mut(checkpoint_key)
            .ok_or_else(|| {
                FormalExecutionFailure::failed("xingshi.formal_checkpoint_integrity_mismatch")
            })?;
        history.remove(history_index);
        history.is_empty()
    };
    if remove_empty_history {
        checkpoint.model_step_attempt_history.remove(checkpoint_key);
    }
    checkpoint
        .pending_model_steps
        .insert(checkpoint_key.to_owned(), ticket);
    Ok(true)
}

fn archive_poll_timeout_ticket(
    checkpoint: &mut FormalRunCheckpoint,
    checkpoint_key: &str,
    cancel_confirmed: bool,
    now_unix_ms: u64,
) -> bool {
    if !cancel_confirmed {
        return false;
    }
    let Some(ticket) = checkpoint.pending_model_steps.remove(checkpoint_key) else {
        return false;
    };
    checkpoint
        .model_step_attempt_history
        .entry(checkpoint_key.to_owned())
        .or_default()
        .push(FormalModelStepAttemptHistory {
            ticket,
            terminal_state: "timed_out".to_owned(),
            terminal_error_code: Some("xingshi.formal_sidecar_timeout".to_owned()),
            retryable: true,
            cancel_confirmed: true,
            archived_at_unix_ms: now_unix_ms,
        });
    true
}

struct FormalModelPollClock {
    observed_at: Instant,
    active_elapsed: Duration,
    queued: bool,
}

impl FormalModelPollClock {
    fn new(now: Instant) -> Self {
        Self {
            observed_at: now,
            active_elapsed: Duration::ZERO,
            queued: false,
        }
    }
}

fn formal_model_poll_remaining(
    clock: &mut FormalModelPollClock,
    timeout: Duration,
    now: Instant,
    beichen_status: Option<&str>,
) -> Option<Duration> {
    let queued = beichen_status == Some("queued");
    let resumed = clock.queued && beichen_status == Some("running");
    // Queue transition boundaries are not timed by this observation. The Agent
    // owns the precise active deadline; unknown status never inherits a pause.
    if !queued && !resumed {
        clock.active_elapsed = clock
            .active_elapsed
            .saturating_add(now.saturating_duration_since(clock.observed_at));
    }
    clock.observed_at = now;
    clock.queued = queued;
    if queued {
        return Some(SIDECAR_POLL_INTERVAL);
    }
    timeout
        .checked_sub(clock.active_elapsed)
        .filter(|remaining| !remaining.is_zero())
}

fn formal_model_poll_progress_total(timeout: Duration) -> u64 {
    let interval_millis = SIDECAR_POLL_INTERVAL.as_millis().max(1);
    u64::try_from(timeout.as_millis().div_ceil(interval_millis)).unwrap_or(u64::MAX)
}

fn run_formal_model_step<R: Runtime>(
    handler: &DesktopFormalJobHandler<R>,
    context: &mut JobExecutionContext,
    checkpoint_key: &str,
    mut request: SidecarFormalSubmitRequest,
    expected_output_kind: &str,
    checkpoint: &mut FormalRunCheckpoint,
) -> Result<FormalModelOutput, FormalExecutionFailure> {
    if let Some(saved) = checkpoint.completed_model_steps.get(checkpoint_key) {
        if saved.output_kind != expected_output_kind {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_checkpoint_integrity_mismatch",
            ));
        }
        let output = handler
            .artifacts
            .load_json(&saved.host_artifact_ref, &saved.host_artifact_file_sha256)
            .map_err(|_| {
                FormalExecutionFailure::failed("xingshi.formal_checkpoint_integrity_mismatch")
            })?;
        return Ok(FormalModelOutput {
            output,
            output_sha256: saved.output_sha256.clone(),
            beichen_run_id: saved.beichen_run_id.clone(),
        });
    }
    if let Some(pending) = checkpoint.prepared_model_steps.get(checkpoint_key).cloned() {
        let saved = pending;
        if saved.output_kind != expected_output_kind {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_checkpoint_integrity_mismatch",
            ));
        }
        let output = handler
            .artifacts
            .load_json(&saved.host_artifact_ref, &saved.host_artifact_file_sha256)
            .map_err(|_| {
                FormalExecutionFailure::failed("xingshi.formal_checkpoint_integrity_mismatch")
            })?;
        return Ok(FormalModelOutput {
            output,
            output_sha256: saved.output_sha256,
            beichen_run_id: saved.beichen_run_id,
        });
    }
    if context.execution_cancelled() {
        return Err(FormalExecutionFailure::stopped());
    }
    let model_wait_timeout = handler
        .app
        .state::<DesktopBeichenState>()
        .xingshi_formal_agent_active_timeout()
        .map_err(FormalExecutionFailure::from_sidecar)?;
    let trace = context.job().trace.clone();
    let target_journal_binding_sha256 = canonical_value_sha256(
        &serde_json::to_value(&request.target_journal_binding)
            .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_submit_binding_invalid"))?,
    )?;
    if checkpoint
        .pending_model_steps
        .get(checkpoint_key)
        .is_some_and(|ticket| ticket.terminal_error_code.is_some())
    {
        // An automatically retried infrastructure failure receives a fresh
        // sidecar ticket while retaining the prior attempt as audit history.
        require_execution_lease(context)?;
        if archive_failed_model_ticket_for_retry(
            checkpoint,
            checkpoint_key,
            request.attempt,
            ipc::unix_time_ms().map_err(FormalExecutionFailure::failed)?,
        ) {
            handler.save_checkpoint_fenced(context, checkpoint)?;
        }
    }
    let request_binding_sha256 = yichen_jobs::effect_checkpoint_binding(context.step())
        .ok_or_else(|| FormalExecutionFailure::failed("xingshi.formal_checkpoint_integrity_mismatch"))?
        .to_owned();
    let restored_legacy_timeout = restore_legacy_unconfirmed_timeout_ticket(
        checkpoint,
        checkpoint_key,
        &request,
        expected_output_kind,
        &request_binding_sha256,
        &target_journal_binding_sha256,
    )?;
    if restored_legacy_timeout {
        require_execution_lease(context)?;
        handler.save_checkpoint_fenced(context, checkpoint)?;
    }
    if !checkpoint.pending_model_steps.contains_key(checkpoint_key) {
        request.continuation_source_beichen_run_id =
            formal_retry_continuation_source(checkpoint, checkpoint_key, request.attempt);
    }
    if let Some(ticket) = checkpoint.pending_model_steps.get(checkpoint_key) {
        // Only unknown or running work is recovered by its original request binding.
        if ticket.terminal_error_code.is_none() && !restored_legacy_timeout {
            validate_recovered_model_ticket(
                &request,
                expected_output_kind,
                &request_binding_sha256,
                &target_journal_binding_sha256,
                ticket,
            )?;
            require_execution_lease(context)?;
        }
    }
    let job_ref = if let Some(ticket) = checkpoint.pending_model_steps.get(checkpoint_key) {
        if let Some(code) = ticket.terminal_error_code.as_ref() {
            return Err(FormalExecutionFailure::sidecar(code.clone(), false, None));
        }
        ticket.job_ref.clone()
    } else {
        require_execution_lease(context)?;
        #[cfg(test)]
        eprintln!("xingshi-e2e: formal-submit-start step={checkpoint_key}");
        let cancellation = context.cancellation_token();
        let job_ref = model_dispatch::submit_and_persist(
            context,
            |before_dispatch| {
                handler.app.state::<DesktopBeichenState>().xingshi_formal_submit(
                    &trace, &request, &cancellation, before_dispatch,
                ).map_err(FormalExecutionFailure::from_sidecar)
            },
            |context, submitted| {
                #[cfg(test)]
                eprintln!(
                    "xingshi-e2e: formal-submit-complete step={checkpoint_key} beichen_run_id={}",
                    submitted.beichen_run_id
                );
                if submitted.run_id != request.run_id
                    || submitted.job_id != request.job_id
                    || submitted.step_id != request.step_id
                    || submitted.attempt != request.attempt
                    || submitted.timezone_name != request.timezone_name
                    || submitted.window_start_unix_ms != request.window_start_unix_ms
                    || submitted.window_end_exclusive_unix_ms != request.window_end_exclusive_unix_ms
                    || submitted.generation != request.generation
                    || submitted.supersedes_run_id != request.supersedes_run_id
                    || submitted.supersession_kind != request.supersession_kind
                    || submitted.source_fingerprint_sha256 != request.source_fingerprint_sha256
                    || submitted.target_journal_binding_sha256 != target_journal_binding_sha256
                    || submitted.beichen_run_id.is_empty()
                    || !valid_sha256(&submitted.input_sha256)
                {
                    return Err(FormalExecutionFailure::failed(
                        "xingshi.formal_submit_binding_mismatch",
                    ));
                }
                let job_ref = SidecarFormalJobRef::from(submitted);
                checkpoint.pending_model_steps.insert(
                    checkpoint_key.to_owned(),
                    FormalModelStepTicket {
                        request_binding_sha256,
                        expected_output_kind: expected_output_kind.to_owned(),
                        job_ref: job_ref.clone(),
                        terminal_error_code: None,
                    },
                );
                handler.save_model_recovery_checkpoint(context, checkpoint)?;
                Ok((job_ref, checkpoint.checkpoint_revision))
            },
        )?;
        #[cfg(test)]
        eprintln!("xingshi-e2e: formal-ticket-checkpointed step={checkpoint_key}");
        job_ref
    };
    let mut model_wait_clock = FormalModelPollClock::new(Instant::now());
    let model_poll_progress_total = formal_model_poll_progress_total(model_wait_timeout);
    let mut poll_index = 0_u64;
    loop {
        if context.execution_cancelled() {
            return Err(FormalExecutionFailure::stopped());
        }
        if context.take_queue_control_requested()
            || matches!(context.job().state, JobState::PauseRequested | JobState::CancelRequested)
        {
            let progress = TaskProgress::new(
                poll_index.min(model_poll_progress_total),
                Some(model_poll_progress_total),
                Some("xingshi.formal.waiting_for_model".to_owned()),
            )
            .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_progress_invalid"))?;
            // Lease renewal and runtime shutdown already have dedicated signals. A
            // queue safe-point is only needed after pause/cancel actually changes.
            match context.safe_point(progress, None) {
                Ok(JobControl::Continue) => {}
                Ok(control @ (JobControl::Paused | JobControl::Cancelled)) => {
                    if control == JobControl::Cancelled {
                        cancel_formal_run_for_job(
                            &handler.app,
                            &context.job().job_id,
                            "xingshi.formal.cancel.user",
                            ipc::unix_time_ms().unwrap_or(context.job().updated_at_unix_ms),
                        )
                        .map_err(FormalExecutionFailure::failed)?;
                    } else {
                        let _ = handler.app.state::<DesktopBeichenState>()
                            .xingshi_formal_cancel(&trace, &job_ref, false, &AtomicBool::new(false));
                    }
                    return Err(FormalExecutionFailure::stopped());
                }
                Err(_) => {
                    return Err(FormalExecutionFailure::failed(
                        "xingshi.formal_job_heartbeat_failed",
                    ));
                }
            }
            handler.update_health(context, &job_ref.run_id);
        }
        #[cfg(test)]
        let poll_started = Instant::now();
        let poll = handler
            .app
            .state::<DesktopBeichenState>()
            .xingshi_formal_poll(
                &trace,
                &job_ref,
                context.cancellation_token().as_ref(),
            )
            .map_err(|failure| {
                #[cfg(test)]
                eprintln!(
                    "xingshi-e2e: formal-poll-error index={poll_index} elapsed_ms={} code={} retryable={}",
                    poll_started.elapsed().as_millis(),
                    failure.code,
                    failure.retryable,
                );
                if context.execution_cancelled() {
                    FormalExecutionFailure::stopped()
                } else {
                    FormalExecutionFailure::from_sidecar(failure)
                }
            })?;
        #[cfg(test)]
        if poll_index < 8 || poll_index % 40 == 0 || poll.state != "pending" {
            eprintln!(
                "xingshi-e2e: formal-poll-result index={poll_index} elapsed_ms={} state={}",
                poll_started.elapsed().as_millis(),
                poll.state,
            );
        }
        match poll.state.as_str() {
            "pending" | "queued" | "running" => {
                #[cfg(test)]
                FORMAL_TEST_PENDING_POLL_OBSERVED.store(true, Ordering::Release);
                let Some(remaining) = formal_model_poll_remaining(
                    &mut model_wait_clock,
                    model_wait_timeout,
                    Instant::now(),
                    poll.beichen_status.as_deref(),
                ) else {
                    break;
                };
                thread::sleep(SIDECAR_POLL_INTERVAL.min(remaining));
            }
            "succeeded" => {
                let output_kind = poll.output_kind.ok_or_else(|| {
                    FormalExecutionFailure::failed("xingshi.formal_poll_output_invalid")
                })?;
                if output_kind != expected_output_kind {
                    return Err(FormalExecutionFailure::failed(
                        "xingshi.formal_output_kind_mismatch",
                    ));
                }
                if poll.output_contract_version.as_deref()
                    != Some(request.output_contract_version.as_str())
                {
                    return Err(FormalExecutionFailure::failed(
                        "xingshi.formal_output_contract_mismatch",
                    ));
                }
                let sidecar_output = poll.output.ok_or_else(|| {
                    FormalExecutionFailure::failed("xingshi.formal_poll_output_invalid")
                })?;
                let sidecar_output_ref = poll.output_ref.ok_or_else(|| {
                    FormalExecutionFailure::failed("xingshi.formal_poll_output_invalid")
                })?;
                let sidecar_output_sha256 = poll.output_sha256.ok_or_else(|| {
                    FormalExecutionFailure::failed("xingshi.formal_poll_output_invalid")
                })?;
                if !valid_sha256(&sidecar_output_sha256)
                    || canonical_value_sha256(&sidecar_output)? != sidecar_output_sha256
                    || sidecar_output_ref.rsplit(':').next() != Some(sidecar_output_sha256.as_str())
                {
                    return Err(FormalExecutionFailure::failed(
                        "xingshi.formal_output_hash_mismatch",
                    ));
                }
                #[cfg(test)]
                if FORMAL_TEST_FAIL_AFTER_SIDECAR_SUCCESS.swap(false, Ordering::AcqRel) {
                    return Err(FormalExecutionFailure::failed(
                        "xingshi.formal_host_checkpoint_interrupted",
                    ));
                }
                let output = sidecar_output;
                let output_sha256 = sidecar_output_sha256;
                let output_ref = format!("xingshi-formal-proposal:{output_sha256}");
                let (host_artifact_ref, host_artifact_file_sha256) =
                    handler.save_json_fenced(context, &output)?;
                checkpoint.prepared_model_steps.insert(
                    checkpoint_key.to_owned(),
                    FormalModelStepCheckpoint {
                        input_sha256: job_ref.input_sha256.clone(),
                        output_kind: output_kind.clone(),
                        output_ref: output_ref.clone(),
                        output_sha256: output_sha256.clone(),
                        beichen_run_id: job_ref.beichen_run_id.clone(),
                        host_artifact_ref,
                        host_artifact_file_sha256,
                    },
                );
                checkpoint.pending_model_steps.remove(checkpoint_key);
                handler.save_checkpoint_fenced(context, checkpoint)?;
                let control = context
                    .safe_point(
                        TaskProgress::new(
                            1,
                            Some(1),
                            Some("xingshi.formal.model_checkpointed".to_owned()),
                        )
                        .map_err(|_| {
                            FormalExecutionFailure::failed("xingshi.formal_progress_invalid")
                        })?,
                        None,
                    )
                    .map_err(|_| {
                        FormalExecutionFailure::failed("xingshi.formal_job_heartbeat_failed")
                    })?;
                #[cfg(test)]
                FORMAL_TEST_MODEL_CHECKPOINT_SAFE_POINT_OBSERVED.store(true, Ordering::Release);
                if control == JobControl::Cancelled {
                    cancel_formal_run_for_job(
                        &handler.app,
                        &context.job().job_id,
                        "xingshi.formal.cancel.user",
                        ipc::unix_time_ms().unwrap_or(context.job().updated_at_unix_ms),
                    )
                    .map_err(FormalExecutionFailure::failed)?;
                    return Err(FormalExecutionFailure::stopped());
                }
                if control == JobControl::Paused {
                    return Err(FormalExecutionFailure::stopped());
                }
                return Ok(FormalModelOutput {
                    output,
                    output_sha256,
                    beichen_run_id: job_ref.beichen_run_id,
                });
            }
            "failed" => {
                let error = poll.error.ok_or_else(|| {
                    FormalExecutionFailure::failed("xingshi.formal_poll_error_missing")
                })?;
                if error.retryable {
                    let ticket = checkpoint
                        .pending_model_steps
                        .remove(checkpoint_key)
                        .ok_or_else(|| {
                            FormalExecutionFailure::failed(
                                "xingshi.formal_checkpoint_integrity_mismatch",
                            )
                        })?;
                    checkpoint
                        .model_step_attempt_history
                        .entry(checkpoint_key.to_owned())
                        .or_default()
                        .push(FormalModelStepAttemptHistory {
                            ticket,
                            terminal_state: "failed".to_owned(),
                            terminal_error_code: Some(error.code.clone()),
                            retryable: true,
                            cancel_confirmed: false,
                            archived_at_unix_ms: ipc::unix_time_ms()
                                .unwrap_or(context.job().updated_at_unix_ms),
                        });
                } else {
                    let ticket = checkpoint
                        .pending_model_steps
                        .get_mut(checkpoint_key)
                        .ok_or_else(|| {
                            FormalExecutionFailure::failed(
                                "xingshi.formal_checkpoint_integrity_mismatch",
                            )
                        })?;
                    ticket.terminal_error_code = Some(error.code.clone());
                }
                handler.save_checkpoint_fenced(context, checkpoint)?;
                return Err(FormalExecutionFailure::sidecar(
                    error.code,
                    error.retryable,
                    error.retry_after_ms,
                ));
            }
            "cancelled" => {
                let ticket = checkpoint
                    .pending_model_steps
                    .remove(checkpoint_key)
                    .ok_or_else(|| {
                        FormalExecutionFailure::failed(
                            "xingshi.formal_checkpoint_integrity_mismatch",
                        )
                    })?;
                checkpoint
                    .model_step_attempt_history
                    .entry(checkpoint_key.to_owned())
                    .or_default()
                    .push(FormalModelStepAttemptHistory {
                        ticket,
                        terminal_state: "cancelled".to_owned(),
                        terminal_error_code: Some("xingshi.formal_sidecar_cancelled".to_owned()),
                        retryable: false,
                        cancel_confirmed: true,
                        archived_at_unix_ms: ipc::unix_time_ms()
                            .unwrap_or(context.job().updated_at_unix_ms),
                    });
                handler.save_checkpoint_fenced(context, checkpoint)?;
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_sidecar_cancelled",
                ));
            }
            _ => {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_poll_state_invalid",
                ));
            }
        }
        poll_index = poll_index.saturating_add(1);
    }
    let cancellation = AtomicBool::new(false);
    let cancel_confirmed = handler
        .app
        .state::<DesktopBeichenState>()
        .xingshi_formal_cancel(&trace, &job_ref, true, &cancellation)
        .is_ok_and(|receipt| receipt.state == "cancelled");
    archive_poll_timeout_ticket(
        checkpoint,
        checkpoint_key,
        cancel_confirmed,
        ipc::unix_time_ms().unwrap_or(context.job().updated_at_unix_ms),
    );
    handler.save_checkpoint_fenced(context, checkpoint)?;
    Err(FormalExecutionFailure::sidecar(
        "xingshi.formal_sidecar_timeout".to_owned(),
        true,
        Some(1_000),
    ))
}

#[derive(Clone)]
struct FormalHostArtifactStore {
    root: PathBuf,
    checkpoint_writes: Arc<Mutex<()>>,
    host_invocation_writes: Arc<Mutex<()>>,
}

impl FormalHostArtifactStore {
    fn new(root: PathBuf) -> Result<Self, &'static str> {
        if !root.is_absolute() {
            return Err("xingshi.formal_artifact_path_invalid");
        }
        fs::create_dir_all(&root).map_err(|_| "xingshi.formal_artifact_store_unavailable")?;
        Ok(Self {
            root,
            checkpoint_writes: Arc::new(Mutex::new(())),
            host_invocation_writes: Arc::new(Mutex::new(())),
        })
    }

    fn lock_host_invocation(&self) -> Result<std::sync::MutexGuard<'_, ()>, &'static str> {
        self.host_invocation_writes
            .lock()
            .map_err(|_| "xingshi.formal_artifact_store_unavailable")
    }

    fn save_json(&self, value: &Value) -> Result<(String, String), &'static str> {
        let bytes = serde_json::to_vec(value).map_err(|_| "xingshi.formal_artifact_invalid")?;
        let sha256 = sha256_bytes(&bytes);
        let artifact_ref = format!("xingshi-host-artifact:{sha256}");
        let target = self.root.join(format!("{sha256}.json"));
        if target.exists() {
            let current =
                fs::read(&target).map_err(|_| "xingshi.formal_artifact_store_unavailable")?;
            if sha256_bytes(&current) != sha256 {
                return Err("xingshi.formal_artifact_integrity_failed");
            }
            return Ok((artifact_ref, sha256));
        }
        let staging = self.unique_staging_path(&target)?;
        write_synced_new_file(&staging, &bytes)?;
        if fs::rename(&staging, &target).is_err() {
            let _ = fs::remove_file(&staging);
            if target.exists() {
                let current =
                    fs::read(&target).map_err(|_| "xingshi.formal_artifact_store_unavailable")?;
                if sha256_bytes(&current) == sha256 {
                    return Ok((artifact_ref, sha256));
                }
                return Err("xingshi.formal_artifact_integrity_failed");
            }
            return Err("xingshi.formal_artifact_store_unavailable");
        }
        sync_artifact_directory(&self.root)?;
        Ok((artifact_ref, sha256))
    }

    fn load_json(&self, artifact_ref: &str, expected_sha256: &str) -> Result<Value, &'static str> {
        let sha256 = artifact_ref
            .strip_prefix("xingshi-host-artifact:")
            .ok_or("xingshi.formal_artifact_ref_invalid")?;
        if sha256 != expected_sha256 || !valid_sha256(sha256) {
            return Err("xingshi.formal_artifact_integrity_failed");
        }
        let bytes = fs::read(self.root.join(format!("{sha256}.json")))
            .map_err(|_| "xingshi.formal_artifact_store_unavailable")?;
        if sha256_bytes(&bytes) != sha256 {
            return Err("xingshi.formal_artifact_integrity_failed");
        }
        serde_json::from_slice(&bytes).map_err(|_| "xingshi.formal_artifact_invalid")
    }

    fn load_target_json(&self, artifact: &FormalFrozenTargetArtifact) -> Result<Value, &'static str> {
        let sha256 = artifact.artifact_ref.strip_prefix("xingshi-host-artifact:")
            .ok_or("xingshi.formal_artifact_ref_invalid")?;
        if sha256 != artifact.file_sha256 || !valid_sha256(sha256)
            || artifact.total_bytes == 0
            || artifact.total_bytes > yichen_xingshi_runtime::FORMAL_TARGET_ARTIFACT_MAX_BYTES
        {
            return Err("xingshi.formal_artifact_integrity_failed");
        }
        let file = File::open(self.root.join(format!("{sha256}.json")))
            .map_err(|_| "xingshi.formal_artifact_store_unavailable")?;
        let mut bytes = Vec::new();
        file.take(artifact.total_bytes + 1).read_to_end(&mut bytes)
            .map_err(|_| "xingshi.formal_artifact_store_unavailable")?;
        if bytes.len() as u64 != artifact.total_bytes || sha256_bytes(&bytes) != sha256 {
            return Err("xingshi.formal_artifact_integrity_failed");
        }
        serde_json::from_slice(&bytes).map_err(|_| "xingshi.formal_artifact_invalid")
    }

    fn save_host_invocation(
        &self,
        invocation_key: &str,
        invocation: &StoredFormalHostInvocation,
    ) -> Result<(), &'static str> {
        if !valid_sha256(invocation_key)
            || invocation.schema_version != 1
            || !valid_sha256(&invocation.request_sha256)
            || invocation.result.task_group_id != XINGSHI_FORMAL_TASK_GROUP_ID
            || invocation.result.run_id.is_empty()
            || invocation.result.job_id.is_empty()
            || invocation.result.duplicate
        {
            return Err("xingshi.formal.invalid_request");
        }
        let target = self
            .root
            .join(format!("host-invocation-{invocation_key}.json"));
        if target.exists() {
            let existing = self
                .load_host_invocation(invocation_key)?
                .ok_or("xingshi.formal_artifact_integrity_failed")?;
            if existing.request_sha256 != invocation.request_sha256 {
                return Err("xingshi.formal_host_invocation_reuse_conflict");
            }
            return if existing == *invocation {
                Ok(())
            } else {
                Err("xingshi.formal_artifact_integrity_failed")
            };
        }
        let bytes =
            serde_json::to_vec(invocation).map_err(|_| "xingshi.formal_artifact_invalid")?;
        let staging = self.unique_staging_path(&target)?;
        write_synced_new_file(&staging, &bytes)?;
        if fs::rename(&staging, &target).is_err() {
            let _ = fs::remove_file(&staging);
            let existing = self
                .load_host_invocation(invocation_key)?
                .ok_or("xingshi.formal_artifact_store_unavailable")?;
            if existing.request_sha256 != invocation.request_sha256 {
                return Err("xingshi.formal_host_invocation_reuse_conflict");
            }
            return if existing == *invocation {
                Ok(())
            } else {
                Err("xingshi.formal_artifact_integrity_failed")
            };
        }
        sync_artifact_directory(&self.root)
    }

    fn load_host_invocation(
        &self,
        invocation_key: &str,
    ) -> Result<Option<StoredFormalHostInvocation>, &'static str> {
        if !valid_sha256(invocation_key) {
            return Err("xingshi.formal.invalid_request");
        }
        let path = self
            .root
            .join(format!("host-invocation-{invocation_key}.json"));
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(path).map_err(|_| "xingshi.formal_artifact_store_unavailable")?;
        let stored: StoredFormalHostInvocation = serde_json::from_slice(&bytes)
            .map_err(|_| "xingshi.formal_artifact_integrity_failed")?;
        if stored.schema_version != 1
            || !valid_sha256(&stored.request_sha256)
            || stored.result.task_group_id != XINGSHI_FORMAL_TASK_GROUP_ID
            || stored.result.run_id.is_empty()
            || stored.result.job_id.is_empty()
            || stored.result.duplicate
        {
            return Err("xingshi.formal_artifact_integrity_failed");
        }
        Ok(Some(stored))
    }

    fn save_checkpoint(&self, checkpoint: &mut FormalRunCheckpoint) -> Result<(), &'static str> {
        let _write = self
            .checkpoint_writes
            .lock()
            .map_err(|_| "xingshi.formal_checkpoint_unavailable")?;
        let target = self.checkpoint_path(&checkpoint.run_id)?;
        let backup = self.checkpoint_backup_path(&checkpoint.run_id)?;
        let current_revision = fs::read(&target)
            .ok()
            .and_then(|bytes| decode_checkpoint(&bytes, &checkpoint.run_id).ok())
            .or_else(|| {
                fs::read(&backup)
                    .ok()
                    .and_then(|bytes| decode_checkpoint(&bytes, &checkpoint.run_id).ok())
            })
            .map_or(0, |current| current.checkpoint_revision);
        if current_revision != checkpoint.checkpoint_revision {
            return Err("xingshi.formal_checkpoint_revision_conflict");
        }
        let mut next = checkpoint.clone();
        next.checkpoint_revision = next
            .checkpoint_revision
            .checked_add(1)
            .ok_or("xingshi.formal_checkpoint_revision_conflict")?;
        let checkpoint_bytes =
            serde_json::to_vec(&next).map_err(|_| "xingshi.formal_checkpoint_invalid")?;
        let stored = StoredFormalRunCheckpoint {
            schema_version: 1,
            checkpoint_sha256: sha256_bytes(&checkpoint_bytes),
            checkpoint: next.clone(),
        };
        let bytes = serde_json::to_vec(&stored).map_err(|_| "xingshi.formal_checkpoint_invalid")?;
        let staging = self.unique_staging_path(&target)?;
        write_synced_new_file(&staging, &bytes)?;
        if target.exists() {
            let target_is_valid = fs::read(&target)
                .ok()
                .and_then(|value| decode_checkpoint(&value, &checkpoint.run_id).ok())
                .is_some();
            if target_is_valid {
                if backup.exists() {
                    fs::remove_file(&backup)
                        .map_err(|_| "xingshi.formal_artifact_store_unavailable")?;
                }
                fs::rename(&target, &backup)
                    .map_err(|_| "xingshi.formal_artifact_store_unavailable")?;
                sync_artifact_directory(&self.root)?;
            } else {
                fs::remove_file(&target)
                    .map_err(|_| "xingshi.formal_artifact_store_unavailable")?;
            }
        }
        if fs::rename(&staging, &target).is_err() {
            let _ = fs::remove_file(&staging);
            return Err("xingshi.formal_artifact_store_unavailable");
        }
        sync_artifact_directory(&self.root)?;
        *checkpoint = next;
        Ok(())
    }

    fn load_checkpoint(&self, run_id: &str) -> Result<FormalRunCheckpoint, &'static str> {
        self.read_checkpoint(run_id, true)
    }

    fn read_checkpoint(
        &self, run_id: &str, repair_target: bool,
    ) -> Result<FormalRunCheckpoint, &'static str> {
        let target = self.checkpoint_path(run_id)?;
        let backup = self.checkpoint_backup_path(run_id)?;
        let target_existed = target.exists();
        if let Ok(bytes) = fs::read(&target) {
            if let Ok(checkpoint) = decode_checkpoint(&bytes, run_id) {
                return Ok(checkpoint);
            }
        }
        if let Ok(bytes) = fs::read(&backup) {
            let checkpoint = decode_checkpoint(&bytes, run_id)?;
            if repair_target {
                self.restore_checkpoint_target(&target, &bytes)?;
            }
            return Ok(checkpoint);
        }
        Err(if target_existed {
            "xingshi.formal_checkpoint_invalid"
        } else {
            "xingshi.formal_checkpoint_unavailable"
        })
    }

    /// Inspect an existing checkpoint without creating or repairing either copy.
    fn inspect_checkpoint_read_only(
        &self,
        run_id: &str,
    ) -> Result<FormalRunCheckpoint, &'static str> {
        let target = self.checkpoint_path(run_id)?;
        let backup = self.checkpoint_backup_path(run_id)?;
        let target_bytes = read_diagnostic_checkpoint_bytes(&target)?;
        if let Some(bytes) = target_bytes.as_deref()
            && let Ok(checkpoint) = decode_checkpoint(bytes, run_id)
        {
            return Ok(checkpoint);
        }
        if let Some(bytes) = read_diagnostic_checkpoint_bytes(&backup)? {
            return decode_checkpoint(&bytes, run_id);
        }
        Err(if target_bytes.is_some() {
            "xingshi.formal_checkpoint_invalid"
        } else {
            "xingshi.formal_checkpoint_unavailable"
        })
    }

    fn load_or_new_checkpoint(&self, run_id: &str) -> Result<FormalRunCheckpoint, &'static str> {
        let target = self.checkpoint_path(run_id)?;
        let backup = self.checkpoint_backup_path(run_id)?;
        if !target.exists() && !backup.exists() {
            return Ok(FormalRunCheckpoint {
                run_id: run_id.to_owned(),
                ..FormalRunCheckpoint::default()
            });
        }
        self.load_checkpoint(run_id)
    }

    fn checkpoint_path(&self, run_id: &str) -> Result<PathBuf, &'static str> {
        if run_id.is_empty()
            || run_id.len() > 160
            || !run_id.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':')
            })
        {
            return Err("xingshi.formal_checkpoint_invalid");
        }
        Ok(self.root.join(format!("checkpoint-{run_id}.json")))
    }

    fn checkpoint_backup_path(&self, run_id: &str) -> Result<PathBuf, &'static str> {
        Ok(self.checkpoint_path(run_id)?.with_extension("backup"))
    }

    fn unique_staging_path(&self, target: &std::path::Path) -> Result<PathBuf, &'static str> {
        let file_name = target
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or("xingshi.formal_artifact_path_invalid")?;
        let sequence = ARTIFACT_STAGING_SEQUENCE.fetch_add(1, Ordering::AcqRel);
        Ok(self.root.join(format!(
            ".{file_name}.{}.{}.staging",
            std::process::id(),
            sequence
        )))
    }

    fn restore_checkpoint_target(
        &self,
        target: &std::path::Path,
        backup_bytes: &[u8],
    ) -> Result<(), &'static str> {
        let staging = self.unique_staging_path(target)?;
        write_synced_new_file(&staging, backup_bytes)?;
        if target.exists() {
            fs::remove_file(target).map_err(|_| "xingshi.formal_artifact_store_unavailable")?;
        }
        if fs::rename(&staging, target).is_err() {
            let _ = fs::remove_file(&staging);
            return Err("xingshi.formal_artifact_store_unavailable");
        }
        sync_artifact_directory(&self.root)
    }
}

fn read_diagnostic_checkpoint_bytes(
    path: &std::path::Path,
) -> Result<Option<Vec<u8>>, &'static str> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("xingshi.formal_checkpoint_unavailable"),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FORMAL_DIAGNOSTIC_CHECKPOINT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "xingshi.formal_checkpoint_unavailable")?;
    if bytes.len() as u64 > MAX_FORMAL_DIAGNOSTIC_CHECKPOINT_BYTES {
        return Err("xingshi.formal_checkpoint_unavailable");
    }
    Ok(Some(bytes))
}

fn write_synced_new_file(path: &std::path::Path, bytes: &[u8]) -> Result<(), &'static str> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| "xingshi.formal_artifact_store_unavailable")?;
    file.write_all(bytes)
        .and_then(|_| file.flush())
        .and_then(|_| file.sync_all())
        .map_err(|_| "xingshi.formal_artifact_store_unavailable")
}

#[cfg(not(windows))]
fn sync_artifact_directory(path: &std::path::Path) -> Result<(), &'static str> {
    std::fs::File::open(path)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| "xingshi.formal_artifact_store_unavailable")
}

#[cfg(windows)]
fn sync_artifact_directory(path: &std::path::Path) -> Result<(), &'static str> {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    if let Ok(directory) = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
    {
        let _ = directory.sync_all();
    }
    Ok(())
}

fn decode_checkpoint(bytes: &[u8], run_id: &str) -> Result<FormalRunCheckpoint, &'static str> {
    let stored: StoredFormalRunCheckpoint =
        serde_json::from_slice(bytes).map_err(|_| "xingshi.formal_checkpoint_invalid")?;
    let checkpoint_bytes =
        serde_json::to_vec(&stored.checkpoint).map_err(|_| "xingshi.formal_checkpoint_invalid")?;
    if stored.schema_version != 1
        || stored.checkpoint.run_id != run_id
        || sha256_bytes(&checkpoint_bytes) != stored.checkpoint_sha256
    {
        return Err("xingshi.formal_checkpoint_invalid");
    }
    Ok(stored.checkpoint)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredFormalRunCheckpoint {
    schema_version: u32,
    checkpoint_sha256: String,
    checkpoint: FormalRunCheckpoint,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormalRunCheckpoint {
    run_id: String,
    #[serde(default)]
    checkpoint_revision: u64,
    source_binding: Option<FormalSourceBindingReceipt>,
    #[serde(default)]
    pending_model_steps: BTreeMap<String, FormalModelStepTicket>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    model_cancellation_observations: BTreeMap<String, FormalModelCancellationObservation>,
    #[serde(default)]
    model_step_attempt_history: BTreeMap<String, Vec<FormalModelStepAttemptHistory>>,
    #[serde(default)]
    prepared_model_steps: BTreeMap<String, FormalModelStepCheckpoint>,
    #[serde(default)]
    completed_model_steps: BTreeMap<String, FormalModelStepCheckpoint>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    frozen_target_snapshots: BTreeMap<String, FormalTargetSnapshotCheckpoint>,
    commit_artifact_ref: Option<String>,
    commit_artifact_file_sha256: Option<String>,
    commit_output_sha256: Option<String>,
    #[serde(default)]
    commit_was_noop: Option<bool>,
    #[serde(default)]
    reflection_target_receipt: Option<XingshiReflectionTargetReceipt>,
    #[serde(default)]
    reflection_task_preview: Option<XingshiReflectionTaskPreviewReceipt>,
    #[serde(default)]
    reflection_task_context: Option<XingshiReflectionTaskContext>,
    #[serde(default)]
    reflection_prepare_receipt: Option<XingshiReflectionPrepareReceipt>,
    #[serde(default)]
    reflection_evidence_bundle: Option<Value>,
    #[serde(default)]
    reflection_task_submit_receipt: Option<Value>,
    #[serde(default)]
    reflection_application_receipt: Option<Value>,
    #[serde(default)]
    reflection_governance_submission: Option<Value>,
    backup_artifact_ref: Option<String>,
    backup_artifact_file_sha256: Option<String>,
    backup_manifest_sha256: Option<String>,
    #[serde(default)]
    notebook_backup_receipt: Option<Value>,
    #[serde(default)]
    notebook_backup_receipt_sha256: Option<String>,
    #[serde(default)]
    notebook_backup_chain_sha256: Option<String>,
    #[serde(default)]
    notebook_backup_segment_count: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormalModelCancellationObservation {
    state: String,
    error_code: Option<String>,
    observed_at_unix_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormalFrozenTargetArtifact {
    artifact_ref: String,
    file_sha256: String,
    total_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormalTargetSnapshotCheckpoint {
    schema_version: u32,
    run_id: String,
    job_id: String,
    workspace_id: String,
    step_id: String,
    generation: u64,
    source_manifest_sha256: String,
    request_binding_sha256: String,
    formal_table_rows: Option<FormalFrozenTargetArtifact>,
    relationship_subjects: Option<FormalFrozenTargetArtifact>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormalModelStepTicket {
    request_binding_sha256: String,
    expected_output_kind: String,
    job_ref: SidecarFormalJobRef,
    #[serde(default)]
    terminal_error_code: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormalModelStepAttemptHistory {
    ticket: FormalModelStepTicket,
    terminal_state: String,
    terminal_error_code: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    retryable: bool,
    cancel_confirmed: bool,
    archived_at_unix_ms: u64,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormalModelStepCheckpoint {
    input_sha256: String,
    output_kind: String,
    output_ref: String,
    output_sha256: String,
    beichen_run_id: String,
    host_artifact_ref: String,
    host_artifact_file_sha256: String,
}

fn formal_failure_diagnostic_ticket(
    checkpoint: &FormalRunCheckpoint,
    run: &FormalRunRecord,
    job: &JobRecord,
) -> Result<SidecarFormalJobRef, &'static str> {
    if checkpoint.run_id != run.run_id
        || job.job_id != run.job_id
        || job.workspace_id != run.workspace_id
    {
        return Err("xingshi.formal_failure_diagnostic_unavailable");
    }
    let mut model_steps = job
        .steps
        .iter()
        .filter(|step| FORMAL_MODEL_OPERATIONS.contains(&step.operation.as_str()));
    let model_step = model_steps
        .next()
        .filter(|_| model_steps.next().is_none())
        .ok_or("xingshi.formal_failure_diagnostic_unavailable")?;
    let mut candidates = checkpoint
        .pending_model_steps
        .get(&model_step.step_id)
        .into_iter()
        .chain(
            checkpoint
                .model_step_attempt_history
                .get(&model_step.step_id)
                .into_iter()
                .flatten()
                .map(|entry| &entry.ticket),
        )
        .collect::<Vec<_>>();
    if candidates.is_empty()
        && checkpoint.pending_model_steps.is_empty()
        && checkpoint.model_cancellation_observations.is_empty()
        && checkpoint.model_step_attempt_history.values().all(Vec::is_empty)
        && checkpoint.prepared_model_steps.is_empty()
        && checkpoint.completed_model_steps.is_empty()
    {
        return Err("xingshi.formal_failure_diagnostic_no_model_ticket");
    }
    candidates.sort_by_key(|ticket| ticket.job_ref.attempt);
    let ticket = candidates
        .pop()
        .ok_or("xingshi.formal_failure_diagnostic_unavailable")?;
    if candidates
        .last()
        .is_some_and(|other| other.job_ref.attempt == ticket.job_ref.attempt)
    {
        return Err("xingshi.formal_failure_diagnostic_unavailable");
    }
    let job_ref = &ticket.job_ref;
    if !formal_model_ticket_matches_scope(job_ref, run, job)
        || job_ref.step_id != model_step.step_id
        || job_ref.attempt != model_step.attempt
    {
        return Err("xingshi.formal_failure_diagnostic_unavailable");
    }
    Ok(job_ref.clone())
}

fn formal_model_ticket_matches_scope(
    job_ref: &SidecarFormalJobRef,
    run: &FormalRunRecord,
    job: &JobRecord,
) -> bool {
    job.workspace_id == run.workspace_id
        && job.job_id == run.job_id
        && job_ref.run_id == run.run_id
        && job_ref.job_id == run.job_id
        && job_ref.attempt > 0
        && job_ref.timezone_name == run.timezone_name
        && job_ref.window_start_unix_ms == run.window_start_unix_ms
        && job_ref.window_end_exclusive_unix_ms == run.window_end_exclusive_unix_ms
        && job_ref.generation == run.generation
        && job_ref.supersedes_run_id == run.supersedes_run_id
        && job_ref.supersession_kind == run.supersession_kind
        && Some(job_ref.source_fingerprint_sha256.as_str())
            == run.source_fingerprint_sha256.as_deref()
        && !job_ref.beichen_run_id.is_empty()
        && valid_sha256(&job_ref.input_sha256)
}

fn sha256_bytes(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

fn canonical_value_sha256(value: &Value) -> Result<String, FormalExecutionFailure> {
    canonical_value_bytes(value).map(|bytes| sha256_bytes(&bytes))
}

fn canonical_value_bytes(value: &Value) -> Result<Vec<u8>, FormalExecutionFailure> {
    let canonical = canonicalize_value(value);
    serde_json::to_vec(&canonical)
        .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_input_invalid"))
}

fn canonicalize_value(value: &Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.iter().map(canonicalize_value).collect()),
        Value::Object(values) => {
            let sorted = values
                .iter()
                .map(|(key, value)| (key.clone(), canonicalize_value(value)))
                .collect::<BTreeMap<_, _>>();
            Value::Object(sorted.into_iter().collect())
        }
        _ => value.clone(),
    }
}

fn sha256_parts(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        let bytes = part.as_bytes();
        digest.update((bytes.len() as u64).to_be_bytes());
        digest.update(bytes);
    }
    format!("{:x}", digest.finalize())
}

fn formal_host_invocation_key(invocation_id: &str, actor_id: &str, workspace_id: &str) -> String {
    sha256_parts(&[
        "xingshi.formal.host-invocation.v1",
        invocation_id,
        actor_id,
        workspace_id,
    ])
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FormalPeriodWindow {
    period_key: String,
    start_unix_ms: u64,
    end_exclusive_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DueOrganizerPeriod {
    task_kind: OrganizerTaskKind,
    period_key: String,
    cutoff_end_unix_ms: u64,
    due_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FormalBusinessSourceCoverage {
    source_period_keys: Vec<String>,
    source_weekly_period_keys: Vec<String>,
    source_monthly_period_keys: Vec<String>,
    coverage_sha256: String,
}

fn expected_business_source_coverage(
    settings_created_at_unix_ms: u64,
    timezone_name: &str,
    task_kind: FormalTaskKind,
    period_key: &str,
    window: &FormalPeriodWindow,
) -> Result<FormalBusinessSourceCoverage, &'static str> {
    let coverage_version = if task_kind == FormalTaskKind::YearlyJournal {
        if yearly_journal_period_basis(period_key, timezone_name,
            window.start_unix_ms, window.end_exclusive_unix_ms)
            .map_err(|_| "xingshi.formal_business_source_invalid")? == YearlyJournalPeriodBasis::TargetYear
        { 2 } else { 1 }
    } else {
        1
    };
    if !matches!(
        task_kind,
        FormalTaskKind::MonthlyJournal | FormalTaskKind::YearlyJournal
    ) || window.period_key != period_key
        || (task_kind != FormalTaskKind::YearlyJournal && period_window(task_kind, period_key, timezone_name)? != *window)
    {
        return Err("xingshi.formal_business_source_invalid");
    }
    let timezone = parse_iana_timezone(timezone_name)?;
    let target_start = utc_ms_to_local(window.start_unix_ms, timezone)?.date_naive();
    let days_until_sunday = i64::from((6 + 7 - target_start.weekday().num_days_from_monday()) % 7);
    let mut sunday = target_start + ChronoDuration::days(days_until_sunday);
    let mut weekly = Vec::new();
    loop {
        let covered_end_unix_ms = local_date_time_ms(sunday, 0, timezone)?;
        if covered_end_unix_ms >= window.end_exclusive_unix_ms {
            break;
        }
        let end_exclusive_unix_ms =
            local_date_time_ms(sunday + ChronoDuration::days(1), 0, timezone)?;
        if end_exclusive_unix_ms > settings_created_at_unix_ms {
            let monday = sunday - ChronoDuration::days(6);
            let iso = monday.iso_week();
            weekly.push(format!("{:04}-W{:02}", iso.year(), iso.week()));
        }
        sunday += ChronoDuration::days(7);
    }

    let mut monthly = Vec::new();
    let mut month_cursor = NaiveDate::from_ymd_opt(target_start.year(), target_start.month(), 1)
        .ok_or("xingshi.formal_clock_invalid")?;
    loop {
        let start_unix_ms = local_date_time_ms(month_cursor, 0, timezone)?;
        if start_unix_ms >= window.end_exclusive_unix_ms {
            break;
        }
        let next_month = next_month_start(month_cursor)?;
        if start_unix_ms >= window.start_unix_ms
            && local_date_time_ms(next_month, 0, timezone)? > settings_created_at_unix_ms
        {
            monthly.push(format!(
                "{:04}-{:02}",
                month_cursor.year(),
                month_cursor.month()
            ));
        }
        month_cursor = next_month;
    }
    let (source_period_keys, source_weekly_period_keys, source_monthly_period_keys) =
        match task_kind {
            FormalTaskKind::MonthlyJournal => (weekly, Vec::new(), Vec::new()),
            FormalTaskKind::YearlyJournal => (Vec::new(), Vec::new(), monthly),
            FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization
            | FormalTaskKind::WeeklyJournal
            | FormalTaskKind::MonthlyBackup => {
                return Err("xingshi.formal_business_source_coverage_invalid");
            }
        };
    let coverage_sha256 = host_business_source_coverage_sha256_for_version(
        coverage_version,
        task_kind,
        period_key,
        &source_period_keys,
        &source_weekly_period_keys,
        &source_monthly_period_keys,
    )
    .map_err(|_| "xingshi.formal_business_source_coverage_invalid")?;
    Ok(FormalBusinessSourceCoverage {
        source_period_keys,
        source_weekly_period_keys,
        source_monthly_period_keys,
        coverage_sha256,
    })
}

fn parse_iana_timezone(name: &str) -> Result<Tz, &'static str> {
    name.parse::<Tz>()
        .map_err(|_| "xingshi.formal_timezone_unsupported")
}

fn local_date_time_ms(date: NaiveDate, hour: u32, timezone: Tz) -> Result<u64, &'static str> {
    local_date_time_hm_ms(date, hour, 0, timezone)
}

fn local_date_time_hm_ms(
    date: NaiveDate,
    hour: u32,
    minute: u32,
    timezone: Tz,
) -> Result<u64, &'static str> {
    let local = date
        .and_hms_opt(hour, minute, 0)
        .ok_or("xingshi.formal_clock_invalid")?;
    let instant = resolve_local_datetime(timezone, local)?
        .with_timezone(&Utc)
        .timestamp_millis();
    u64::try_from(instant).map_err(|_| "xingshi.formal_clock_invalid")
}

fn resolve_local_datetime(
    timezone: Tz,
    local: chrono::NaiveDateTime,
) -> Result<chrono::DateTime<Tz>, &'static str> {
    match timezone.from_local_datetime(&local) {
        LocalResult::Single(value) => Ok(value),
        LocalResult::Ambiguous(first, second) => {
            if first.timestamp_millis() <= second.timestamp_millis() {
                Ok(first)
            } else {
                Ok(second)
            }
        }
        LocalResult::None => {
            // ZoneInfo's default fold uses the offset in force immediately before a
            // forward gap. Reconstruct that instant instead of freezing one offset
            // for the whole scheduling period.
            let prior_offset = (1_i64..=48 * 60)
                .find_map(|minutes| {
                    let probe = local - ChronoDuration::minutes(minutes);
                    match timezone.from_local_datetime(&probe) {
                        LocalResult::Single(value) => Some(value.offset().fix()),
                        LocalResult::Ambiguous(first, second) => {
                            let value = if first.timestamp_millis() <= second.timestamp_millis() {
                                first
                            } else {
                                second
                            };
                            Some(value.offset().fix())
                        }
                        LocalResult::None => None,
                    }
                })
                .ok_or("xingshi.formal_clock_invalid")?;
            let utc = local - ChronoDuration::seconds(i64::from(prior_offset.local_minus_utc()));
            Ok(Utc.from_utc_datetime(&utc).with_timezone(&timezone))
        }
    }
}

fn period_window(
    task_kind: FormalTaskKind,
    period_key: &str,
    timezone_name: &str,
) -> Result<FormalPeriodWindow, &'static str> {
    let timezone = parse_iana_timezone(timezone_name)?;
    let (start, end) = match task_kind {
        FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization => {
            let start = NaiveDate::parse_from_str(period_key, "%Y-%m-%d")
                .map_err(|_| "xingshi.formal_period_invalid")?;
            if start.format("%Y-%m-%d").to_string() != period_key {
                return Err("xingshi.formal_period_invalid");
            }
            (start, start + ChronoDuration::days(1))
        }
        FormalTaskKind::WeeklyJournal => {
            let (year, week) = parse_week_key(period_key)?;
            let start = NaiveDate::from_isoywd_opt(year, week, Weekday::Mon)
                .ok_or("xingshi.formal_period_invalid")?;
            (start, start + ChronoDuration::days(7))
        }
        FormalTaskKind::MonthlyJournal | FormalTaskKind::MonthlyBackup => {
            let (year, month) = parse_month_key(period_key)?;
            let start =
                NaiveDate::from_ymd_opt(year, month, 1).ok_or("xingshi.formal_period_invalid")?;
            let (next_year, next_month) = if month == 12 {
                (year + 1, 1)
            } else {
                (year, month + 1)
            };
            let end = NaiveDate::from_ymd_opt(next_year, next_month, 1)
                .ok_or("xingshi.formal_period_invalid")?;
            (start, end)
        }
        FormalTaskKind::YearlyJournal => {
            let (start_unix_ms, end_exclusive_unix_ms) = yearly_journal_source_window(
                period_key, timezone_name, YearlyJournalPeriodBasis::TargetYear)
                .map_err(|_| "xingshi.formal_period_invalid")?;
            return Ok(FormalPeriodWindow { period_key: period_key.to_owned(), start_unix_ms, end_exclusive_unix_ms });
        }
    };
    Ok(FormalPeriodWindow {
        period_key: period_key.to_owned(),
        start_unix_ms: local_date_time_ms(start, 0, timezone)?,
        end_exclusive_unix_ms: local_date_time_ms(end, 0, timezone)?,
    })
}

#[cfg(test)]
fn organizer_due_periods_since(
    created_at_unix_ms: u64,
    now_unix_ms: u64,
    timezone_name: &str,
) -> Result<Vec<DueOrganizerPeriod>, &'static str> {
    organizer_due_periods_for_origins(created_at_unix_ms, Some(created_at_unix_ms), now_unix_ms, timezone_name)
}

fn organizer_due_periods_for_origins(
    created_at_unix_ms: u64,
    first_memory_at_unix_ms: Option<u64>,
    now_unix_ms: u64,
    timezone_name: &str,
) -> Result<Vec<DueOrganizerPeriod>, &'static str> {
    if created_at_unix_ms == 0 || now_unix_ms < created_at_unix_ms {
        return Err("xingshi.formal_clock_invalid");
    }
    let timezone = parse_iana_timezone(timezone_name)?;
    let created = utc_ms_to_local(created_at_unix_ms, timezone)?;
    let mut due = Vec::new();

    let mut day_start = created.date_naive();
    loop {
        let day_end = day_start + ChronoDuration::days(1);
        let cutoff = local_date_time_ms(day_end, 0, timezone)?;
        let due_at = local_date_time_hm_ms(day_end, 0, 5, timezone)?;
        if due_at > now_unix_ms {
            break;
        }
        let period_key = day_start.format("%Y-%m-%d").to_string();
        for task_kind in [
            OrganizerTaskKind::DailyEvent,
            OrganizerTaskKind::DailyCognitionAndTemporaryKnowledge,
            OrganizerTaskKind::DailyRelationshipAndOrganization,
        ] {
            due.push(DueOrganizerPeriod {
                task_kind,
                period_key: period_key.clone(),
                cutoff_end_unix_ms: cutoff,
                due_at_unix_ms: due_at,
            });
        }
        day_start = day_end;
    }

    if let Some(first_memory_at) = first_memory_at_unix_ms.filter(|first| *first <= now_unix_ms) {
        let first_memory = utc_ms_to_local(first_memory_at, timezone)?;
        let first_date = first_memory.date_naive();
        let days_after_monday = i64::from(first_memory.weekday().num_days_from_monday());
        let mut week_start = first_date - ChronoDuration::days(days_after_monday);
        loop {
            let week_end = week_start + ChronoDuration::days(7);
            let due_at = local_date_time_hm_ms(week_end, 0, 10, timezone)?;
            if due_at > now_unix_ms { break; }
            let iso = week_start.iso_week();
            due.push(DueOrganizerPeriod {
                task_kind: OrganizerTaskKind::Weekly,
                period_key: format!("{:04}-W{:02}", iso.year(), iso.week()),
                cutoff_end_unix_ms: local_date_time_ms(week_end, 0, timezone)?,
                due_at_unix_ms: due_at,
            });
            week_start = week_end;
        }
        let mut month_start = NaiveDate::from_ymd_opt(first_memory.year(), first_memory.month(), 1)
            .ok_or("xingshi.formal_clock_invalid")?;
        loop {
            let month_end = next_month_start(month_start)?;
            let due_at = local_date_time_hm_ms(month_end, 0, 20, timezone)?;
            if due_at > now_unix_ms { break; }
            due.push(DueOrganizerPeriod {
                task_kind: OrganizerTaskKind::Monthly,
                period_key: format!("{:04}-{:02}", month_start.year(), month_start.month()),
                cutoff_end_unix_ms: local_date_time_ms(month_end, 0, timezone)?,
                due_at_unix_ms: due_at,
            });
            month_start = month_end;
        }
    }

    let mut month_start = NaiveDate::from_ymd_opt(created.year(), created.month(), 1)
        .ok_or("xingshi.formal_clock_invalid")?;
    loop {
        let month_end = next_month_start(month_start)?;
        let cutoff = local_date_time_ms(month_end, 0, timezone)?;
        let period_key = format!("{:04}-{:02}", month_start.year(), month_start.month());
        let backup_date = month_end + ChronoDuration::days(1);
        let backup_due = local_date_time_hm_ms(backup_date, 2, 0, timezone)?;
        if backup_due > now_unix_ms { break; }
        due.push(DueOrganizerPeriod {
            task_kind: OrganizerTaskKind::MonthlyBackup,
            period_key,
            cutoff_end_unix_ms: cutoff,
            due_at_unix_ms: backup_due,
        });
        month_start = month_end;
    }

    let mut year_start =
        NaiveDate::from_ymd_opt(created.year(), 1, 1).ok_or("xingshi.formal_clock_invalid")?;
    loop {
        let year_end = NaiveDate::from_ymd_opt(year_start.year() + 1, 1, 1)
            .ok_or("xingshi.formal_clock_invalid")?;
        let due_at = local_date_time_hm_ms(year_end, 0, 30, timezone)?;
        if due_at > now_unix_ms {
            break;
        }
        due.push(DueOrganizerPeriod {
            task_kind: OrganizerTaskKind::Yearly,
            period_key: format!("{:04}", year_end.year()),
            cutoff_end_unix_ms: local_date_time_ms(year_end, 0, timezone)?,
            due_at_unix_ms: due_at,
        });
        year_start = year_end;
    }

    due.sort_by(|left, right| {
        left.cutoff_end_unix_ms
            .cmp(&right.cutoff_end_unix_ms)
            .then_with(|| left.task_kind.priority().cmp(&right.task_kind.priority()))
            .then_with(|| left.due_at_unix_ms.cmp(&right.due_at_unix_ms))
            .then_with(|| left.period_key.cmp(&right.period_key))
    });
    due.dedup_by(|left, right| {
        left.task_kind == right.task_kind && left.period_key == right.period_key
    });
    Ok(due)
}

fn organizer_formal_task_kind(task_kind: OrganizerTaskKind) -> Option<FormalTaskKind> {
    match task_kind {
        OrganizerTaskKind::DailyEvent => Some(FormalTaskKind::DailyEvent),
        OrganizerTaskKind::DailyCognitionAndTemporaryKnowledge => {
            Some(FormalTaskKind::DailyCognitionAndTemporaryKnowledge)
        }
        OrganizerTaskKind::DailyRelationshipAndOrganization => {
            Some(FormalTaskKind::DailyRelationshipAndOrganization)
        }
        OrganizerTaskKind::Weekly => Some(FormalTaskKind::WeeklyJournal),
        OrganizerTaskKind::Monthly => Some(FormalTaskKind::MonthlyJournal),
        OrganizerTaskKind::Yearly => Some(FormalTaskKind::YearlyJournal),
        OrganizerTaskKind::MonthlyBackup => Some(FormalTaskKind::MonthlyBackup),
    }
}

fn organizer_plan_id(workspace_id: &str, task_kind: OrganizerTaskKind, period_key: &str) -> String {
    format!(
        "xorg_{}",
        sha256_parts(&[
            "xingshi.organizer.plan.v1",
            workspace_id,
            task_kind.as_str(),
            period_key,
        ])
    )
}

fn organizer_plan_lease_id(plan_id: &str, claimed_at_unix_ms: u64) -> String {
    let claimed_at = claimed_at_unix_ms.to_string();
    format!(
        "xorglease_{}",
        sha256_parts(&["xingshi.organizer.lease.v2", plan_id, &claimed_at])
    )
}

fn organizer_failure_receipt_id(plan_id: &str, lease_id: &str) -> String {
    format!(
        "xorgfail_{}",
        sha256_parts(&["xingshi.organizer.failure.v2", plan_id, lease_id])
    )
}

fn utc_ms_to_local(unix_ms: u64, timezone: Tz) -> Result<chrono::DateTime<Tz>, &'static str> {
    let value = i64::try_from(unix_ms).map_err(|_| "xingshi.formal_clock_invalid")?;
    Utc.timestamp_millis_opt(value)
        .single()
        .ok_or("xingshi.formal_clock_invalid")
        .map(|instant| instant.with_timezone(&timezone))
}

fn utc_ms_to_rfc3339(unix_ms: u64) -> Result<String, FormalExecutionFailure> {
    let value = i64::try_from(unix_ms)
        .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_clock_invalid"))?;
    Utc.timestamp_millis_opt(value)
        .single()
        .map(|instant| instant.to_rfc3339_opts(SecondsFormat::Millis, true))
        .ok_or_else(|| FormalExecutionFailure::failed("xingshi.formal_clock_invalid"))
}

fn rfc3339_to_utc_ms(value: &str) -> Result<u64, FormalExecutionFailure> {
    let millis = chrono::DateTime::parse_from_rfc3339(value)
        .map_err(|_| {
            FormalExecutionFailure::failed("xingshi.formal_reflection_target_response_invalid")
        })?
        .timestamp_millis();
    u64::try_from(millis).map_err(|_| {
        FormalExecutionFailure::failed("xingshi.formal_reflection_target_response_invalid")
    })
}

fn next_month_start(value: NaiveDate) -> Result<NaiveDate, &'static str> {
    let (year, month) = if value.month() == 12 {
        (value.year() + 1, 1)
    } else {
        (value.year(), value.month() + 1)
    };
    NaiveDate::from_ymd_opt(year, month, 1).ok_or("xingshi.formal_clock_invalid")
}

const fn formal_task_name(task_kind: FormalTaskKind) -> &'static str {
    match task_kind {
        FormalTaskKind::DailyEvent => "daily_event",
        FormalTaskKind::DailyCognitionAndTemporaryKnowledge => {
            "daily_cognition_and_temporary_knowledge"
        }
        FormalTaskKind::DailyRelationshipAndOrganization => "daily_relationship_and_organization",
        FormalTaskKind::WeeklyJournal => "weekly_journal",
        FormalTaskKind::MonthlyJournal => "monthly_journal",
        FormalTaskKind::YearlyJournal => "yearly_journal",
        FormalTaskKind::MonthlyBackup => "monthly_backup",
    }
}

fn parse_week_key(value: &str) -> Result<(i32, u32), &'static str> {
    let (year, week) = value
        .split_once("-W")
        .ok_or("xingshi.formal_period_invalid")?;
    let year = year
        .parse::<i32>()
        .map_err(|_| "xingshi.formal_period_invalid")?;
    let week = week
        .parse::<u32>()
        .map_err(|_| "xingshi.formal_period_invalid")?;
    if !(1..=9999).contains(&year)
        || value != format!("{year:04}-W{week:02}")
        || NaiveDate::from_isoywd_opt(year, week, Weekday::Mon).is_none()
    {
        return Err("xingshi.formal_period_invalid");
    }
    Ok((year, week))
}

fn parse_month_key(value: &str) -> Result<(i32, u32), &'static str> {
    let (year, month) = value
        .split_once('-')
        .ok_or("xingshi.formal_period_invalid")?;
    let year = year
        .parse::<i32>()
        .map_err(|_| "xingshi.formal_period_invalid")?;
    let month = month
        .parse::<u32>()
        .map_err(|_| "xingshi.formal_period_invalid")?;
    if !(1..=9999).contains(&year)
        || value != format!("{year:04}-{month:02}")
        || !(1..=12).contains(&month)
    {
        return Err("xingshi.formal_period_invalid");
    }
    Ok((year, month))
}

fn parse_day_key(value: &str) -> Result<NaiveDate, &'static str> {
    let date = NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map_err(|_| "xingshi.formal_period_invalid")?;
    if value != date.format("%Y-%m-%d").to_string() {
        return Err("xingshi.formal_period_invalid");
    }
    Ok(date)
}

fn parse_year_key(value: &str) -> Result<i32, &'static str> {
    let year = value
        .parse::<i32>()
        .map_err(|_| "xingshi.formal_period_invalid")?;
    if !(1..=9999).contains(&year) || value != format!("{year:04}") {
        return Err("xingshi.formal_period_invalid");
    }
    Ok(year)
}

fn validate_formal_period_key(
    task_kind: FormalTaskKind,
    period_key: &str,
) -> Result<(), &'static str> {
    match task_kind {
        FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization => parse_day_key(period_key).map(|_| ()),
        FormalTaskKind::WeeklyJournal => parse_week_key(period_key).map(|_| ()),
        FormalTaskKind::MonthlyJournal | FormalTaskKind::MonthlyBackup => {
            parse_month_key(period_key).map(|_| ())
        }
        FormalTaskKind::YearlyJournal => parse_year_key(period_key).map(|_| ()),
    }
}

pub(crate) struct PostgresFormalSemanticSearch {
    client: Mutex<postgres::Client>,
}

pub(crate) struct PostgresFormalScheduleProbe {
    client: Mutex<postgres::Client>,
}

fn completed_source_period_keys(
    client: &mut postgres::Client,
    workspace_id: &str,
    task_kind: &str,
    window_start: i64,
    window_end: i64,
    expected_period_keys: &[String],
) -> Result<Vec<String>, &'static str> {
    let rows = client
        .query(
            &format!("SELECT source_run.period_key, source_run.run_id
             FROM yichen_xingshi.formal_period_heads AS period_head
             JOIN yichen_xingshi.formal_runs AS source_run
               ON source_run.run_id = period_head.head_run_id
             JOIN yichen_xingshi.run_receipts AS receipt
               ON receipt.run_id = source_run.run_id
             WHERE period_head.workspace_id = $1
               AND period_head.task_kind = $2
               AND source_run.status IN ('completed', 'completed_noop')
               AND NOT {}
               AND (
                   ($2 = 'weekly_journal'
                    AND source_run.window_end_exclusive_unix_ms > $3
                    AND source_run.window_end_exclusive_unix_ms <= $4)
                   OR ($2 = 'monthly_journal'
                       AND source_run.window_start_unix_ms >= $3
                       AND source_run.window_start_unix_ms < $4)
               )
               AND source_run.period_key = ANY($5)
              ORDER BY source_run.period_key, source_run.run_id",
                yichen_xingshi_runtime::FORMAL_JOURNAL_SOURCE_DELETED_SQL),
            &[
                &workspace_id,
                &task_kind,
                &window_start,
                &window_end,
                &expected_period_keys,
            ],
        )
        .map_err(|_| "xingshi.formal_database_unavailable")?;
    for row in &rows {
        yichen_xingshi_runtime::validate_current_journal_source(client, workspace_id, row.get("run_id"))
            .map_err(|error| error.diagnostic_code())?;
    }
    Ok(rows.into_iter().map(|row| row.get::<_, String>("period_key")).collect())
}

impl PostgresFormalScheduleProbe {
    fn task_boundary_run_ids(
        &self, workspace_id: &str, activation_unix_ms: u64, after: Option<&(u64, String)>,
    ) -> Result<Vec<(u64, String)>, &'static str> {
        let activation = i64::try_from(activation_unix_ms).map_err(|_| "xingshi.notice_boundary_invalid")?;
        let after_created = i64::try_from(after.map_or(0, |(created, _)| *created))
            .map_err(|_| "xingshi.notice_boundary_invalid")?;
        let after_run_id = after.map_or("", |(_, id)| id.as_str());
        let rows = self.client.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => "xingshi.formal.storage_busy",
            std::sync::TryLockError::Poisoned(_) => "xingshi.formal_state_unavailable",
        })?.query(
            "SELECT created_at_unix_ms, run_id FROM yichen_xingshi.formal_runs
             WHERE workspace_id=$1 AND task_kind <> 'monthly_backup'
               AND (created_at_unix_ms >= $2 OR status IN ('pending','running','blocked'))
               AND (created_at_unix_ms, run_id) > ($3, $4)
             ORDER BY created_at_unix_ms, run_id LIMIT 32",
            &[&workspace_id, &activation, &after_created, &after_run_id],
        ).map_err(|_| "xingshi.notice_boundary_scan_unavailable")?;
        rows.into_iter().map(|row| Ok((
            u64::try_from(row.get::<_, i64>(0)).map_err(|_| "xingshi.notice_boundary_invalid")?,
            row.get::<_, String>(1),
        ))).collect()
    }

    pub(crate) fn new(client: postgres::Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    fn formal_history_exists(&self, workspace_id: &str) -> Result<bool, &'static str> {
        self.client
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?
            .query_one(
                "SELECT EXISTS (
                     SELECT 1
                     FROM yichen_xingshi.formal_runs
                     WHERE workspace_id = $1
                 )",
                &[&workspace_id],
            )
            .map(|row| row.get(0))
            .map_err(|_| "xingshi.formal_database_unavailable")
    }

    fn business_source_freeze_request(
        &self,
        run: &FormalRunRecord,
        formal_memory_source_bundle: &FormalMemoryBundleReceipt,
    ) -> Result<HostBusinessBundleFreezeRequest, FormalExecutionFailure> {
        if formal_memory_source_bundle.run_id != run.run_id
            || formal_memory_source_bundle.workspace_id != run.workspace_id
            || formal_memory_source_bundle.task_kind != run.task_kind
            || formal_memory_source_bundle.period_key != run.period_key
        {
            return Err(FormalExecutionFailure::failed(
                "xingshi.formal_memory_source_invalid",
            ));
        }
        let mut client = self
            .client
            .lock()
            .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_state_unavailable"))?;
        let settings = client
            .query_opt(
                "SELECT created_at_unix_ms
                 FROM yichen_xingshi.formal_settings
                 WHERE workspace_id = $1",
                &[&run.workspace_id],
            )
            .map_err(|_| {
                FormalExecutionFailure::failed("xingshi.formal_business_source_query_failed")
            })?
            .ok_or_else(|| {
                FormalExecutionFailure::failed("xingshi.formal_settings_initialize_failed")
            })?;
        let settings_created_at_unix_ms =
            u64::try_from(settings.get::<_, i64>("created_at_unix_ms"))
                .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_storage_integrity"))?;
        let source_origin_at_unix_ms = if run.task_kind == FormalTaskKind::MonthlyJournal {
            yichen_xingshi_runtime::first_formal_memory_at_unix_ms(&mut *client, &run.workspace_id)
                .map_err(|error| FormalExecutionFailure::failed(error.diagnostic_code()))?
                .unwrap_or(settings_created_at_unix_ms)
        } else { settings_created_at_unix_ms };
        let mut coverage = expected_business_source_coverage(
            source_origin_at_unix_ms,
            &run.timezone_name,
            run.task_kind,
            &run.period_key,
            &FormalPeriodWindow {
                period_key: run.period_key.clone(),
                start_unix_ms: run.window_start_unix_ms,
                end_exclusive_unix_ms: run.window_end_exclusive_unix_ms,
            },
        )
        .map_err(FormalExecutionFailure::failed)?;
        let source_kind = match run.task_kind {
            FormalTaskKind::MonthlyJournal => FormalTaskKind::WeeklyJournal,
            FormalTaskKind::YearlyJournal => FormalTaskKind::MonthlyJournal,
            _ => {
                return Err(FormalExecutionFailure::failed(
                    "xingshi.formal_business_source_invalid",
                ));
            }
        };
        let window_start = i64::try_from(run.window_start_unix_ms)
            .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_clock_invalid"))?;
        let window_end = i64::try_from(run.window_end_exclusive_unix_ms)
            .map_err(|_| FormalExecutionFailure::failed("xingshi.formal_clock_invalid"))?;
        // Lower-level journals are optional research material for every trigger.
        // Freeze only real completed+receipted heads; an empty set is valid.
        let periods = if run.task_kind == FormalTaskKind::MonthlyJournal {
            &mut coverage.source_period_keys
        } else {
            &mut coverage.source_monthly_period_keys
        };
        *periods = completed_source_period_keys(
            &mut client,
            &run.workspace_id,
            if source_kind == FormalTaskKind::WeeklyJournal {
                "weekly_journal"
            } else {
                "monthly_journal"
            },
            window_start,
            window_end,
            periods,
        )
        .map_err(FormalExecutionFailure::failed)?;
        if let Some(selection) = &run.source_selection {
            let mut selected = Vec::new();
            for period in periods.iter() {
                if selection
                    .matches_journal_source(source_kind, period, &run.timezone_name)
                    .map_err(|_| {
                        FormalExecutionFailure::failed("xingshi.formal_source_selection_invalid")
                    })?
                {
                    selected.push(period.clone());
                }
            }
            *periods = selected;
        }
        coverage.coverage_sha256 = host_business_source_coverage_sha256_for_version(
            if formal_memory_source_bundle.schema_version == 4 { 2 } else { 1 },
            run.task_kind,
            &run.period_key,
            &coverage.source_period_keys,
            &coverage.source_weekly_period_keys,
            &coverage.source_monthly_period_keys,
        )
        .map_err(|_| {
            FormalExecutionFailure::failed("xingshi.formal_business_source_coverage_invalid")
        })?;
        match run.task_kind {
            FormalTaskKind::MonthlyJournal => {
                let prior_month_period_key = client
                    .query_opt(
                        &format!("SELECT source_run.period_key, source_run.run_id
                         FROM yichen_xingshi.formal_period_heads AS period_head
                         JOIN yichen_xingshi.formal_runs AS source_run
                           ON source_run.run_id = period_head.head_run_id
                         JOIN yichen_xingshi.run_receipts AS receipt
                           ON receipt.run_id = source_run.run_id
                         WHERE period_head.workspace_id = $1
                           AND period_head.task_kind = 'monthly_journal'
                           AND source_run.status IN ('completed', 'completed_noop')
                           AND NOT {}
                           AND source_run.window_end_exclusive_unix_ms <= $2
                         ORDER BY source_run.window_end_exclusive_unix_ms DESC,
                                  source_run.period_key DESC, source_run.run_id
                         LIMIT 1", yichen_xingshi_runtime::FORMAL_JOURNAL_SOURCE_DELETED_SQL),
                        &[&run.workspace_id, &window_start],
                    )
                    .map_err(|_| {
                        FormalExecutionFailure::failed(
                            "xingshi.formal_business_source_query_failed",
                        )
                    })?
                    .map(|row| -> Result<String, FormalExecutionFailure> {
                        yichen_xingshi_runtime::validate_current_journal_source(&mut *client,
                            &run.workspace_id, row.get("run_id"))
                            .map_err(|error| FormalExecutionFailure::failed(error.diagnostic_code()))?;
                        Ok(row.get("period_key"))
                    }).transpose()?;
                Ok(HostBusinessBundleFreezeRequest {
                    run_id: run.run_id.clone(),
                    source_period_keys: coverage.source_period_keys,
                    source_weekly_period_keys: coverage.source_weekly_period_keys,
                    source_monthly_period_keys: coverage.source_monthly_period_keys,
                    coverage_sha256: coverage.coverage_sha256,
                    trigger_run_id: None,
                    prior_month_period_key,
                    formal_memory_source_bundle: Some(formal_memory_source_bundle.clone()),
                })
            }
            FormalTaskKind::YearlyJournal => Ok(HostBusinessBundleFreezeRequest {
                run_id: run.run_id.clone(),
                source_period_keys: coverage.source_period_keys,
                source_weekly_period_keys: coverage.source_weekly_period_keys,
                source_monthly_period_keys: coverage.source_monthly_period_keys,
                coverage_sha256: coverage.coverage_sha256,
                trigger_run_id: None,
                prior_month_period_key: None,
                formal_memory_source_bundle: Some(formal_memory_source_bundle.clone()),
            }),
            FormalTaskKind::DailyEvent
            | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
            | FormalTaskKind::DailyRelationshipAndOrganization
            | FormalTaskKind::WeeklyJournal
            | FormalTaskKind::MonthlyBackup => Err(FormalExecutionFailure::failed(
                "xingshi.formal_business_source_invalid",
            )),
        }
    }

    fn failed_notice_sources(
        &self,
        workspace_id: &str,
        sources: &[String],
    ) -> Result<BTreeSet<String>, &'static str> {
        if sources.len() > 256 {
            return Err("xingshi.notice_source_query_invalid");
        }
        let rows = self.client.lock().map_err(|_| "xingshi.formal_state_unavailable")?.query(
            "SELECT job.job_id || ':' || job.revision AS source_id
             FROM yichen_xingshi.formal_runs run
             JOIN yichen_jobs.queue job ON job.job_id=run.job_id AND job.workspace_id=run.workspace_id
             WHERE run.workspace_id=$1 AND run.status IN ('pending','running','blocked','failed')
               AND job.state='failed' AND (job.job_id || ':' || job.revision)=ANY($2::text[])",
            &[&workspace_id, &sources],
        ).map_err(|_| "xingshi.notice_source_query_unavailable")?;
        Ok(rows
            .into_iter()
            .map(|row| row.get::<_, String>("source_id"))
            .collect())
    }

    fn incomplete_runs(
        &self,
        workspace_id: &str,
        after_run_id: &str,
    ) -> Result<Vec<FormalRunRecord>, &'static str> {
        let rows = self
            .client
            .lock()
            .map_err(|_| "xingshi.formal_state_unavailable")?
            .query(
                "SELECT json_build_object(
                     'run_id', run_id,
                     'job_id', job_id,
                     'workspace_id', workspace_id,
                     'task_kind', task_kind,
                     'period_key', period_key,
                     'generation', generation,
                     'supersedes_run_id', supersedes_run_id,
                     'supersession_kind', supersession_kind,
                     'trigger_kind', trigger_kind,
                     'status', status,
                     'timezone_name', timezone_name,
                     'window_start_unix_ms', window_start_unix_ms,
                     'window_end_exclusive_unix_ms', window_end_exclusive_unix_ms,
                     'graph_id', graph_id,
                     'graph_hash', graph_hash,
                     'binding_version', binding_version,
                     'prompt_bundle_hash', prompt_bundle_hash,
                     'output_contract_version', output_contract_version,
                     'route', route_json,
                     'source_selection', source_selection_json,
                     'source_manifest_sha256', source_manifest_sha256,
                     'source_fingerprint_sha256', source_fingerprint_sha256,
                     'error_code', error_code,
                     'revision', revision,
                     'created_at_unix_ms', created_at_unix_ms,
                     'updated_at_unix_ms', updated_at_unix_ms
                 )::text AS payload
                 FROM yichen_xingshi.formal_runs runs
                 WHERE workspace_id = $1
                   AND status IN ('pending', 'running', 'blocked', 'failed', 'cancelled')
                   AND (status <> 'cancelled' OR error_code = 'xingshi.formal.cancel.user')
                   AND run_id > $2
                 ORDER BY run_id
                 LIMIT 256",
                &[&workspace_id, &after_run_id],
            )
            .map_err(|_| "xingshi.formal_database_unavailable")?;
        rows.into_iter()
            .map(|row| {
                serde_json::from_str(row.get::<_, &str>("payload"))
                    .map_err(|_| "xingshi.formal_storage_integrity")
            })
            .collect()
    }
}

impl PostgresFormalSemanticSearch {
    pub(crate) fn new(client: postgres::Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }
}

impl CognitionSemanticSearch for PostgresFormalSemanticSearch {
    fn search(
        &self,
        request: &CognitionSemanticSearchRequest,
    ) -> Result<Vec<CognitionSemanticHit>, CognitionSemanticSearchError> {
        let mut client = self
            .client
            .lock()
            .map_err(|_| CognitionSemanticSearchError)?;
        let terms_text = request.terms.join(" ");
        let patterns = request
            .terms
            .iter()
            .map(|term| {
                format!(
                    "%{}%",
                    term.to_lowercase()
                        .replace('\\', "\\\\")
                        .replace('%', "\\%")
                        .replace('_', "\\_")
                )
            })
            .collect::<Vec<_>>();
        let page_size = 256_i64;
        let mut cursor_updated_at = None::<i64>;
        let mut cursor_cognition_id = String::new();
        let mut examined = 0_usize;
        let max_hits = request.max_hits as usize;
        let mut hits = Vec::with_capacity(max_hits.min(4_096));
        while examined < max_hits {
            let remaining = max_hits.saturating_sub(examined);
            let limit = i64::try_from(remaining.min(page_size as usize))
                .map_err(|_| CognitionSemanticSearchError)?;
            let rows = client
                .query(
                    "SELECT cognition_id, content, notes, tags_json::text AS tags,
                            updated_at_unix_ms
                     FROM yichen_xingshi.cognition_records
                     WHERE workspace_id = $1
                       AND (
                           lower(content) LIKE ANY($2)
                           OR lower(notes) LIKE ANY($2)
                           OR lower(tags_json::text) LIKE ANY($2)
                           OR to_tsvector(
                               'simple',
                               concat_ws(' ', content, notes, tags_json::text)
                           ) @@ plainto_tsquery('simple', $3)
                       )
                       AND (
                           $4::bigint IS NULL
                           OR updated_at_unix_ms < $4
                           OR (
                               updated_at_unix_ms = $4
                               AND cognition_id > $5
                           )
                       )
                     ORDER BY updated_at_unix_ms DESC, cognition_id
                     LIMIT $6",
                    &[
                        &request.workspace_id,
                        &patterns,
                        &terms_text,
                        &cursor_updated_at,
                        &cursor_cognition_id,
                        &limit,
                    ],
                )
                .map_err(|_| CognitionSemanticSearchError)?;
            if rows.is_empty() {
                break;
            }
            examined = examined.saturating_add(rows.len());
            for row in &rows {
                let cognition_id: String = row.get("cognition_id");
                let content: String = row.get("content");
                let notes: Option<String> = row.get("notes");
                let tags: Option<String> = row.get("tags");
                let score_micros = deterministic_semantic_score(
                    &request.terms,
                    &format!(
                        "{content}\n{}\n{}",
                        notes.as_deref().unwrap_or_default(),
                        tags.as_deref().unwrap_or_default()
                    ),
                );
                if score_micros > 0 {
                    hits.push(CognitionSemanticHit {
                        cognition_id,
                        score_micros,
                    });
                }
            }
            let last = rows.last().ok_or(CognitionSemanticSearchError)?;
            cursor_updated_at = Some(last.get("updated_at_unix_ms"));
            cursor_cognition_id = last.get("cognition_id");
            if rows.len() < limit as usize {
                break;
            }
        }
        hits.sort_by(|left, right| {
            right
                .score_micros
                .cmp(&left.score_micros)
                .then_with(|| left.cognition_id.cmp(&right.cognition_id))
        });
        hits.truncate(request.max_hits as usize);
        Ok(hits)
    }
}

fn deterministic_semantic_score(terms: &[String], candidate: &str) -> u32 {
    let candidate = candidate.to_lowercase();
    let candidate_features = text_features(&candidate);
    if candidate_features.is_empty() {
        return 0;
    }
    let mut best = 0_u32;
    for term in terms {
        let term = term.to_lowercase();
        if candidate.contains(&term) {
            best = best.max(1_000_000);
            continue;
        }
        let term_features = text_features(&term);
        if term_features.is_empty() {
            continue;
        }
        let intersection = term_features
            .iter()
            .filter(|feature| candidate_features.contains(*feature))
            .count() as u64;
        let union = term_features.len() as u64 + candidate_features.len() as u64 - intersection;
        if let Some(score) = intersection.saturating_mul(1_000_000).checked_div(union) {
            let score = u32::try_from(score).unwrap_or(1_000_000);
            best = best.max(score);
        }
    }
    best
}

fn text_features(value: &str) -> std::collections::BTreeSet<String> {
    let mut features = value
        .split(|character: char| !character.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
    let compact = value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .collect::<Vec<_>>();
    for window in compact.windows(2) {
        features.insert(window.iter().collect());
    }
    features
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::mpsc;
    use std::time::Instant;

    use yichen_contracts::TraceContext;
    use yichen_runtime::{DataDirectory, DataRootLayout};
    use yichen_xingshi_runtime::{
        DailySelfReflectionEvidenceKind, DailySelfReflectionSupportingRecord,
    };

    use super::*;

    fn debug_settings(revision: u64, enabled: bool) -> Option<XingshiFormalDebugSettings> {
        Some(XingshiFormalDebugSettings {
            schema_version: 1,
            settings_revision: revision,
            details_enabled: enabled,
        })
    }

    #[test]
    fn formal_debug_sink_is_disabled_and_lazy_until_settings_arrive() {
        let sink = FormalDebugSink::new();
        let guard = sink.buffer.lock().unwrap();
        sink.record("handler_enter", None, "private text must not be retained");
        assert_eq!(sink.dropped.load(Ordering::Relaxed), 0);
        assert!(guard.events.is_empty());
        drop(guard);
        let channel = sink.take_channel().unwrap();
        assert_eq!(channel.applied_revision, None);
        assert!(channel.events.is_empty());
        sink.apply_settings(debug_settings(1, true));
        sink.record("handler_enter", None, "private text must not be retained");
        let events = sink.take_channel().unwrap().events;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].reason_code, None);
    }

    #[test]
    fn formal_debug_sink_bounds_queue_batch_and_safe_metadata() {
        let sink = FormalDebugSink::new();
        sink.apply_settings(debug_settings(7, true));
        let identifier = "a".repeat(128);
        let event = JobStepDiagnostic {
            stage: &identifier,
            reason_code: &identifier,
            job_id: &identifier,
            step_id: &identifier,
            attempt: u32::MAX,
        };
        for _ in 0..(FORMAL_DEBUG_QUEUE_CAPACITY + 3) {
            sink.record(event.stage, Some(&event), event.reason_code);
        }
        sink.record("private text", None, "ignored");
        {
            let buffer = sink.buffer.lock().unwrap();
            assert!(buffer.events.len() <= FORMAL_DEBUG_QUEUE_CAPACITY);
            assert!(buffer.events.len() * FORMAL_DEBUG_EVENT_MAX_BYTES <= FORMAL_DEBUG_QUEUE_MAX_BYTES);
            assert!(buffer.events.iter().all(|event| {
                serde_json::to_vec(event).unwrap().len() <= FORMAL_DEBUG_EVENT_MAX_BYTES
            }));
        }
        let channel = sink.take_channel().unwrap();
        assert_eq!(channel.applied_revision, Some(7));
        assert_eq!(channel.events.len(), FORMAL_DEBUG_BATCH_CAPACITY);
        assert_eq!(channel.events[0].stage, "debug_queue_dropped");
        assert!(channel.events[0].count.unwrap() > 0);
        assert!(serde_json::to_vec(&channel).unwrap().len() <= 64 * 1_024);
        assert!(channel.events.iter().all(|event| serde_json::to_vec(event).unwrap().len() <= 2 * 1_024));
    }

    #[test]
    fn formal_debug_sink_contention_never_blocks_and_stop_is_permanent() {
        let old = FormalDebugSink::new();
        old.apply_settings(debug_settings(1, true));
        old.record("old_owner_stage", None, "");
        let guard = old.buffer.lock().unwrap();
        old.record("contended_stage", None, "");
        assert_eq!(old.dropped.load(Ordering::Relaxed), 1);
        old.deactivate();
        assert!(!old.enabled());
        drop(guard);
        old.apply_settings(debug_settings(2, true));
        old.record("late_old_handler", None, "");
        assert!(old.take_channel().is_none());
        assert!(old.buffer.lock().unwrap().events.is_empty());
        let new_owner = FormalDebugSink::new();
        new_owner.apply_settings(debug_settings(2, true));
        assert!(new_owner.take_channel().unwrap().events.is_empty());
    }

    #[test]
    fn formal_debug_sink_revision_disable_and_missing_settings_discard_old_events() {
        let sink = FormalDebugSink::new();
        sink.apply_settings(debug_settings(1, true));
        sink.record("revision_one", None, "");
        sink.apply_settings(debug_settings(2, true));
        assert!(sink.take_channel().unwrap().events.is_empty());
        sink.record("revision_two", None, "");
        sink.apply_settings(debug_settings(3, false));
        let disabled = sink.take_channel().unwrap();
        assert_eq!(disabled.applied_revision, Some(3));
        assert!(disabled.events.is_empty());
        sink.apply_settings(debug_settings(4, true));
        sink.record("revision_four", None, "");
        sink.apply_settings(None);
        assert!(!sink.enabled());
        let missing = sink.take_channel().unwrap();
        assert_eq!(missing.applied_revision, None);
        assert!(missing.events.is_empty());
    }

    #[test]
    fn formal_debug_bridge_crosses_real_python_health_and_daily_journal() {
        use std::io::{BufRead, BufReader, Write};
        use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

        struct Fixture {
            child: Child,
            directory: PathBuf,
        }
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = self.child.kill();
                let _ = self.child.wait();
                let _ = std::fs::remove_dir_all(&self.directory);
            }
        }
        fn exchange(
            input: &mut ChildStdin,
            output: &mut BufReader<ChildStdout>,
            command: Value,
        ) -> Value {
            serde_json::to_writer(&mut *input, &command).unwrap();
            input.write_all(b"\n").unwrap();
            input.flush().unwrap();
            let mut line = String::new();
            assert!(output.read_line(&mut line).unwrap() > 0, "Python health fixture closed its output");
            serde_json::from_str(&line).expect("real Python health fixture response")
        }
        fn report(
            sink: &FormalDebugSink,
            input: &mut ChildStdin,
            output: &mut BufReader<ChildStdout>,
            observed: &mut u64,
        ) -> Value {
            *observed += 1;
            let request = XingshiFormalHealthUpdateRequest {
                schema_version: 1,
                reporter_id: "yichen.desktop.xingshi_formal".to_owned(),
                observed_at_unix_ms: *observed,
                ttl_seconds: 60,
                runtime_ready: false,
                worker_alive: true,
                scheduler_alive: true,
                postgres_ready: false,
                analysis_ready: false,
                backup_ready: false,
                analysis_tasks_ready: false,
                runtime_status: XingshiFormalComponentStatus::Starting,
                worker_status: XingshiFormalComponentStatus::Healthy,
                scheduler_status: XingshiFormalComponentStatus::Healthy,
                postgres_status: XingshiFormalComponentStatus::Starting,
                analysis_status: XingshiFormalComponentStatus::Starting,
                message: None,
                debug_channel: sink.take_channel(),
            };
            let value = exchange(input, output, json!({
                "action": "health", "request": serde_json::to_value(&request).unwrap()
            }));
            let settings = crate::beichen::debug_health_bridge_test_support::decode(
                &request, value["response"].clone(),
            ).expect("original strict Rust health DTO and health validator");
            sink.apply_settings(settings);
            assert_eq!(value["response"]["health"]["status"], "degraded");
            assert_eq!(value["response"]["health"]["completion_semantics"], "formal_business_receipt");
            value
        }

        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let directory = std::env::temp_dir().join(format!(
            "yichen-debug-health-{}", ipc::random_hex(8).unwrap()
        ));
        let python = std::env::var_os("YICHEN_TEST_PYTHON").unwrap_or_else(|| "python".into());
        let child = Command::new(&python)
            .current_dir(&root)
            .env("PYTHONPATH", &root)
            .arg(root.join("tests/fixtures/xingshi_debug_health_bridge.py"))
            .arg(&directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("Python health fixture interpreter");
        let mut fixture = Fixture { child, directory };
        let mut input = fixture.child.stdin.take().unwrap();
        let mut output = BufReader::new(fixture.child.stdout.take().unwrap());
        let sink = FormalDebugSink::new();
        let mut observed = ipc::unix_time_ms().unwrap();

        sink.record("default_disabled_stage", None, "");
        let initial = report(&sink, &mut input, &mut output, &mut observed);
        assert_eq!(initial["response"]["debug_channel"]["details_enabled"], false);
        assert_eq!(initial["sync"]["host_sync"], "waiting");
        assert!(!sink.enabled());
        assert_eq!(sink.take_channel().unwrap().applied_revision, Some(0));

        let enabled = exchange(&mut input, &mut output, json!({"action": "settings", "enabled": true}));
        assert_eq!(enabled["settings"]["settings_revision"], 1);
        assert_eq!(enabled["sync"]["host_sync"], "waiting");
        report(&sink, &mut input, &mut output, &mut observed);
        assert!(sink.enabled());
        let ack = report(&sink, &mut input, &mut output, &mut observed);
        assert_eq!(ack["sync"]["host_sync"], "synced");

        for (stage, job_id, step_id) in [
            ("handler_enter", "job.bridge.one", "step.bridge.one"),
            ("source_freeze_end", "job.bridge.two", "step.bridge.two"),
        ] {
            let event = JobStepDiagnostic {
                stage, reason_code: "boundary_observed", job_id, step_id, attempt: 1,
            };
            sink.record(stage, Some(&event), event.reason_code);
        }
        let delivered = report(&sink, &mut input, &mut output, &mut observed);
        assert_eq!(delivered["sync"]["host_sync"], "synced");
        let journal = exchange(&mut input, &mut output, json!({"action": "journal"}));
        assert_eq!(journal["retention_days"], 7);
        assert_eq!(journal["files"].as_array().unwrap().len(), 1);
        let filename = journal["files"][0].as_str().unwrap();
        assert!(filename.starts_with("system_events_") && filename.ends_with(".jsonl"));
        let records = journal["records"].as_array().unwrap();
        assert_eq!(records.len(), 2);
        for (record, stage) in records.iter().zip(["handler_enter", "source_freeze_end"]) {
            assert_eq!(record["name"], "xingshi.host.stage");
            assert_eq!(record["source_component"], "xingshi_formal_host");
            let detail = record["detail"].as_object().unwrap();
            assert_eq!(detail.len(), 6);
            assert_eq!(detail["stage"], stage);
            assert_eq!(detail["reason_code"], "boundary_observed");
            assert_eq!(detail["attempt"], 1);
            assert_eq!(detail["revision"], 1);
            assert!(detail["job_id_ref"].as_str().unwrap().starts_with("job_id:"));
            assert!(detail["step_id_ref"].as_str().unwrap().starts_with("step_id:"));
        }
        assert_ne!(records[0]["detail"]["job_id_ref"], records[1]["detail"]["job_id_ref"]);
        assert_ne!(records[0]["detail"]["step_id_ref"], records[1]["detail"]["step_id_ref"]);

        let disabled = exchange(&mut input, &mut output, json!({"action": "settings", "enabled": false}));
        assert_eq!(disabled["settings"]["settings_revision"], 2);
        assert_eq!(disabled["sync"]["host_sync"], "waiting");
        // Until the next normal health reply the host still has revision 1.
        // The real Python boundary must discard that now-disabled batch.
        sink.record("disabled_before_host_sync", None, "boundary_observed");
        let disabling_report = report(&sink, &mut input, &mut output, &mut observed);
        assert_eq!(disabling_report["sync"]["host_drop_counts"]["disabled_batch"], 1);
        assert!(!sink.enabled());
        sink.record("disabled_after_sync", None, "");
        let disabled_ack = report(&sink, &mut input, &mut output, &mut observed);
        assert_eq!(disabled_ack["sync"]["host_sync"], "synced");
        let final_journal = exchange(&mut input, &mut output, json!({"action": "finish"}));
        assert_eq!(final_journal["records"], journal["records"]);
        assert!(fixture.child.wait().unwrap().success());
    }

    #[test]
    fn formal_fragment_adapter_crosses_real_python_handler_and_journal_boundary() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let directory = std::env::temp_dir().join(format!("yichen-formal-fragment-{}", ipc::random_hex(8).unwrap()));
        let python = std::env::var_os("YICHEN_TEST_PYTHON").unwrap_or_else(|| "python".into());
        let invoke = |mode: &str, request: Option<&Value>| -> Result<Value, &'static str> {
            let mut child = Command::new(&python).current_dir(&root).env("PYTHONPATH", &root)
                .arg(root.join("tests/fixtures/xingshi_formal_memory_fragment_bridge.py"))
                .arg(mode).arg(&directory).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
                .spawn().map_err(|_| "python_fixture_unavailable")?;
            if let Some(request) = request {
                child.stdin.take().unwrap().write_all(&serde_json::to_vec(request).unwrap()).unwrap();
            }
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            serde_json::from_slice(&output.stdout).map_err(|_| "python_fixture_invalid")
        };
        let page = invoke("prepare", None).unwrap();
        assert_eq!(page["page"]["items"][0]["item_type"], "payload_descriptor");
        let mut calls = 0;
        let result = memory_source::hydrate_source_page(page, 0, |request| {
            calls += 1;
            let payload = formal_memory_fragment_request(request)?;
            assert_eq!(payload["schema_version"], 1);
            invoke("read", Some(&payload))
        });
        let _ = std::fs::remove_dir_all(&directory);
        let restored = result.unwrap();
        assert!(calls >= 2);
        assert_eq!(restored["page"]["items"][0]["envelope"]["content"]["inline_snapshot"]["text"], "memory".repeat(50000));
    }

    #[test]
    fn formal_observation_commands_do_not_activate_or_reconcile_the_runtime() {
        let source = include_str!("xingshi_formal.rs");
        for (start, end) in [("pub(crate) fn xingshi_formal_health(", "fn basic_store_connection_replacement_available("),
            ("pub(crate) fn xingshi_formal_settings_get(", "pub(crate) fn xingshi_formal_graph_read(")] {
            let command = source.split_once(start).unwrap().1.split_once(end).unwrap().0;
            for forbidden in ["start_supervisor", "ensure_online", "activate_person", "sync_formal_settings", "reconcile_authoritative_formal_timezone", "ensure_authenticated_resource_store"] {
                assert!(!command.contains(forbidden), "{forbidden}");
            }
            assert!(command.contains("read_diagnostic_health"));
        }
        assert!(include_str!("main.rs").contains(".start_supervisor(app.handle().clone())"));
    }

    #[test]
    fn task_boundary_notice_faults_never_authorize_a_scope_change_or_cancel_business_enqueue() {
        for code in ["xingshi.notice_store_full", "xingshi.notice_store_write_failed", "xingshi.notice_store_unavailable"] {
            assert!(task_boundary_notice_failure_can_defer(code));
        }
        for code in ["identity.session_changed", "identity.authentication_required", "xingshi.formal.gateway_scope_mismatch"] {
            assert!(!task_boundary_notice_failure_can_defer(code));
        }
        let source = include_str!("xingshi_formal.rs");
        let claim = source.split_once("fn claim_and_enqueue_formal_period").unwrap().1
            .split_once("fn task_boundary_notice_failure_can_defer(").unwrap().0;
        assert!(claim.contains("if let Err(code) = enqueue_task_start_for_run"));
        assert!(claim.contains("outbox.record_error(None, code)"));
        assert!(claim.find("enqueue_task_start_for_run").unwrap() < claim.find("enqueue_formal_job(").unwrap());
        assert!(!claim.contains("enqueue_task_start_for_run(app, &claimed.run, person_id)?"));
        let handler = source.split_once("impl<R: Runtime> JobStepHandler for DesktopFormalJobHandler<R>").unwrap().1
            .split_once("impl<R: Runtime> DesktopFormalJobHandler<R>").unwrap().0;
        assert!(handler.contains("if !task_boundary_notice_failure_can_defer(code)"));
        assert!(handler.contains("outbox.record_error(None, code)"));
        let maintenance = source.split_once("    fn maintain_task_boundaries(").unwrap().1
            .split_once("    fn enqueue_task_boundary_observation(").unwrap().0;
        assert_eq!(maintenance.matches("TaskBoundaryObservationFailure::RunProof(code)").count(), 2);
        assert_eq!(maintenance.matches("SharedStorage(code)) => return Err(code)").count(), 2);
        assert!(maintenance.contains("outbox.set_boundary_scan_cursor(actor, workspace, None)?"));
        let probe = source.split_once("    fn task_boundary_run_ids(").unwrap().1
            .split_once("    pub(crate) fn new(").unwrap().0;
        assert!(probe.contains("created_at_unix_ms >= $2 OR status IN ('pending','running','blocked')"));
        assert!(probe.contains("ORDER BY created_at_unix_ms, run_id LIMIT 32"));
    }

    #[test]
    fn formal_status_source_errors_distinguish_integrity_from_storage_availability() {
        for kind in [
            XingshiFormalErrorKind::InvalidRequest,
            XingshiFormalErrorKind::Conflict,
            XingshiFormalErrorKind::InvalidTransition,
            XingshiFormalErrorKind::StorageIntegrity,
            XingshiFormalErrorKind::BackupIntegrity,
        ] {
            assert_eq!(
                map_formal_status_source_error_kind(kind),
                "xingshi.formal_storage_integrity"
            );
        }
        for kind in [
            XingshiFormalErrorKind::StorageUnavailable,
            XingshiFormalErrorKind::BackupUnavailable,
            XingshiFormalErrorKind::SidecarUnavailable,
            XingshiFormalErrorKind::CognitionQueryUnavailable,
        ] {
            assert_eq!(
                map_formal_status_source_error_kind(kind),
                "xingshi.formal_database_unavailable"
            );
        }
        assert_eq!(
            map_formal_status_source_error_kind(XingshiFormalErrorKind::NotFound),
            "xingshi.formal_run_not_found"
        );
    }

    fn relationship_hit_fixture(record_id: &str, person_id: &str) -> RuntimeRelationshipHit {
        RuntimeRelationshipHit {
            record_id: record_id.to_owned(),
            person_id: person_id.to_owned(),
            objective_identity_attributes: BTreeMap::from([(
                "real_name".to_owned(),
                format!("name-{person_id}"),
            )]),
            channel_identity_index: BTreeMap::from([(
                format!("account-{person_id}"),
                format!("channel-{person_id}"),
            )]),
            channel_identities: Default::default(),
            objective_relationships: vec!["known".to_owned()],
            subjective_relationships: Vec::new(),
            subjective_affinity: 0,
            knowledge_and_experiences: Vec::new(),
            long_term_summary: String::new(),
            temporary_notes: None,
            person_relationships: Vec::new(),
            permission_group_id: "relationship-default".to_owned(),
            occurred_week: "2026-W36".to_owned(),
            revision: 1,
        }
    }

    #[test]
    fn frozen_new_channel_nickname_changes_preserve_exact_identity() {
        let candidate = |name: &str, account: &str| {
            json!({
                "person_id": null, "revision": null,
                "current_channel_identity_index": {},
                "channel_identity_index": {"key": account},
                "names": [name],
                "current_values": {"channel_identities": {"qq": {
                    "account_ids": [{"account_id": account, "account_key": "key",
                        "ingress_domain": "external_channel", "stable_endpoint": "qq:10000"}],
                    "nicknames": [name], "attributes": {},
                }}},
            })
        };
        let mut subjects = BTreeMap::new();
        let identity = "candidate:key".to_owned();
        merge_frozen_relationship_subject(
            &mut subjects,
            identity.clone(),
            candidate("first", "20000"),
        )
        .expect("first snapshot");
        merge_frozen_relationship_subject(
            &mut subjects,
            identity.clone(),
            candidate("second", "20000"),
        )
        .expect("nickname is mutable");
        assert_eq!(
            subjects[&identity]["current_values"]["channel_identities"]["qq"]["nicknames"],
            json!(["first", "second"])
        );
        assert_eq!(
            subjects[&identity]["channel_identity_index"]["key"],
            "20000"
        );
        assert!(
            merge_frozen_relationship_subject(
                &mut subjects,
                identity,
                candidate("second", "30000")
            )
            .is_err()
        );
    }

    #[test]
    fn frozen_existing_channel_references_do_not_invent_objective_names() {
        let mut record = relationship_hit_fixture("record", "person");
        record.objective_identity_attributes.clear();
        record.channel_identities.insert(
            "yichen".to_owned(),
            yichen_xingshi_runtime::ChannelIdentityDetails {
                nicknames: vec!["channel nickname".to_owned()],
                ..Default::default()
            },
        );
        let (_, frozen) = frozen_relationship_subject_from_record(&record)
            .expect("empty objective identity is valid");
        assert_eq!(frozen["names"], json!([]));
        assert_eq!(
            frozen["current_values"]["objective_identity_attributes"],
            json!({})
        );
        assert_eq!(
            frozen["current_values"]["channel_identities"]["yichen"]["nicknames"],
            json!(["channel nickname"])
        );
    }

    #[test]
    fn frozen_existing_person_does_not_require_a_communication_channel() {
        let mut record = relationship_hit_fixture("relative-record", "PID_relative");
        record.channel_identity_index.clear();
        let (identity, frozen) = frozen_relationship_subject_from_record(&record)
            .expect("a saved person is independent of channel bindings");
        assert_eq!(identity, "person:PID_relative");
        assert_eq!(frozen["person_id"], "PID_relative");
        assert_eq!(frozen["revision"], 1);
        assert_eq!(frozen["channel_identity_index"], json!({}));
        assert_eq!(frozen["current_channel_identity_index"], json!({}));
    }

    #[test]
    fn relationship_and_organization_freeze_includes_current_memberships() {
        assert_eq!(
            formal_table_datasets(FormalTaskKind::DailyRelationshipAndOrganization),
            Some(
                &[
                    ("organizations", "social_organizations"),
                    (
                        "organization_memberships",
                        "social_organization_memberships",
                    ),
                ][..]
            )
        );
    }

    #[test]
    fn formal_table_freeze_uses_the_internal_runtime_projection() {
        let source = include_str!("xingshi_formal.rs");
        let body = source
            .split_once("fn freeze_formal_target_materials(")
            .expect("formal table freeze helper")
            .1
            .split_once("fn formal_submit_request(")
            .expect("next formal helper")
            .0;
        assert!(body.contains("freeze_formal_task_targets("));
        assert!(!body.contains("relationship_candidates_for_external_account("));
        assert!(!body.contains("10_000"));
        assert!(
            !body.contains(".query_business("),
            "formal table freeze must not consume the public timestamp projection"
        );
    }

    #[test]
    fn formal_handler_resolves_stable_run_identity_once_per_leased_step() {
        let source = include_str!("xingshi_formal.rs");
        let execute = source
            .split_once("    fn execute(&self, context: &mut JobExecutionContext)")
            .expect("formal handler execute")
            .1
            .split_once("impl<R: Runtime> DesktopFormalJobHandler<R>")
            .expect("formal handler helpers")
            .0;
        assert_eq!(execute.matches("self.run(context)").count(), 1);

        let update_health = source
            .split_once("    fn update_health(")
            .expect("formal health updater")
            .1
            .split_once("    fn clear_current_health(")
            .expect("next formal handler helper")
            .0;
        assert!(!update_health.contains("self.run(context)"));
        assert!(!update_health.contains("DesktopPostgresState"));
        assert!(update_health.contains("current_run_id = Some(run_id.to_owned())"));

        let execute_commit = source
            .split_once("    fn execute_commit(")
            .expect("commit handler")
            .1
            .split_once("    fn execute_backup(")
            .expect("next handler")
            .0;
        assert!(!execute_commit.contains("self.run(context)"));

        let staged_commit = source
            .split_once("fn execute_staged_commit_step<R: Runtime>(")
            .expect("staged commit")
            .1
            .split_once("const REFLECTION_EVIDENCE_BATCH_MAX_BYTES")
            .expect("next staged helper")
            .0;
        assert_eq!(
            staged_commit
                .matches("let run = handler.run(context)?;")
                .count(),
            0
        );
        assert!(staged_commit.contains("observe_failed_formal_commit(result, &run.run_id"));
    }

    #[test]
    fn r20_diagnostic_commit_failure_preserves_the_business_result() {
        let observed_run_ids = RefCell::new(Vec::new());
        let success = observe_failed_formal_commit(
            Ok::<_, FormalExecutionFailure>("committed"),
            "formal-run-success",
            |run_id| observed_run_ids.borrow_mut().push(run_id.to_owned()),
        );
        assert_eq!(success.expect("business success"), "committed");
        assert!(observed_run_ids.borrow().is_empty());

        let failure = observe_failed_formal_commit(
            Err::<(), _>(FormalExecutionFailure::failed(
                "xingshi.formal_barrier_record_failed",
            )),
            "formal-run-failed",
            |run_id| observed_run_ids.borrow_mut().push(run_id.to_owned()),
        )
        .expect_err("business failure");
        assert_eq!(failure.code, "xingshi.formal_barrier_record_failed");
        assert_eq!(&*observed_run_ids.borrow(), &["formal-run-failed"]);
    }

    #[test]
    fn r20_diagnostic_sync_keeps_observation_and_reconcile_times_separate() {
        let source = include_str!("xingshi_formal.rs");
        let sync = source
            .split_once("pub(crate) fn sync_formal_memory_before_conversation(")
            .expect("conversation formal sync")
            .1
            .split_once("#[tauri::command]")
            .expect("next command")
            .0;
        let observation_started = sync
            .find("observation.scope(*observed_at_unix_ms)")
            .expect("diagnostic start clock");
        let reconcile_clock = sync
            .find("let reconcile_now_unix_ms = ipc::unix_time_ms()?;")
            .expect("reconcile clock");
        let reconcile_call = sync
            .find("reconcile_formal_memory_source(")
            .expect("reconcile call");
        assert!(observation_started < reconcile_clock);
        assert!(reconcile_clock < reconcile_call);
        assert!(sync.contains("            reconcile_now_unix_ms,"));
    }

    #[test]
    fn r21_conversation_diagnostics_cannot_add_an_identity_admission_guard() {
        let source = include_str!("xingshi_formal.rs");
        let sync = source
            .split_once("pub(crate) fn sync_formal_memory_before_conversation(")
            .expect("conversation formal sync")
            .1
            .split_once("#[tauri::command]")
            .expect("next command")
            .0;
        let online_operation = sync
            .find("let _operation = state.begin_online_operation()?;")
            .expect("original online-operation fence");
        let authenticated_person = sync
            .find(".authenticated_person_id()?")
            .expect("original authenticated person check");
        let expected_person = sync
            .find("if person_id != expected_person_id")
            .expect("original expected-person check");
        let workspace = sync
            .find("crate::authenticated_workspace_database_key_for_person(app, &person_id)?")
            .expect("original workspace scope check");
        assert!(online_operation < authenticated_person);
        assert!(authenticated_person < expected_person);
        assert!(expected_person < workspace);
        assert!(!sync.contains("authenticated_native_identity_context"));
        assert!(!sync.contains("identity.native_principal_mismatch"));

        let diagnostic_scope = sync
            .split_once("let observation_scope = match beichen.cognition_chain_observation_scope()")
            .expect("fallible diagnostic scope")
            .1
            .split_once("let observation =")
            .expect("diagnostic scope boundary")
            .0;
        assert!(!diagnostic_scope.contains('?'));
        assert!(diagnostic_scope.contains("recorder.record_observation_gap();"));

        let main = include_str!("main.rs");
        let conversation = main
            .split_once("fn beichen_conversation_send(")
            .expect("conversation command")
            .1
            .split_once("fn beichen_conversation")
            .expect("next conversation function")
            .0;
        assert!(conversation.contains("authenticated_native_identity_context()?"));
        assert!(conversation.contains("identity.native_principal_mismatch"));
    }

    #[test]
    fn r21_integrity_projection_is_current_owner_scoped_and_content_free() {
        let source = include_str!("xingshi_formal.rs");
        let projection = source
            .split_once("pub(crate) fn xingshi_formal_integrity_for_authenticated_owner(")
            .expect("integrity projection")
            .1
            .split_once("#[tauri::command]")
            .expect("next command")
            .0;
        assert!(projection.starts_with("\n    app: &AppHandle,\n    run_id: &str,"));
        assert!(!projection.starts_with("\n    app: &AppHandle,\n    person_id:"));
        assert!(!projection.starts_with("\n    app: &AppHandle,\n    workspace_id:"));
        for marker in [
            "let _operation = state.begin_online_operation()?;",
            ".authenticated_person_id()?",
            "authenticated_workspace_database_key_for_person(app, &person_id)?",
            ".filter(|run| run.workspace_id == workspace_id)",
            ".formal_memory_m01_watermark(&workspace_id)",
            ".get_period_head(",
            ".get_commit_receipts_for_run(&run.run_id)",
            ".get_run_source_activation(&run.run_id)",
            ".organizer_schedule_status(&workspace_id, observed_at_unix_ms)",
            "return Err(\"identity.session_changed\")",
        ] {
            assert!(
                projection.contains(marker),
                "missing owner boundary {marker}"
            );
        }
        let dto = source
            .split_once("pub(crate) struct XingshiFormalIntegrityProjection {")
            .expect("integrity DTO")
            .1
            .split_once("\n}")
            .expect("integrity DTO end")
            .0;
        assert!(dto.contains("pub route: Value"));
        assert!(dto.contains("pub commit_receipts: Vec<CommitReceipt>"));
        assert!(dto.contains("pub source_activation: Option<FormalRunSourceActivation>"));
        assert!(dto.contains("pub organizer_marker: OrganizerTaskScheduleStatus"));
        for forbidden in ["workspace_id", "person_id", "result_json", "business_rows"] {
            assert!(
                !dto.contains(forbidden),
                "content/scope leak field {forbidden}"
            );
        }
    }

    #[test]
    fn r22_m01_watermark_projection_is_current_owner_scoped_and_content_free() {
        let source = include_str!("xingshi_formal.rs");
        let projection = source
            .split_once("pub(crate) fn xingshi_m01_watermark_for_authenticated_owner(")
            .expect("M01 watermark projection")
            .1
            .split_once("#[tauri::command]")
            .expect("next command")
            .0;
        for marker in [
            "let _operation = state.begin_online_operation()?;",
            ".authenticated_person_id()?",
            "authenticated_workspace_database_key_for_person(app, &person_id)?",
            ".formal_memory_m01_watermark(&workspace_id)",
            "return Err(\"identity.session_changed\")",
        ] {
            assert!(
                projection.contains(marker),
                "missing M01 owner boundary {marker}"
            );
        }
        assert!(!projection.contains("query_business"));
        assert!(!projection.contains("memory_records"));
        let dto = source
            .split_once("pub(crate) struct XingshiM01WatermarkProjection {")
            .expect("M01 watermark DTO")
            .1
            .split_once("\n}")
            .expect("M01 watermark DTO end")
            .0;
        assert!(dto.contains("pub watermark: u64"));
        for forbidden in ["workspace_id", "person_id", "content", "run_id"] {
            assert!(
                !dto.contains(forbidden),
                "scope/content leak field {forbidden}"
            );
        }
    }

    #[test]
    fn relationship_subject_freeze_keeps_all_people_and_deduplicates_source_actor() {
        let (first_identity, first) = frozen_relationship_subject_from_record(
            &relationship_hit_fixture("relationship-1", "person-1"),
        )
        .expect("first relationship subject");
        let (second_identity, second) = frozen_relationship_subject_from_record(
            &relationship_hit_fixture("relationship-2", "person-2"),
        )
        .expect("second relationship subject");
        let mut source_actor = first.clone();
        source_actor["candidate_id"] = json!("candidate_account-person-1");
        source_actor["names"] = json!(["new-name", "name-person-1"]);

        let mut subjects = BTreeMap::new();
        merge_frozen_relationship_subject(&mut subjects, first_identity.clone(), first)
            .expect("first existing subject");
        merge_frozen_relationship_subject(&mut subjects, second_identity, second)
            .expect("second existing subject");
        merge_frozen_relationship_subject(&mut subjects, first_identity.clone(), source_actor)
            .expect("matching source actor");

        assert_eq!(subjects.len(), 2);
        assert_eq!(
            subjects[&first_identity]["names"],
            json!(["name-person-1", "new-name"])
        );
        assert_eq!(
            subjects[&first_identity]["candidate_id"],
            format!(
                "candidate_existing_{}",
                &sha256_bytes(b"relationship-1")[..32]
            )
        );
    }

    #[test]
    fn backup_active_work_conflict_is_a_terminal_attempt_with_after_condition_retry() {
        for kind in [
            XingshiFormalErrorKind::Conflict,
            XingshiFormalErrorKind::InvalidTransition,
        ] {
            let failure = FormalExecutionFailure::from_backup_error_kind(
                kind,
                "xingshi.formal_backup_test_diagnostic",
            );
            assert_eq!(failure.code, "xingshi.formal_backup_conflict_active_work");
            assert_eq!(failure.step_status, FormalStepStatus::Failed);
            assert_eq!(failure.category, ErrorCategory::Conflict);
            assert_eq!(failure.retryability, Retryability::AfterCondition);
            assert_eq!(failure.retry_after_ms, None);
            assert!(failure.should_finish_formal_step());
        }
    }

    #[test]
    fn supervisor_keeps_receipt_worker_when_a_background_observation_yields() {
        assert!(!formal_supervisor_error_stops_worker(
            "xingshi.formal_memory_write_lease_contended"
        ));
        for error in [
            "beichen.formal_supervisor_busy",
            "beichen.background_request_busy",
            "beichen.llm_role_status_busy",
            "beichen.request_timed_out",
        ] {
            assert!(formal_supervisor_error_is_deferred(error));
            assert!(!formal_supervisor_error_stops_worker(error));
        }
        for error in [
            "xingshi.formal_memory_source_conflict",
            "xingshi.formal_memory_source_integrity_failed",
            "xingshi.formal_memory_ingest_failed",
            "xingshi.formal_quarantined",
            "identity.session_required",
            "beichen.protocol_disconnected",
        ] {
            assert!(formal_supervisor_error_stops_worker(error));
        }
    }

    #[test]
    fn supervisor_panic_diagnostic_keeps_stage_and_safe_bounded_payload() {
        let payload: Box<dyn Any + Send> = Box::new(
            "error retrieving column settings_revision: invalid type; extra diagnostic data"
                .repeat(8),
        );
        let (error_code, blocked_reason) =
            formal_supervisor_panic_diagnostic(Some("runtime_health"), payload.as_ref());
        assert_eq!(
            error_code,
            "xingshi.formal_supervisor_panicked.runtime_health"
        );
        let summary = blocked_reason
            .strip_prefix("xingshi.formal_supervisor_panicked.runtime_health:")
            .expect("stage-prefixed blocked reason");
        assert!(summary.starts_with("error retrieving column settings_revision"));
        assert!(summary.chars().count() <= FORMAL_SUPERVISOR_PANIC_PAYLOAD_MAX_CHARS);

        let sensitive: Box<dyn Any + Send> =
            Box::new("authorization bearer private-value".to_owned());
        assert_eq!(
            formal_supervisor_panic_diagnostic(Some("store_settings"), sensitive.as_ref()),
            (
                "xingshi.formal_supervisor_panicked.store_settings".to_owned(),
                "xingshi.formal_supervisor_panicked.store_settings:payload_redacted".to_owned(),
            )
        );

        let unknown_payload: Box<dyn Any + Send> = Box::new(17_u64);
        assert_eq!(
            formal_supervisor_panic_diagnostic(
                Some("unregistered_stage"),
                unknown_payload.as_ref()
            ),
            (
                "xingshi.formal_supervisor_panicked.unknown".to_owned(),
                "xingshi.formal_supervisor_panicked.unknown:non_string_payload".to_owned(),
            )
        );
    }

    fn row_restore_payload() -> Value {
        json!({
            "backup_id": "backup-2026-08",
            "table_name": "event_records",
            "target_key": {"event_id": "event-1"},
        })
    }

    #[test]
    fn organizer_activity_arms_failover_only_after_owner_probe_confirms_quarantine() {
        let healthy_owner = XingshiBasicStoreProbeResult {
            unit_id: "xingshi_basic_store".to_owned(),
            state: XingshiBasicStoreProbeState::Healthy,
            diagnostic_code: None,
            quarantine_reason: None,
            storage_failure_confirmed: false,
            connection_replacement_available: false,
            observed_at_unix_ms: 1,
        };
        assert_eq!(
            organizer_activity_failure_after_owner_probe(&healthy_owner),
            "xingshi.organizer_activity_record_failed"
        );

        let row_repair = XingshiBasicStoreProbeResult {
            state: XingshiBasicStoreProbeState::NeedsAttention,
            diagnostic_code: Some("xingshi.formal.storage_integrity".to_owned()),
            ..healthy_owner.clone()
        };
        assert_eq!(
            organizer_activity_failure_after_owner_probe(&row_repair),
            "xingshi.organizer_activity_record_failed"
        );

        let confirmed_global_failure = XingshiBasicStoreProbeResult {
            state: XingshiBasicStoreProbeState::Quarantined,
            diagnostic_code: Some("xingshi.formal.storage_database_rejected".to_owned()),
            quarantine_reason: Some("xingshi.formal.storage_database_rejected".to_owned()),
            storage_failure_confirmed: true,
            connection_replacement_available: true,
            ..healthy_owner
        };
        assert_eq!(
            organizer_activity_failure_after_owner_probe(&confirmed_global_failure),
            "xingshi.formal_quarantined"
        );
    }

    #[test]
    fn cognition_recovery_drain_requires_bound_m01_identity_and_resume_cursor() {
        let activation = cognition_recovery_cache_activation(&json!({
            "contract": "beichen.cognition-recovery-cache.v1",
            "state": "draining",
            "active": true,
            "activation_id": "activation-1",
            "replay_resume_after_sequence": 4,
        }))
        .expect("valid status")
        .expect("active cache");
        assert_eq!(activation.replay_resume_after_sequence, 4);

        let page = cognition_recovery_drain_page(
            &json!({
                "contract": "beichen.cognition-recovery-cache.v1",
                "state": "draining",
                "activation_id": "activation-1",
                "expected_watermark": 5,
                "confirmed_through_sequence": 4,
                "replay_resume_after_sequence": 4,
                "entries": [{
                    "sequence": 5,
                    "information_id": "information-5",
                    "final_hash": "a".repeat(64),
                }],
                "next_after_sequence": 5,
                "page_complete": true,
            }),
            "activation-1",
            4,
        )
        .expect("valid bound drain page");
        assert_eq!(page.entries[0].information_id, "information-5");

        assert_eq!(
            cognition_recovery_drain_page(
                &json!({
                    "contract": "beichen.cognition-recovery-cache.v1",
                    "state": "draining",
                    "activation_id": "activation-1",
                    "expected_watermark": 5,
                    "confirmed_through_sequence": 4,
                    "replay_resume_after_sequence": 4,
                    "entries": [{
                        "sequence": 5,
                        "information_id": null,
                        "final_hash": null,
                    }],
                    "next_after_sequence": 5,
                    "page_complete": true,
                }),
                "activation-1",
                4,
            ),
            Err("xingshi.formal.recovery_cache_source_unbound")
        );
    }

    #[test]
    fn recovery_cache_close_waits_for_formal_quarantine_release() {
        let activation = CognitionRecoveryCacheActivation {
            activation_id: "activation-1".to_owned(),
            replay_resume_after_sequence: 0,
        };
        let events = RefCell::new(Vec::new());
        assert_eq!(
            release_formal_before_closing_recovery_cache(
                Some(&activation),
                7,
                "owner-probe-1",
                || {
                    events.borrow_mut().push("formal-release");
                    Err("formal-release-failed")
                },
                |_, _, _| {
                    events.borrow_mut().push("cache-close");
                    Ok(())
                },
            ),
            Err("formal-release-failed")
        );
        assert_eq!(*events.borrow(), ["formal-release"]);

        events.borrow_mut().clear();
        assert_eq!(
            release_formal_before_closing_recovery_cache(
                Some(&activation),
                7,
                "owner-probe-1",
                || {
                    events.borrow_mut().push("formal-release");
                    Ok(())
                },
                |_, _, _| {
                    events.borrow_mut().push("cache-close");
                    Err("cache-close-failed")
                },
            ),
            Err("cache-close-failed")
        );
        assert_eq!(*events.borrow(), ["formal-release", "cache-close"]);

        events.borrow_mut().clear();
        release_formal_before_closing_recovery_cache(
            Some(&activation),
            7,
            "owner-probe-1",
            || {
                events.borrow_mut().push("formal-release");
                Ok(())
            },
            |_, _, _| {
                events.borrow_mut().push("cache-close");
                Ok(())
            },
        )
        .expect("released formal store permits the cache to close");
        assert_eq!(*events.borrow(), ["formal-release", "cache-close"]);
    }

    #[test]
    fn basic_store_recovery_settlement_precedes_replay_and_worker_restart() {
        let source = include_str!("xingshi_formal.rs");
        let recovery = source
            .split_once("fn recover_basic_store_after_admission(")
            .expect("expected a value in test basic store recovery settlement precedes replay and worker restart")
            .1
            .split_once("#[tauri::command]")
            .expect("expected a value in test basic store recovery settlement precedes replay and worker restart")
            .0;
        let stopped = recovery
            .find("state.enter_offline_recovery_with_policy(")
            .expect("expected a value in test basic store recovery settlement precedes replay and worker restart");
        let settled = recovery
            .find(".settle_unfinished_formal_jobs_after_offline_repair(")
            .expect("expected a value in test basic store recovery settlement precedes replay and worker restart");
        let cancelled = recovery
            .find("cancel_settled_recovery_model_runs(")
            .expect("expected a value in test basic store recovery settlement precedes replay and worker restart");
        let replayed = recovery
            .find("stabilize_recovery_cache_and_formal_memory(")
            .expect("expected a value in test basic store recovery settlement precedes replay and worker restart");
        let restarted = recovery
            .find("state.exit_offline_recovery_and_restart(")
            .expect("expected a value in test basic store recovery settlement precedes replay and worker restart");
        assert!(
            stopped < settled
                && settled < cancelled
                && cancelled < replayed
                && replayed < restarted
        );
        let failed = recovery
            .split_once("Err(error) => {")
            .expect("expected a value in test basic store recovery settlement precedes replay and worker restart")
            .1
            .split_once("return Err(error);")
            .expect("expected a value in test basic store recovery settlement precedes replay and worker restart")
            .0;
        assert!(failed.contains("exit_failed_basic_store_recovery"));
        assert!(!failed.contains("exit_offline_recovery_and_restart"));
        assert!(recovery.contains("Some(&owner)"));
        assert!(recovery.contains("attempt.owner.as_ref()"));
        let admission = source
            .split_once("fn enter_offline_recovery_with_policy(")
            .expect("expected a value in test basic store recovery settlement precedes replay and worker restart")
            .1
            .split_once("fn enter_offline_recovery_locked(")
            .expect("expected a value in test basic store recovery settlement precedes replay and worker restart")
            .0;
        assert!(
            admission.find("offline_recovery_transition").expect("expected a value in test basic store recovery settlement precedes replay and worker restart")
                < admission.find("ensure_basic_store_recovery_owner").expect("expected a value in test basic store recovery settlement precedes replay and worker restart")
        );
        assert!(
            admission.find("ensure_basic_store_recovery_owner").expect("expected a value in test basic store recovery settlement precedes replay and worker restart")
                < admission
                    .find("self.enter_offline_recovery_locked")
                    .expect("expected a value in test basic store recovery settlement precedes replay and worker restart")
        );
    }

    #[test]
    fn basic_store_early_recovery_failure_never_restarts_unsettled_work() {
        let (artifacts, root) = test_artifact_store();
        drop(artifacts);
        let state = DesktopXingshiFormalState::new(root.join("formal")).expect("expected a value in test basic store early recovery failure never restarts unsettled work");
        state.offline_recovery_active.store(true, Ordering::Release);
        state
            .offline_recovery_generation
            .store(7, Ordering::Release);
        state
            .abort_offline_recovery_with_restart(7, false, || {
                panic!("basic-store early failure must not restart")
            })
            .expect("expected a value in test basic store early recovery failure never restarts unsettled work");
        assert!(!state.offline_recovery_active());
        assert!(state.supervisor_shutdown.load(Ordering::Acquire));
        assert!(!state.inner.lock().expect("expected a value in test basic store early recovery failure never restarts unsettled work").health.runtime_ready);
        assert!(
            state.ensure_online().is_ok(),
            "diagnosis and an explicit retry remain available"
        );
        drop(state);
        fs::remove_dir_all(root).expect("expected a value in test basic store early recovery failure never restarts unsettled work");
    }

    #[test]
    fn basic_store_recovery_admission_is_single_flight_and_releases_on_drop() {
        let inflight = Arc::new(AtomicBool::new(false));
        let guard = BasicStoreRecoveryGuard::claim(&inflight).expect("first recovery");
        assert_eq!(
            BasicStoreRecoveryGuard::claim(&inflight).err(),
            Some("xingshi.formal.basic_store.recovery_in_progress")
        );
        assert!(inflight.load(Ordering::Acquire));
        drop(guard);
        let retried = BasicStoreRecoveryGuard::claim(&inflight).expect("retry after completion");
        drop(retried);
        assert!(!inflight.load(Ordering::Acquire));
    }

    #[test]
    fn basic_store_async_completion_releases_admission_after_terminal_evidence() {
        let source = include_str!("xingshi_formal.rs");
        let worker = source
            .split_once("fn recover_basic_store(")
            .expect("asynchronous recovery gateway")
            .1
            .split_once("fn ensure_basic_store_host_scope(")
            .expect("gateway boundary")
            .0;
        let saved = worker
            .find(".save_json(&evidence)")
            .expect("terminal evidence");
        let released = worker.find("drop(_guard)").expect("admission release");
        let notified = worker
            .find(".enqueue_terminal_notice(notice)")
            .expect("completion notification");
        assert!(saved < released && released < notified);
        let reserved = worker
            .find(".reserve_repair(")
            .expect("durable operation reservation");
        assert!(reserved < worker.find(".spawn(move ||").expect("asynchronous effects"));
        let artifact_failed = worker.find("evidence[\"evidence_error_code\"]").expect("expected a value in test basic store async completion releases admission after terminal evidence");
        assert!(artifact_failed < released && released < notified);
        assert!(!worker[artifact_failed..released].contains("return"));
        assert!(worker.contains("owner: Some(owner)"));
    }

    #[test]
    #[ignore = "requires the prepared PostgreSQL Windows runtime"]
    fn xingshi_notice_source_query_preserves_exact_failed_generation() {
        use yichen_postgres_runtime::{
            BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
            PostgresProcessManager, WorkspaceDatabaseKey,
        };

        let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
        let base = std::env::temp_dir().canonicalize().expect("expected a value in test xingshi notice source query preserves exact failed generation");
        let root = base.join(format!(
            "yichen-notice-query-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("expected a value in test xingshi notice source query preserves exact failed generation")
                .as_nanos()
        ));
        fs::create_dir(&root).expect("expected a value in test xingshi notice source query preserves exact failed generation");
        let root = root.canonicalize().expect("expected a value in test xingshi notice source query preserves exact failed generation");
        let cluster = root.join("cluster");
        let credential = BootstrapCredential::from_secret("c".repeat(64)).expect("expected a value in test xingshi notice source query preserves exact failed generation");
        PostgresClusterInitializer::new(&runtime, &cluster)
            .expect("expected a value in test xingshi notice source query preserves exact failed generation")
            .initialize(&credential)
            .expect("expected a value in test xingshi notice source query preserves exact failed generation");
        let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("expected a value in test xingshi notice source query preserves exact failed generation");
        manager.start().expect("expected a value in test xingshi notice source query preserves exact failed generation");
        let catalog = manager.database_catalog().expect("expected a value in test xingshi notice source query preserves exact failed generation");
        let key = WorkspaceDatabaseKey::new("c".repeat(32)).expect("expected a value in test xingshi notice source query preserves exact failed generation");
        let target = DatabaseTarget::workspace(&key);
        catalog.ensure_workspace_database(&key).expect("expected a value in test xingshi notice source query preserves exact failed generation");
        let mut writer = catalog.connect(&target).expect("expected a value in test xingshi notice source query preserves exact failed generation");
        // This fixture proves the actual host query against PostgreSQL. Only the
        // projected source columns are needed; no business records are mutated.
        writer.batch_execute(
            "CREATE SCHEMA yichen_jobs; CREATE SCHEMA yichen_xingshi;
             CREATE TABLE yichen_jobs.queue (job_id text, workspace_id text, state text, revision bigint);
             CREATE TABLE yichen_xingshi.formal_runs (job_id text, workspace_id text, status text);
             INSERT INTO yichen_jobs.queue VALUES
               ('live','w','failed',7), ('pending-formal','w','failed',2),
               ('cancelled','w','cancelled',3), ('other','other','failed',1),
               ('completed-formal','w','failed',4);
             INSERT INTO yichen_xingshi.formal_runs VALUES
               ('live','w','failed'), ('pending-formal','w','pending'),
               ('cancelled','w','cancelled'), ('other','other','failed'),
               ('completed-formal','w','completed');"
        ).expect("expected a value in test xingshi notice source query preserves exact failed generation");
        let probe = PostgresFormalScheduleProbe::new(catalog.connect(&target).expect("expected a value in test xingshi notice source query preserves exact failed generation"));
        let sources = [
            "live:6",
            "live:7",
            "pending-formal:2",
            "cancelled:3",
            "other:1",
            "completed-formal:4",
        ]
        .map(str::to_owned);
        assert_eq!(
            probe.failed_notice_sources("w", &sources).expect("expected a value in test xingshi notice source query preserves exact failed generation"),
            BTreeSet::from(["live:7".to_owned(), "pending-formal:2".to_owned()])
        );
        writer
            .execute(
                "UPDATE yichen_jobs.queue SET revision=8 WHERE job_id='live'",
                &[],
            )
            .expect("expected a value in test xingshi notice source query preserves exact failed generation");
        assert_eq!(
            probe.failed_notice_sources("w", &sources).expect("expected a value in test xingshi notice source query preserves exact failed generation"),
            BTreeSet::from(["pending-formal:2".to_owned()])
        );
        writer
            .batch_execute("DROP TABLE yichen_jobs.queue")
            .expect("expected a value in test xingshi notice source query preserves exact failed generation");
        assert_eq!(
            probe.failed_notice_sources("w", &sources).expect_err("expected an error in test xingshi notice source query preserves exact failed generation"),
            "xingshi.notice_source_query_unavailable"
        );
        drop(probe);
        drop(writer);
        manager
            .stop(yichen_runtime::StopReason::ApplicationShutdown)
            .expect("expected a value in test xingshi notice source query preserves exact failed generation");
        drop(manager);
        assert_eq!(root.parent(), Some(base.as_path()));
        assert!(
            root.file_name()
                .expect("expected a value in test xingshi notice source query preserves exact failed generation")
                .to_string_lossy()
                .starts_with("yichen-notice-query-")
        );
        fs::remove_dir_all(root).expect("expected a value in test xingshi notice source query preserves exact failed generation");
    }

    #[test]
    fn xingshi_notice_reports_terminal_preflight_without_a_model_run() {
        let run = test_run();
        let owner = BasicStoreRecoveryOwner {
            person_id: "owner".to_owned(),
            personal_workspace_id: "personal-workspace".to_owned(),
            database_workspace_id: run.workspace_id.clone(),
        };
        let mut job = yichen_xingshi_runtime::build_formal_job(
            &run,
            ipc::fresh_trace().expect("expected a value in test xingshi notice reports terminal preflight without a model run"),
            &owner.person_id,
        )
        .expect("expected a value in test xingshi notice reports terminal preflight without a model run");
        assert!(formal_terminal_failure_notice(&run, &job, &owner).is_err());
        job.state = JobState::Failed;
        job.revision = 2;
        let notice = formal_terminal_failure_notice(&run, &job, &owner).expect("expected a value in test xingshi notice reports terminal preflight without a model run");
        assert_eq!(notice.kind, "formal_failed");
        assert_eq!(notice.workspace_id, owner.personal_workspace_id);
        assert_eq!(notice.data["queue_state"], "failed");
        assert!(notice.data.get("job_ref").is_none());
        assert!(notice.data.get("beichen_run_id").is_none());
        job.created_by = "other-owner".to_owned();
        assert!(formal_terminal_failure_notice(&run, &job, &owner).is_err());
        let scan = include_str!("xingshi_formal.rs")
            .split_once("fn incomplete_runs(")
            .expect("expected a value in test xingshi notice reports terminal preflight without a model run")
            .1;
        assert!(scan.contains("AND run_id > $2"));
        assert!(scan.contains("ORDER BY run_id"));
    }

    #[test]
    fn unavailable_basic_store_probe_does_not_authorize_connection_replacement() {
        for code in [
            "resource.database_index.admission_busy",
            "postgres.runtime_unavailable",
            "xingshi.offline_recovery_active",
            "xingshi.formal.basic_store.settings_missing",
        ] {
            let probe = unavailable_basic_store_probe(code, 123);
            assert_eq!(probe.state, XingshiBasicStoreProbeState::NeedsAttention);
            assert_eq!(probe.diagnostic_code.as_deref(), Some(code));
            assert_eq!(probe.quarantine_reason, None);
            assert!(!probe.storage_failure_confirmed);
            assert!(!probe.connection_replacement_available);
            assert_eq!(probe.observed_at_unix_ms, 123);
            assert_eq!(
                basic_store_connection_replacement_required(&probe, None),
                Err("xingshi.formal.basic_store.guided_repair_required")
            );
        }
    }

    #[test]
    fn basic_store_probe_command_only_uses_read_only_admission_and_observation() {
        let source = include_str!("xingshi_formal.rs");
        let command = source
            .split_once("pub(crate) fn xingshi_formal_basic_store_probe(")
            .expect("probe command")
            .1
            .split_once("#[tauri::command]")
            .expect("next command")
            .0;
        assert!(command.contains("authenticated_resource_store_if_ready"));
        assert!(command.contains(
            "observe_basic_store_with_mode(&postgres, &workspace_id, observed_at_unix_ms, true)"
        ));
        assert!(!command.contains("ensure_authenticated_resource_store"));
        assert!(!command.contains("verify_owner_connection_roundtrip"));
        assert!(!command.contains("activate_person"));
        let readonly_store = source
            .split_once("let observed_store = if read_only {")
            .expect("read-only store selection")
            .1
            .split_once("} else {")
            .expect("mutating owner selection")
            .0;
        assert!(readonly_store.contains("xingshi_formal_if_initialized()"));
        assert!(!readonly_store.contains("xingshi_formal()"));
    }

    #[test]
    fn healthy_store_resumes_only_an_active_recovery_cache() {
        let healthy = XingshiBasicStoreProbeResult {
            unit_id: "xingshi_basic_store".to_owned(),
            state: XingshiBasicStoreProbeState::Healthy,
            diagnostic_code: None,
            quarantine_reason: None,
            storage_failure_confirmed: false,
            connection_replacement_available: false,
            observed_at_unix_ms: 1,
        };
        let active = CognitionRecoveryCacheActivation {
            activation_id: "activation-1".to_owned(),
            replay_resume_after_sequence: 7,
        };
        assert_eq!(
            basic_store_connection_replacement_required(&healthy, Some(&active)),
            Ok(false)
        );
        assert_eq!(
            basic_store_connection_replacement_required(&healthy, None),
            Err("xingshi.formal.basic_store.recovery_not_required")
        );

        let quarantined = XingshiBasicStoreProbeResult {
            state: XingshiBasicStoreProbeState::Quarantined,
            diagnostic_code: Some("xingshi.formal.storage_connection_closed".to_owned()),
            quarantine_reason: Some("xingshi.formal.storage_connection_closed".to_owned()),
            storage_failure_confirmed: true,
            connection_replacement_available: true,
            ..healthy.clone()
        };
        assert_eq!(
            basic_store_connection_replacement_required(&quarantined, Some(&active)),
            Ok(true)
        );
    }

    #[test]
    fn row_restore_host_request_rejects_unknown_fields_and_forged_scope() {
        assert!(parse_row_restore_request(row_restore_payload()).is_ok());
        let mut unknown = row_restore_payload();
        unknown["sql"] = json!("DELETE FROM event_records");
        assert_eq!(
            parse_row_restore_request(unknown),
            Err("xingshi.formal.row_restore_invalid_request")
        );

        assert!(formal_host_scope_matches(
            "person-1",
            "workspace-ui-1",
            "person-1",
            "workspace-ui-1",
        ));
        assert!(!formal_host_scope_matches(
            "person-1",
            "workspace-ui-1",
            "person-1",
            "workspace-db-1",
        ));
    }

    #[test]
    fn task_bound_cognition_gateway_maps_validated_personal_scope_to_database_scope() {
        let source = include_str!("xingshi_formal.rs");
        let body = source
            .split_once("fn prepare_task_bound_cognition(")
            .expect("task-bound cognition gateway")
            .1
            .split_once("fn record_organizer_activity(")
            .expect("next host gateway method")
            .0;
        assert!(body.contains("personal_workspace_id: &str"));
        let personal_scope_check = body
            .find("self.recovery_workspace_scope(actor_id)? != personal_workspace_id")
            .expect("personal workspace scope check");
        let database_scope_mapping = body
            .find("crate::authenticated_workspace_database_key_for_person(&self.app, actor_id)?")
            .expect("authenticated database workspace mapping");
        let cognition_query = body
            .find(".prepare_task_bound_cognition_workspace(")
            .expect("cognition query");
        assert!(personal_scope_check < database_scope_mapping);
        assert!(database_scope_mapping < cognition_query);
        assert!(body[cognition_query..].contains("&database_workspace_id"));
    }

    #[test]
    fn row_restore_admission_and_failure_codes_keep_manual_boundaries() {
        assert_eq!(
            map_row_restore_admission_error("xingshi.offline_recovery_active"),
            "xingshi.formal.row_restore_offline_recovery_active"
        );
        assert_eq!(
            map_row_restore_admission_error("xingshi.formal_state_unavailable"),
            "xingshi.formal.row_restore_busy"
        );
        assert_eq!(ensure_row_restore_permission(true), Ok(()));
        assert_eq!(
            ensure_row_restore_permission(false),
            Err("xingshi.formal.row_restore_permission_denied")
        );
        assert_eq!(
            map_row_restore_error_kind(XingshiFormalErrorKind::Conflict),
            "xingshi.formal.row_restore_conflict"
        );
        assert_eq!(
            map_row_restore_error_kind(XingshiFormalErrorKind::StorageIntegrity),
            "xingshi.formal.row_restore_integrity_failed"
        );
    }

    #[test]
    fn related_relationship_snapshot_freezes_authoritative_and_audit_fields() {
        let snapshot = yichen_xingshi_runtime::RuntimeRelationshipHit {
            record_id: "PID_00000000000000000000000001".to_owned(),
            person_id: "PID_00000000000000000000000001".to_owned(),
            objective_identity_attributes: BTreeMap::from([(
                "real_name".to_owned(),
                "小明".to_owned(),
            )]),
            channel_identity_index: BTreeMap::from([("qq".to_owned(), "xiaoming".to_owned())]),
            channel_identities: Default::default(),
            objective_relationships: vec!["朋友".to_owned()],
            subjective_relationships: vec!["可靠".to_owned()],
            subjective_affinity: 75,
            knowledge_and_experiences: vec!["共同完成审查".to_owned()],
            long_term_summary: "长期摘要".to_owned(),
            temporary_notes: Some("最近交流顺畅".to_owned()),
            person_relationships: vec![json!({
                "target_person_id": "PID_00000000000000000000000002",
                "relation_labels": ["同事"],
                "source_refs": ["source-1"]
            })],
            permission_group_id: "unassigned".to_owned(),
            occurred_week: "2026-W35".to_owned(),
            revision: 2,
        };
        let value = serde_json::to_value(snapshot).expect("snapshot json");
        assert_eq!(value["person_id"], "PID_00000000000000000000000001");
        assert_eq!(value["objective_relationships"], json!(["朋友"]));
        assert_eq!(
            value["person_relationships"][0]["relation_labels"],
            json!(["同事"])
        );
        assert_eq!(value["permission_group_id"], "unassigned");
        assert_eq!(value["occurred_week"], "2026-W35");
    }

    pub(super) fn test_run() -> FormalRunRecord {
        FormalRunRecord {
            run_id: "run-1".to_owned(),
            job_id: "job-1".to_owned(),
            workspace_id: "workspace-1".to_owned(),
            task_kind: FormalTaskKind::WeeklyJournal,
            period_key: "2026-W30".to_owned(),
            generation: 1,
            supersedes_run_id: None,
            supersession_kind: None,
            trigger_kind: "manual".to_owned(),
            status: FormalRunStatus::Running,
            timezone_name: "Asia/Hong_Kong".to_owned(),
            window_start_unix_ms: 1,
            window_end_exclusive_unix_ms: 2,
            graph_id: "default-memory".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: json!({
                "channel_id": "test",
                "model_id": "controlled",
                "generation": 1,
            }),
            source_manifest_sha256: Some("c".repeat(64)),
            source_selection: None,
            source_fingerprint_sha256: Some("d".repeat(64)),
            error_code: None,
            revision: 1,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        }
    }

    #[test]
    fn business_node_dispatch_accepts_only_canonical_autonomous_steps() {
        for (task_kind, step_id, sidecar_step_kind, formal_step_kind) in [
            (
                FormalTaskKind::DailyEvent,
                "03-daily-event",
                SidecarFormalStepKind::DailyEvent,
                FormalStepKind::DailyEvent,
            ),
            (
                FormalTaskKind::DailyCognitionAndTemporaryKnowledge,
                "03-daily-cognition-and-temporary-knowledge",
                SidecarFormalStepKind::DailyCognitionAndTemporaryKnowledge,
                FormalStepKind::DailyCognitionAndTemporaryKnowledge,
            ),
            (
                FormalTaskKind::DailyRelationshipAndOrganization,
                "03-daily-relationship-and-organization",
                SidecarFormalStepKind::DailyRelationshipAndOrganization,
                FormalStepKind::DailyRelationshipAndOrganization,
            ),
            (
                FormalTaskKind::WeeklyJournal,
                "03-weekly-journal-write",
                SidecarFormalStepKind::WeeklyJournalWrite,
                FormalStepKind::WeeklyJournalWrite,
            ),
            (
                FormalTaskKind::MonthlyJournal,
                "03-monthly-journal-write",
                SidecarFormalStepKind::MonthlyJournalWrite,
                FormalStepKind::MonthlyJournalWrite,
            ),
            (
                FormalTaskKind::YearlyJournal,
                "03-yearly-journal-write",
                SidecarFormalStepKind::YearlyJournalWrite,
                FormalStepKind::YearlyJournalWrite,
            ),
        ] {
            let mut run = test_run();
            run.task_kind = task_kind;
            let config = business_node_config(&run, step_id).expect("canonical business node");
            assert_eq!(config.sidecar_step_kind, sidecar_step_kind);
            assert_eq!(config.formal_step_kind, formal_step_kind);
        }
        let mut run = test_run();
        run.task_kind = FormalTaskKind::DailyCognitionAndTemporaryKnowledge;
        assert!(business_node_config(&run, "04-daily-cognition-and-temporary-knowledge").is_err());
        run.task_kind = FormalTaskKind::WeeklyJournal;
        assert!(business_node_config(&run, "06-weekly-branch-cognition").is_err());
    }

    #[test]
    fn autonomous_business_path_submits_the_full_source_once_without_host_fanout() {
        let source = include_str!("xingshi_formal.rs");
        let body = source
            .split_once("fn execute_autonomous_business_node_step")
            .expect("autonomous business helper")
            .1
            .split_once("fn execute_business_node_step")
            .expect("next business helper")
            .0;

        assert_eq!(body.matches("formal_submit_request(").count(), 1);
        assert_eq!(body.matches("run_formal_model_step(").count(), 1);
        assert!(body.contains("source.batch_refs.clone()"));
        for forbidden in [
            "ensure_prior_analysis_bundle",
            "source_batch_groups",
            "prepare_cognition_corpus_and_comparison_receipt",
            "load_related_relationship_inputs",
            "request.related_relationship_bundles",
        ] {
            assert!(
                !body.contains(forbidden),
                "autonomous path reintroduced host fanout through {forbidden}"
            );
        }
    }

    #[test]
    fn formal_memory_source_page_accepts_only_durable_experience_entries() {
        let response = json!({
            "schema_version": 1,
            "source": "m01_experience_journal",
            "page": {
                "schema_version": "1.0",
                "items": [{
                    "sequence": 1,
                    "content_hash": "a".repeat(64),
                    "envelope": {
                        "content": {
                            "inline_snapshot": {
                                "information_id": "information-1",
                                "final_hash": "b".repeat(64)
                            }
                        }
                    }
                }],
                "cursor": 0,
                "next_cursor": 1,
                "has_more": false,
                "high_watermark": 1
            }
        });
        let (request, has_more) = formal_memory_m01_page_request_from_sidecar(
            "workspace-1",
            "lease-1",
            0,
            response,
            1_777_249_600_000,
        )
        .expect("valid page");
        assert!(!has_more);
        assert_eq!(request.entries.len(), 1);
        assert_eq!(request.entries[0].origin_m01_seq, 1);
        assert_eq!(request.entries[0].information_id, "information-1");

        let damaged = json!({
            "schema_version": 1,
            "source": "m01_experience_journal",
            "page": {
                "schema_version": "1.0",
                "items": [{ "sequence": 1, "error_code": "damaged" }],
                "cursor": 0,
                "next_cursor": 1,
                "has_more": false,
                "high_watermark": 1
            }
        });
        assert!(
            formal_memory_m01_page_request_from_sidecar(
                "workspace-1",
                "lease-1",
                0,
                damaged,
                1_777_249_600_000,
            )
            .is_err()
        );
    }

    #[test]
    fn organizer_due_times_follow_the_approved_daily_and_periodic_schedule() {
        let timezone = parse_iana_timezone("Asia/Hong_Kong").expect("timezone");
        let created_at = local_date_time_hm_ms(
            NaiveDate::from_ymd_opt(2025, 1, 1).expect("created date"),
            0,
            0,
            timezone,
        )
        .expect("created time");
        let now = local_date_time_hm_ms(
            NaiveDate::from_ymd_opt(2026, 1, 12).expect("now date"),
            0,
            30,
            timezone,
        )
        .expect("now time");
        let due =
            organizer_due_periods_since(created_at, now, "Asia/Hong_Kong").expect("due periods");

        let day_end = NaiveDate::from_ymd_opt(2025, 1, 2).expect("daily end");
        for (task_kind, minute) in [
            (OrganizerTaskKind::DailyEvent, 5),
            (OrganizerTaskKind::DailyCognitionAndTemporaryKnowledge, 5),
            (OrganizerTaskKind::DailyRelationshipAndOrganization, 5),
        ] {
            let item = due
                .iter()
                .find(|item| item.task_kind == task_kind && item.period_key == "2025-01-01")
                .expect("daily period");
            assert_eq!(
                item.due_at_unix_ms,
                local_date_time_hm_ms(day_end, 0, minute, timezone).expect("daily due")
            );
        }

        for (task_kind, minute) in [
            (OrganizerTaskKind::Weekly, 10),
            (OrganizerTaskKind::Monthly, 20),
            (OrganizerTaskKind::Yearly, 30),
        ] {
            let item = due
                .iter()
                .find(|item| item.task_kind == task_kind)
                .expect("periodic period");
            assert_eq!(
                item.due_at_unix_ms,
                local_date_time_hm_ms(
                    utc_ms_to_local(item.cutoff_end_unix_ms, timezone)
                        .expect("periodic cutoff")
                        .date_naive(),
                    0,
                    minute,
                    timezone,
                )
                .expect("periodic due")
            );
        }

        let shared_daily_weekly_cutoff = local_date_time_hm_ms(
            NaiveDate::from_ymd_opt(2025, 1, 13).expect("shared cutoff"),
            0,
            0,
            timezone,
        )
        .expect("shared cutoff timestamp");
        assert_eq!(
            due.iter()
                .filter(|item| item.cutoff_end_unix_ms == shared_daily_weekly_cutoff)
                .map(|item| item.task_kind)
                .collect::<Vec<_>>(),
            vec![
                OrganizerTaskKind::DailyEvent,
                OrganizerTaskKind::DailyCognitionAndTemporaryKnowledge,
                OrganizerTaskKind::DailyRelationshipAndOrganization,
                OrganizerTaskKind::Weekly,
            ]
        );

        let backup = due
            .iter()
            .find(|item| item.task_kind == OrganizerTaskKind::MonthlyBackup)
            .expect("monthly backup");
        let backup_date = utc_ms_to_local(backup.cutoff_end_unix_ms, timezone)
            .expect("backup cutoff")
            .date_naive()
            + ChronoDuration::days(1);
        assert_eq!(
            backup.due_at_unix_ms,
            local_date_time_hm_ms(backup_date, 2, 0, timezone).expect("backup due")
        );
    }

    #[test]
    fn organizer_reconciliation_cursor_reaches_due_periods_beyond_first_batch() {
        let timezone = parse_iana_timezone("Asia/Hong_Kong").expect("timezone");
        let created_at = local_date_time_hm_ms(
            NaiveDate::from_ymd_opt(2020, 1, 1).expect("created date"),
            0,
            0,
            timezone,
        )
        .expect("created time");
        let now = local_date_time_hm_ms(
            NaiveDate::from_ymd_opt(2026, 8, 27).expect("now date"),
            12,
            0,
            timezone,
        )
        .expect("now time");
        let due =
            organizer_due_periods_since(created_at, now, "Asia/Hong_Kong").expect("due periods");
        assert!(due.len() > ORGANIZER_PLAN_CATCH_UP_LIMIT);

        let mut cursor: Option<OrganizerPlanRecord> = None;
        let mut visited = 0_usize;
        let mut rounds = 0_usize;
        loop {
            let batch = organizer_due_batch_after_plan_for_lane(
                &due,
                cursor.as_ref(),
                true,
                ORGANIZER_PLAN_CATCH_UP_LIMIT,
            );
            let Some(last) = batch.last().copied() else {
                break;
            };
            visited += batch.len();
            rounds += 1;
            cursor = Some(OrganizerPlanRecord {
                plan_id: organizer_plan_id("workspace-test", last.task_kind, &last.period_key),
                workspace_id: "workspace-test".to_owned(),
                task_kind: last.task_kind,
                period_key: last.period_key.clone(),
                cutoff_end_unix_ms: last.cutoff_end_unix_ms,
                due_at_unix_ms: last.due_at_unix_ms,
                priority: last.task_kind.priority(),
                status: OrganizerPlanStatus::Pending,
                claimed_by: None,
                lease_id: None,
                lease_expires_at_unix_ms: None,
                error_code: None,
                created_at_unix_ms: now,
                updated_at_unix_ms: now,
            });
        }
        assert!(rounds > 1);
        assert_eq!(
            visited,
            due.iter()
                .filter(|item| item.task_kind.requires_model())
                .count()
        );
    }

    #[test]
    fn organizer_reconciliation_cursors_are_isolated_by_model_and_maintenance_lane() {
        let due = vec![
            DueOrganizerPeriod {
                task_kind: OrganizerTaskKind::DailyEvent,
                period_key: "2026-08-26".to_owned(),
                cutoff_end_unix_ms: 100,
                due_at_unix_ms: 110,
            },
            DueOrganizerPeriod {
                task_kind: OrganizerTaskKind::MonthlyBackup,
                period_key: "2026-07".to_owned(),
                cutoff_end_unix_ms: 200,
                due_at_unix_ms: 210,
            },
            DueOrganizerPeriod {
                task_kind: OrganizerTaskKind::DailyEvent,
                period_key: "2026-08-27".to_owned(),
                cutoff_end_unix_ms: 300,
                due_at_unix_ms: 310,
            },
        ];
        let backup_cursor = OrganizerPlanRecord {
            plan_id: "backup-plan".to_owned(),
            workspace_id: "workspace-test".to_owned(),
            task_kind: OrganizerTaskKind::MonthlyBackup,
            period_key: "2026-07".to_owned(),
            cutoff_end_unix_ms: 200,
            due_at_unix_ms: 210,
            priority: OrganizerTaskKind::MonthlyBackup.priority(),
            status: OrganizerPlanStatus::Failed,
            claimed_by: None,
            lease_id: None,
            lease_expires_at_unix_ms: None,
            error_code: Some("backup-failed".to_owned()),
            created_at_unix_ms: 210,
            updated_at_unix_ms: 210,
        };

        assert_eq!(
            organizer_due_batch_after_plan_for_lane(&due, None, true, 10)
                .into_iter()
                .map(|item| item.period_key.as_str())
                .collect::<Vec<_>>(),
            vec!["2026-08-26", "2026-08-27"]
        );
        assert!(
            organizer_due_batch_after_plan_for_lane(&due, Some(&backup_cursor), false, 10)
                .is_empty()
        );
        assert_eq!(
            organizer_due_batch_after_plan_for_lane(&due, None, false, 10)
                .into_iter()
                .map(|item| item.period_key.as_str())
                .collect::<Vec<_>>(),
            vec!["2026-07"]
        );
    }

    #[test]
    fn notebook_backup_receipt_binds_chain_and_segment_count() {
        fn seal(response: &mut XingshiFormalNotebookBackupResponse) {
            let mut unsigned = serde_json::to_value(&*response).expect("serialize receipt");
            unsigned
                .as_object_mut()
                .expect("receipt object")
                .remove("receipt_sha256");
            response.receipt_sha256 =
                canonical_value_sha256(&unsigned).expect("canonical receipt hash");
        }

        let request = XingshiFormalNotebookBackupRequest {
            schema_version: 1,
            run_id: "run-1".to_owned(),
            workspace_id: "workspace-1".to_owned(),
            period_key: "2026-08".to_owned(),
            postgres_manifest_sha256: "a".repeat(64),
        };
        let mut response = XingshiFormalNotebookBackupResponse {
            schema_version: 1,
            run_id: request.run_id.clone(),
            workspace_id: request.workspace_id.clone(),
            period_key: request.period_key.clone(),
            postgres_manifest_sha256: request.postgres_manifest_sha256.clone(),
            verified: true,
            status: XingshiFormalNotebookBackupStatus::Completed,
            target_id: "notebook-1".to_owned(),
            from_change_seq: 1,
            to_change_seq: 1,
            entry_count: 1,
            chain_sha256: "b".repeat(64),
            segment_count: 1,
            segment_file: Some("segment.json".to_owned()),
            segment_sha256: Some("c".repeat(64)),
            manifest_file: Some("manifest.json".to_owned()),
            manifest_sha256: Some("d".repeat(64)),
            receipt_sha256: String::new(),
        };
        seal(&mut response);
        validate_notebook_backup_response(&request, &response).expect("valid chain receipt");

        let original_receipt_sha256 = response.receipt_sha256.clone();
        let mut different_chain = response.clone();
        different_chain.chain_sha256 = "e".repeat(64);
        seal(&mut different_chain);
        assert_ne!(different_chain.receipt_sha256, original_receipt_sha256);
        validate_notebook_backup_response(&request, &different_chain)
            .expect("chain is covered by the canonical notebook receipt");

        let mut missing_chain_segment = response.clone();
        missing_chain_segment.segment_count = 0;
        seal(&mut missing_chain_segment);
        assert!(validate_notebook_backup_response(&request, &missing_chain_segment).is_err());
    }

    #[test]
    fn weekly_journal_binding_uses_iso_period_key_across_calendar_year_boundary() {
        let window = period_window(FormalTaskKind::WeeklyJournal, "2025-W01", "Asia/Hong_Kong")
            .expect("cross-year weekly window");
        let mut run = test_run();
        run.period_key = "2025-W01".to_owned();
        run.window_start_unix_ms = window.start_unix_ms;
        run.window_end_exclusive_unix_ms = window.end_exclusive_unix_ms;
        let (kind, journal_id, start, end) =
            expected_journal_binding(&run).expect("cross-year weekly journal binding");
        assert_eq!(kind, JournalKind::Weekly);
        assert_eq!(journal_id, "2025-W01");
        assert_eq!(start, "2024-12-30");
        assert_eq!(end, "2025-01-05");
    }

    #[test]
    fn dynamic_node_bindings_accept_addition_and_removal_but_reject_invalid_routes() {
        let mut bindings = vec![SidecarFormalNodeBinding {
            node_id: "dynamic_preflight".to_owned(),
            executor: "desktop_host".to_owned(),
            operation: "xingshi.formal.preflight".to_owned(),
            step_kind: None,
            runtime_ready: true,
        }];
        assert!(formal_node_bindings_are_callable(&bindings));

        bindings.push(SidecarFormalNodeBinding {
            node_id: "dynamic_daily_event".to_owned(),
            executor: "beichen_standard_flow".to_owned(),
            operation: "xingshi.formal.daily_event".to_owned(),
            step_kind: Some("daily_event".to_owned()),
            runtime_ready: true,
        });
        assert!(formal_node_bindings_are_callable(&bindings));

        bindings.remove(0);
        assert!(formal_node_bindings_are_callable(&bindings));

        let mut duplicate = bindings.clone();
        duplicate.push(bindings[0].clone());
        assert!(!formal_node_bindings_are_callable(&duplicate));

        bindings[0].operation = "xingshi.formal.unregistered".to_owned();
        assert!(!formal_node_bindings_are_callable(&bindings));
    }

    #[test]
    fn formal_display_graph_must_match_the_published_runtime_bindings() {
        let bindings = vec![SidecarFormalNodeBinding {
            node_id: "daily_event".to_owned(),
            executor: "beichen_standard_flow".to_owned(),
            operation: "xingshi.formal.daily_event".to_owned(),
            step_kind: Some("daily_event".to_owned()),
            runtime_ready: true,
        }];
        let mut graph = SidecarFormalDisplayGraph {
            title: "正式星识云图".to_owned(),
            published_at: "2026-09-05T00:00:00+00:00".to_owned(),
            nodes: vec![FormalGraphNodeProjection {
                node_id: "daily_event".to_owned(),
                node_type: "llm".to_owned(),
                title: "事件整理".to_owned(),
                description: String::new(),
                position: FormalGraphPoint { x: 80, y: 80 },
                size: FormalGraphSize {
                    width: 260,
                    height: 160,
                },
                executor: "beichen_standard_flow".to_owned(),
                operation: "xingshi.formal.daily_event".to_owned(),
                step_kind: Some("daily_event".to_owned()),
                runtime_ready: true,
            }],
            edges: Vec::new(),
        };
        assert!(formal_display_graph_matches_binding(&graph, &bindings));
        graph.nodes[0].operation = "xingshi.formal.weekly_journal".to_owned();
        assert!(!formal_display_graph_matches_binding(&graph, &bindings));

        let mut disabled_bindings = bindings;
        disabled_bindings[0].runtime_ready = false;
        assert!(formal_node_bindings_are_well_formed(
            &disabled_bindings,
            false
        ));
        assert!(!formal_node_bindings_are_callable(&disabled_bindings));
    }

    #[test]
    fn formal_worker_registers_internal_daily_operations() {
        for operation in [
            "xingshi.formal.daily_event",
            "xingshi.formal.daily_cognition_and_temporary_knowledge",
            "xingshi.formal.daily_relationship_and_organization",
        ] {
            assert!(XINGSHI_FORMAL_WORKER_OPERATIONS.contains(&operation));
        }
    }

    fn test_binding() -> FormalBindingSnapshot {
        FormalBindingSnapshot {
            graph_id: "default-memory".to_owned(),
            graph_hash: "a".repeat(64),
            prompt_bundle_hash: "b".repeat(64),
            binding_version: 1,
            output_contract_version: 1,
            analysis_route: Some(FormalAnalysisRoute {
                channel_id: "channel-1".to_owned(),
                model_id: "model-1".to_owned(),
                generation: 1,
            }),
            ready_node_ids: vec!["dynamic_preflight".to_owned()],
        }
    }

    fn test_artifact_store() -> (FormalHostArtifactStore, PathBuf) {
        let sequence = ARTIFACT_STAGING_SEQUENCE.fetch_add(1, Ordering::AcqRel);
        let root = std::env::temp_dir().join(format!(
            "yichen-xingshi-formal-test-{}-{sequence}",
            std::process::id()
        ));
        let store = FormalHostArtifactStore::new(root.clone()).expect("artifact store");
        (store, root)
    }

    #[test]
    fn formal_timezone_is_locked_and_reconfirmed_before_any_period_claim() {
        let events = RefCell::new(Vec::new());
        let claimed = claim_after_authoritative_formal_timezone_lock(
            "Asia/Hong_Kong",
            |timezone_name| {
                events.borrow_mut().push("lock");
                Ok(timezone_name.to_owned())
            },
            || {
                events.borrow_mut().push("resolve");
                Ok("Asia/Hong_Kong".to_owned())
            },
            || {
                events.borrow_mut().push("claim");
                Ok("run-1")
            },
        )
        .expect("claim after timezone lock");
        assert_eq!(claimed, "run-1");
        assert_eq!(*events.borrow(), ["lock", "resolve", "claim"]);
    }

    #[test]
    fn failed_formal_timezone_lock_never_executes_the_period_claim() {
        let events = RefCell::new(Vec::new());
        let result = claim_after_authoritative_formal_timezone_lock(
            "Asia/Hong_Kong",
            |_| {
                events.borrow_mut().push("lock");
                Err("simulated-lock-failure")
            },
            || {
                events.borrow_mut().push("resolve");
                Ok("Asia/Hong_Kong".to_owned())
            },
            || {
                events.borrow_mut().push("claim");
                Ok(())
            },
        );
        assert_eq!(result, Err("xingshi.formal_timezone_history_conflict"));
        assert_eq!(*events.borrow(), ["lock"]);
    }

    #[test]
    fn host_rejects_mismatched_and_noncanonical_formal_period_keys() {
        for (task_kind, period_key) in [
            (FormalTaskKind::WeeklyJournal, "2020-W53"),
            (FormalTaskKind::MonthlyJournal, "2026-01"),
            (FormalTaskKind::MonthlyBackup, "2026-12"),
            (FormalTaskKind::YearlyJournal, "2026"),
        ] {
            assert!(
                XingshiFormalRunOnceRequest {
                    task_kind,
                    period_key: period_key.to_owned(),
                    source_selection: None,
                }
                .validate()
                .is_ok()
            );
        }

        for (task_kind, period_key) in [
            (FormalTaskKind::WeeklyJournal, "2026-07"),
            (FormalTaskKind::WeeklyJournal, "2021-W53"),
            (FormalTaskKind::WeeklyJournal, "2026-W00"),
            (FormalTaskKind::MonthlyJournal, "2026-W31"),
            (FormalTaskKind::MonthlyJournal, "2026-00"),
            (FormalTaskKind::MonthlyBackup, "2026-13"),
            (FormalTaskKind::YearlyJournal, "2026-01"),
            (FormalTaskKind::YearlyJournal, "02026"),
            (FormalTaskKind::YearlyJournal, "0000"),
        ] {
            assert_eq!(
                XingshiFormalRunOnceRequest {
                    task_kind,
                    period_key: period_key.to_owned(),
                    source_selection: None,
                }
                .validate(),
                Err("xingshi.formal_period_invalid")
            );
        }
    }

    #[test]
    fn supervisor_wait_blocks_and_wakes_without_spinning() {
        let signal = Arc::new((Mutex::new(0_u64), Condvar::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = mpsc::channel();
        let thread_signal = Arc::clone(&signal);
        let thread_shutdown = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            let started = Instant::now();
            wait_for_supervisor_signal(
                &thread_signal,
                thread_shutdown.as_ref(),
                Duration::from_secs(2),
            );
            sender.send(started.elapsed()).expect("duration");
        });
        thread::sleep(Duration::from_millis(60));
        let (lock, wake) = &*signal;
        *lock.lock().expect("signal") += 1;
        wake.notify_all();
        let elapsed = receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("supervisor wake");
        handle.join().expect("wait thread");
        assert!(elapsed >= Duration::from_millis(40));
        assert!(elapsed < Duration::from_secs(1));
    }

    #[test]
    fn supervisor_shutdown_wakes_immediately() {
        let signal = Arc::new((Mutex::new(0_u64), Condvar::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_signal = Arc::clone(&signal);
        let thread_shutdown = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            let started = Instant::now();
            wait_for_supervisor_signal(
                &thread_signal,
                thread_shutdown.as_ref(),
                Duration::from_secs(2),
            );
            started.elapsed()
        });
        thread::sleep(Duration::from_millis(40));
        shutdown.store(true, Ordering::Release);
        signal.1.notify_all();
        assert!(handle.join().expect("wait thread") < Duration::from_secs(1));
    }

    #[test]
    fn diagnostic_health_does_not_start_or_wait_for_an_unbound_runtime() {
        let sequence = ARTIFACT_STAGING_SEQUENCE.fetch_add(1, Ordering::AcqRel);
        let root = std::env::temp_dir().join(format!(
            "yichen-cognition-diagnostic-test-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("expected a value in test diagnostic health does not start or wait for an unbound runtime");
        let root = root.canonicalize().expect("expected a value in test diagnostic health does not start or wait for an unbound runtime");
        let state = DesktopXingshiFormalState::new(root.join("formal")).expect("expected a value in test diagnostic health does not start or wait for an unbound runtime");
        assert_eq!(
            state.read_diagnostic_health("person-a", "database-a", 1),
            Err("xingshi.formal.diagnostics_not_bound")
        );
        assert!(state.supervisor.lock().expect("expected a value in test diagnostic health does not start or wait for an unbound runtime").is_none());
        assert!(state.inner.lock().expect("expected a value in test diagnostic health does not start or wait for an unbound runtime").active.is_none());
        assert_eq!(state.supervisor_generation.load(Ordering::Acquire), 0);
        let guard = state.inner.lock().expect("expected a value in test diagnostic health does not start or wait for an unbound runtime");
        assert_eq!(
            state.read_diagnostic_health("person-a", "database-a", 1),
            Err("xingshi.formal.diagnostics_busy")
        );
        drop(guard);
        let transition = state.acquire_identity_transition().expect("diagnostic identity transition");
        assert_eq!(
            state.read_diagnostic_health("person-a", "database-a", 1),
            Err("xingshi.formal.identity_transition_active")
        );
        state.release_identity_transition(transition).expect("release diagnostic identity transition");
        state.offline_recovery_active.store(true, Ordering::Release);
        assert_eq!(
            state.read_diagnostic_health("person-a", "database-a", 1),
            Err("xingshi.offline_recovery_active")
        );
        drop(state);
        fs::remove_dir_all(root).expect("expected a value in test diagnostic health does not start or wait for an unbound runtime");
    }

    #[test]
    fn diagnostic_health_snapshot_requires_fresh_supervisor_for_readiness() {
        let health = FormalHealthState {
            runtime_ready: true,
            worker_alive: true,
            postgres_ready: true,
            beichen_analysis_ready: true,
            pending_runs: 3,
            ..Default::default()
        };
        let fresh = formal_health_snapshot(&health, SupervisorLiveness::Fresh);
        assert!(fresh.backup_ready && fresh.analysis_tasks_ready && fresh.scheduler_alive);
        let stale = formal_health_snapshot(&health, SupervisorLiveness::Stale);
        assert!(!stale.backup_ready && !stale.analysis_tasks_ready && !stale.scheduler_alive);
        assert_eq!(stale.pending_runs, 3);
    }

    #[test]
    fn identity_transition_releases_gate_when_supervisor_restart_is_degraded() {
        let sequence = ARTIFACT_STAGING_SEQUENCE.fetch_add(1, Ordering::AcqRel);
        let root = std::env::temp_dir().join(format!(
            "yichen-xingshi-identity-transition-test-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("identity transition test root");
        let root = root.canonicalize().expect("canonical test root");
        let state = DesktopXingshiFormalState::new(root.join("formal"))
            .expect("identity transition formal state");
        state.offline_recovery_active.store(true, Ordering::Release);
        state
            .offline_recovery_generation
            .store(7, Ordering::Release);
        state.supervisor_shutdown.store(true, Ordering::Release);

        state
            .exit_offline_recovery_with_restart(
                XingshiOfflineRecoveryToken { generation: 7 },
                false,
                || Err("xingshi.formal_supervisor_unavailable"),
            )
            .expect("committed identity transition must not fail on degraded restart");

        assert!(!state.offline_recovery_active());
        assert!(!state.supervisor_shutdown.load(Ordering::Acquire));
        assert!(state.ensure_online().is_ok());
        assert_eq!(
            state
                .inner
                .lock()
                .expect("formal inner")
                .health
                .last_error_code,
            Some("xingshi.formal_supervisor_unavailable".to_owned())
        );
        drop(state);
        fs::remove_dir_all(root).expect("cleanup identity transition test root");
    }

    #[test]
    fn stale_or_foreign_identity_transition_token_cannot_release_a_new_owner() {
        let sequence = ARTIFACT_STAGING_SEQUENCE.fetch_add(1, Ordering::AcqRel);
        let root = std::env::temp_dir().join(format!(
            "yichen-xingshi-identity-transition-owner-{}-{sequence}",
            std::process::id()
        ));
        let state = DesktopXingshiFormalState::new(root.join("first")).expect("first state");
        let other = DesktopXingshiFormalState::new(root.join("second")).expect("second state");
        let first = state.acquire_identity_transition().expect("first owner");
        let stale = XingshiIdentityTransitionToken {
            owner: Arc::clone(&state.identity_transition_owner),
            serial: first,
            recovery: IdentityTransitionRecovery::StartupFence,
        };
        state.release_identity_transition(first).expect("release first");
        let current = state.acquire_identity_transition().expect("current owner");
        let foreign = XingshiIdentityTransitionToken {
            owner: Arc::clone(&other.identity_transition_owner),
            serial: current,
            recovery: IdentityTransitionRecovery::StartupFence,
        };
        for token in [stale, foreign] {
            assert_eq!(
                state.finish_owned_identity_transition(token, |_| panic!("wrong owner ran")),
                Err("xingshi.identity_transition_token_invalid")
            );
            assert_eq!(state.identity_transition_active.lock().expect("gate").active, Some(current));
        }
        state.offline_recovery_active.store(true, Ordering::Release);
        state.offline_recovery_generation.store(STARTUP_IDENTITY_TRANSITION_GENERATION, Ordering::Release);
        state.finish_owned_identity_transition(
            XingshiIdentityTransitionToken {
                owner: Arc::clone(&state.identity_transition_owner),
                serial: current,
                recovery: IdentityTransitionRecovery::StartupFence,
            },
            |_| state.finish_startup_identity_transition(),
        ).expect("finish owned startup");
        assert!(state.identity_transition_active.lock().expect("gate").active.is_none());
        assert_eq!(state.offline_recovery_generation.load(Ordering::Acquire), 0);
        state.identity_transition_active.lock().expect("gate").serial = u64::MAX;
        assert_eq!(state.acquire_identity_transition(), Err("xingshi.identity_transition_exhausted"));
        assert!(state.identity_transition_active.lock().expect("gate").active.is_none());
        drop(other);
        drop(state);
        fs::remove_dir_all(root).expect("cleanup owner test root");
    }

    #[test]
    fn identity_transition_branch_error_releases_owner_without_recovering_poisoned_lock() {
        let sequence = ARTIFACT_STAGING_SEQUENCE.fetch_add(1, Ordering::AcqRel);
        let root = std::env::temp_dir().join(format!(
            "yichen-xingshi-identity-transition-failure-{}-{sequence}",
            std::process::id()
        ));
        let state = DesktopXingshiFormalState::new(root.join("formal")).expect("formal state");
        let serial = state.acquire_identity_transition().expect("owner");
        state.offline_recovery_active.store(true, Ordering::Release);
        state.offline_recovery_generation.store(STARTUP_IDENTITY_TRANSITION_GENERATION, Ordering::Release);
        let poisoned = catch_unwind(AssertUnwindSafe(|| {
            let _transition = state.offline_recovery_transition.lock().expect("recovery lock");
            panic!("synthetic recovery lock failure");
        }));
        assert!(poisoned.is_err());
        assert_eq!(
            state.finish_owned_identity_transition(
                XingshiIdentityTransitionToken {
                    owner: Arc::clone(&state.identity_transition_owner),
                    serial,
                    recovery: IdentityTransitionRecovery::StartupFence,
                },
                |_| state.finish_startup_identity_transition(),
            ),
            Err("xingshi.formal_state_unavailable")
        );
        assert!(state.identity_transition_active.lock().expect("gate").active.is_none());
        assert!(state.offline_recovery_transition.is_poisoned());
        assert!(state.offline_recovery_active());
        assert_eq!(state.offline_recovery_generation.load(Ordering::Acquire), STARTUP_IDENTITY_TRANSITION_GENERATION);
        let next = state.acquire_identity_transition().expect("gate does not hang");
        assert!(next > serial);
        state.release_identity_transition(next).expect("release next owner");
        drop(state);
        fs::remove_dir_all(root).expect("cleanup branch failure test root");
    }

    #[test]
    fn concurrent_identity_transition_waits_for_the_active_operation() {
        let sequence = ARTIFACT_STAGING_SEQUENCE.fetch_add(1, Ordering::AcqRel);
        let root = std::env::temp_dir().join(format!(
            "yichen-xingshi-identity-transition-serialization-test-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("identity transition serialization test root");
        let root = root.canonicalize().expect("canonical test root");
        let state = Arc::new(
            DesktopXingshiFormalState::new(root.join("formal"))
                .expect("identity transition formal state"),
        );
        let first_serial = state
            .acquire_identity_transition()
            .expect("first identity transition");

        let waiting_state = Arc::clone(&state);
        let (sender, receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let waiter = thread::spawn(move || {
            let serial = waiting_state
                .acquire_identity_transition()
                .expect("serialized identity transition");
            sender.send(serial).expect("identity transition acquired");
            release_receiver.recv_timeout(Duration::from_secs(1)).expect("release waiting owner");
            waiting_state
                .release_identity_transition(serial)
                .expect("release serialized identity transition");
        });

        assert!(receiver.recv_timeout(Duration::from_millis(60)).is_err());
        state.offline_recovery_generation.store(STARTUP_IDENTITY_TRANSITION_GENERATION, Ordering::Release);
        state.finish_owned_identity_transition(
            XingshiIdentityTransitionToken {
                owner: Arc::clone(&state.identity_transition_owner),
                serial: first_serial,
                recovery: IdentityTransitionRecovery::StartupFence,
            },
            |_| state.finish_startup_identity_transition(),
        ).expect("finish first identity transition");
        let next_serial = receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("waiting identity transition resumes");
        assert!(next_serial > first_serial);
        assert_eq!(
            state.release_identity_transition(first_serial),
            Err("xingshi.identity_transition_token_invalid")
        );
        assert_eq!(state.identity_transition_active.lock().expect("gate").active, Some(next_serial));
        release_sender.send(()).expect("release current owner");
        waiter.join().expect("identity transition waiter");

        drop(state);
        fs::remove_dir_all(root).expect("cleanup identity transition serialization test root");
    }

    #[test]
    fn stale_running_supervisor_is_unhealthy_without_becoming_a_second_start_slot() {
        let handle = thread::spawn(|| thread::sleep(Duration::from_millis(100)));
        let slot = Some(handle);
        assert_eq!(
            classify_supervisor_liveness(
                &slot,
                Some(1),
                1 + SUPERVISOR_HEARTBEAT_STALE_AFTER_MS + 1,
            ),
            SupervisorLiveness::Stale
        );
        assert!(slot.as_ref().is_some_and(|handle| !handle.is_finished()));
        if let Some(supervisor) = slot {
            supervisor.join().expect("join");
        }
    }

    #[test]
    fn finished_supervisor_slot_is_reaped_before_one_replacement_can_start() {
        let mut slot = Some(thread::spawn(|| {}));
        while slot.as_ref().is_some_and(|handle| !handle.is_finished()) {
            thread::yield_now();
        }
        assert_eq!(
            classify_supervisor_liveness(&slot, Some(1), 2),
            SupervisorLiveness::Finished
        );
        slot.take()
            .expect("finished supervisor")
            .join()
            .expect("join");
        assert_eq!(
            classify_supervisor_liveness(&slot, Some(1), 2),
            SupervisorLiveness::Missing
        );
    }

    #[test]
    fn official_supervisor_is_single_generation_wakeable_and_joined_on_shutdown() {
        let sequence = ARTIFACT_STAGING_SEQUENCE.fetch_add(1, Ordering::AcqRel);
        let root = std::env::temp_dir().join(format!(
            "yichen-xingshi-supervisor-test-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("supervisor test root");
        let root = root.canonicalize().expect("canonical supervisor test root");
        let layout = DataRootLayout::initialize(
            &std::env::current_exe().expect("current test executable"),
            Some(&root.join("data")),
        )
        .expect("supervisor test data root");
        let identity = DesktopIdentityState::new_for_test(layout.clone(), "1".repeat(64));
        let beichen = DesktopBeichenState::new_with_runtime_root(
            layout.clone(),
            root.join("missing-beichen-runtime"),
        );
        let mut formal = DesktopXingshiFormalState::new(
            layout
                .directory(DataDirectory::System)
                .join("xingshi-supervisor-artifacts"),
        )
        .expect("supervisor formal state");
        // This fixture runs only the supervisor lifecycle runner. Tauri's mock
        // retains managed state after app drop, so do not retain a disk outbox
        // that this runner never uses; durable notices have separate tests.
        formal.notice_outbox = Err("xingshi.notice_not_used_by_supervisor_fixture");
        let app = tauri::test::mock_builder()
            .manage(identity)
            .manage(beichen)
            .manage(formal)
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("build supervisor test app");
        let app_handle = app.handle().clone();
        let state = app_handle.state::<DesktopXingshiFormalState>();
        state
            .start_supervisor_with_runner(app_handle.clone(), run_formal_supervisor_lifecycle_test)
            .expect("start official supervisor");
        let started = Instant::now();
        while state
            .health(ipc::unix_time_ms().expect("health time"))
            .expect("formal health")
            .last_heartbeat_unix_ms
            .is_none()
        {
            assert!(started.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(10));
        }
        let first_thread_id = state
            .supervisor
            .lock()
            .expect("supervisor slot")
            .as_ref()
            .expect("supervisor handle")
            .thread()
            .id();
        state
            .start_supervisor_with_runner(app_handle.clone(), run_formal_supervisor_lifecycle_test)
            .expect("idempotent supervisor start");
        assert_eq!(
            state
                .supervisor
                .lock()
                .expect("supervisor slot")
                .as_ref()
                .expect("supervisor handle")
                .thread()
                .id(),
            first_thread_id
        );
        state
            .inner
            .lock()
            .expect("formal inner")
            .health
            .supervisor_heartbeat_unix_ms = Some(1);
        state
            .start_supervisor_with_runner(app_handle.clone(), run_formal_supervisor_lifecycle_test)
            .expect("fence stale supervisor");
        assert!(state.supervisor_shutdown.load(Ordering::Acquire));
        assert_eq!(
            state
                .supervisor
                .lock()
                .expect("supervisor slot")
                .as_ref()
                .expect("stale supervisor retained")
                .thread()
                .id(),
            first_thread_id,
            "a stale live supervisor must never be replaced concurrently"
        );
        let stale_shutdown = Instant::now();
        while state
            .supervisor
            .lock()
            .expect("supervisor slot")
            .as_ref()
            .is_some_and(|handle| !handle.is_finished())
        {
            assert!(stale_shutdown.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(10));
        }
        state
            .start_supervisor_with_runner(app_handle.clone(), run_formal_supervisor_lifecycle_test)
            .expect("restart joined stale supervisor");
        let replacement_thread_id = state
            .supervisor
            .lock()
            .expect("supervisor slot")
            .as_ref()
            .expect("replacement supervisor")
            .thread()
            .id();
        assert_ne!(replacement_thread_id, first_thread_id);
        assert!(!state.supervisor_shutdown.load(Ordering::Acquire));
        let signal_before = *state.supervisor_signal.0.lock().expect("supervisor signal");
        let reload_before = state.hot_reload_generation.load(Ordering::Acquire);
        state.wake();
        assert!(*state.supervisor_signal.0.lock().expect("supervisor signal") > signal_before);
        assert!(state.hot_reload_generation.load(Ordering::Acquire) > reload_before);
        assert!(state.shutdown_timeout(Duration::from_secs(3)));
        assert!(state.supervisor.lock().expect("supervisor slot").is_none());
        assert!(
            !state
                .health(ipc::unix_time_ms().expect("health time"))
                .expect("formal health")
                .scheduler_alive
        );
        drop(app_handle);
        drop(app);
        fs::remove_dir_all(root).expect("cleanup supervisor test root");
    }

    #[test]
    fn organizer_calendar_journal_origin_is_independent_of_settings_and_other_tasks() {
        let at = |value: &str| chrono::DateTime::parse_from_rfc3339(value).unwrap().timestamp_millis() as u64;
        let created = at("2026-10-01T00:00:00+08:00");
        let first = at("2026-10-12T10:00:00+08:00");
        let now = at("2026-11-02T12:00:00+08:00");
        let original = organizer_due_periods_since(created, now, "Asia/Hong_Kong").unwrap();
        let due = organizer_due_periods_for_origins(created, Some(first), now, "Asia/Hong_Kong").unwrap();
        let is_journal = |item: &&DueOrganizerPeriod| matches!(item.task_kind, OrganizerTaskKind::Weekly | OrganizerTaskKind::Monthly);
        assert_eq!(due.iter().filter(|item| !is_journal(item)).collect::<Vec<_>>(),
            original.iter().filter(|item| !is_journal(item)).collect::<Vec<_>>());
        assert_eq!(due.iter().filter(|item| item.task_kind == OrganizerTaskKind::Weekly)
            .map(|item| item.period_key.as_str()).collect::<Vec<_>>(), vec!["2026-W42", "2026-W43", "2026-W44"]);
        assert_eq!(due.iter().filter(|item| item.task_kind == OrganizerTaskKind::Monthly)
            .map(|item| item.period_key.as_str()).collect::<Vec<_>>(), vec!["2026-10"]);
        let empty = organizer_due_periods_for_origins(created, None, now, "Asia/Hong_Kong").unwrap();
        assert!(!empty.iter().any(|item| matches!(item.task_kind, OrganizerTaskKind::Weekly | OrganizerTaskKind::Monthly)));
        assert_eq!(empty.iter().collect::<Vec<_>>(), original.iter().filter(|item| !is_journal(item)).collect::<Vec<_>>());
        let imported = organizer_due_periods_for_origins(created, Some(at("2026-09-14T10:00:00+08:00")), now, "Asia/Hong_Kong").unwrap();
        assert!(imported.iter().any(|item| item.task_kind == OrganizerTaskKind::Weekly && item.period_key == "2026-W38"));
        assert!(imported.iter().any(|item| item.task_kind == OrganizerTaskKind::Monthly && item.period_key == "2026-09"));
    }

    #[test]
    fn organizer_calendar_monthly_coverage_uses_the_covered_sunday() {
        let timezone = parse_iana_timezone("Asia/Hong_Kong").expect("timezone");
        let created = local_date_time_ms(
            NaiveDate::from_ymd_opt(2023, 1, 1).expect("date"),
            0,
            timezone,
        )
        .expect("created");
        let coverage = |month: &str| {
            let window = period_window(FormalTaskKind::MonthlyJournal, month, "Asia/Hong_Kong")
                .expect("month window");
            expected_business_source_coverage(
                created,
                "Asia/Hong_Kong",
                FormalTaskKind::MonthlyJournal,
                month,
                &window,
            )
            .expect("coverage")
        };

        for (month, included, excluded) in [
            ("2024-12", "2024-W52", "2025-W01"),
            ("2025-01", "2025-W01", "2025-W05"),
            ("2025-08", "2025-W35", "2025-W36"),
            ("2025-12", "2025-W52", "2026-W01"),
            ("2026-01", "2026-W01", "2026-W05"),
            ("2026-08", "2026-W31", "2026-W36"),
        ] {
            let keys = coverage(month).source_period_keys;
            assert!(keys.contains(&included.to_owned()), "{month}: {keys:?}");
            assert!(!keys.contains(&excluded.to_owned()), "{month}: {keys:?}");
        }
    }

    #[test]
    fn manual_backup_accepts_only_the_authoritative_current_month() {
        let timezone = parse_iana_timezone("Asia/Hong_Kong").expect("timezone");
        let now = local_date_time_ms(
            NaiveDate::from_ymd_opt(2026, 7, 29).expect("date"),
            12,
            timezone,
        )
        .expect("now");
        assert!(
            validate_manual_formal_period(
                FormalTaskKind::MonthlyBackup,
                "2026-07",
                "manual",
                now,
                "Asia/Hong_Kong",
            )
            .is_ok()
        );
        for invalid in ["2026-06", "2026-08"] {
            assert_eq!(
                validate_manual_formal_period(
                    FormalTaskKind::MonthlyBackup,
                    invalid,
                    "manual",
                    now,
                    "Asia/Hong_Kong",
                ),
                Err("xingshi.formal_backup_period_not_current")
            );
        }
        assert!(
            validate_manual_formal_period(
                FormalTaskKind::MonthlyBackup,
                "2026-06",
                "scheduled",
                now,
                "Asia/Hong_Kong",
            )
            .is_ok(),
            "scheduled catch-up keeps its original calendar period"
        );
    }

    #[test]
    fn organizer_calendar_first_partial_periods_keep_existing_sources() {
        let timezone = parse_iana_timezone("Asia/Hong_Kong").expect("timezone");
        let created = local_date_time_ms(
            NaiveDate::from_ymd_opt(2025, 6, 15).expect("date"),
            12,
            timezone,
        )
        .expect("created");
        let june = period_window(FormalTaskKind::MonthlyJournal, "2025-06", "Asia/Hong_Kong")
            .expect("month window");
        let june_coverage = expected_business_source_coverage(
            created,
            "Asia/Hong_Kong",
            FormalTaskKind::MonthlyJournal,
            "2025-06",
            &june,
        )
        .expect("month coverage");
        assert!(
            !june_coverage
                .source_period_keys
                .contains(&"2025-W23".to_owned())
        );
        assert_eq!(
            june_coverage.source_period_keys,
            ["2025-W24", "2025-W25", "2025-W26"]
        );

        let year = period_window(FormalTaskKind::YearlyJournal, "2026", "Asia/Hong_Kong")
            .expect("year window");
        let year_coverage = expected_business_source_coverage(
            created,
            "Asia/Hong_Kong",
            FormalTaskKind::YearlyJournal,
            "2026",
            &year,
        )
        .expect("year coverage");
        assert_eq!(
            year_coverage.source_monthly_period_keys,
            [
                "2025-06", "2025-07", "2025-08", "2025-09", "2025-10", "2025-11", "2025-12",
            ]
        );
        assert!(year_coverage.source_weekly_period_keys.is_empty());
        let now = local_date_time_ms(
            NaiveDate::from_ymd_opt(2026, 1, 1).expect("now date"),
            1,
            timezone,
        )
        .expect("now");
        let due = organizer_due_periods_since(created, now, "Asia/Hong_Kong").expect("due");
        for (kind, period) in [
            (OrganizerTaskKind::DailyEvent, "2025-06-15"),
            (OrganizerTaskKind::Weekly, "2025-W24"),
            (OrganizerTaskKind::Monthly, "2025-06"),
            (OrganizerTaskKind::Yearly, "2026"),
        ] {
            assert!(
                due.iter()
                    .any(|item| item.task_kind == kind && item.period_key == period)
            );
        }
        assert!(
            due.windows(2).all(|items| {
                (items[0].cutoff_end_unix_ms, items[0].task_kind.priority())
                    <= (items[1].cutoff_end_unix_ms, items[1].task_kind.priority())
            }),
            "plan insertion cursor stays chronological, separate from execution priority"
        );
        let wednesday = local_date_time_ms(
            NaiveDate::from_ymd_opt(2025, 6, 11).expect("Wednesday"),
            12,
            timezone,
        )
        .expect("initialization");
        let next_monday = local_date_time_ms(
            NaiveDate::from_ymd_opt(2025, 6, 16).expect("Monday"),
            1,
            timezone,
        )
        .expect("first weekly due");
        let first_week = organizer_due_periods_since(wednesday, next_monday, "Asia/Hong_Kong")
            .expect("partial first week");
        assert!(first_week.iter().any(
            |item| item.task_kind == OrganizerTaskKind::Weekly && item.period_key == "2025-W24"
        ));
        assert!(!first_week.iter().any(
            |item| item.task_kind == OrganizerTaskKind::Weekly && item.period_key == "2025-W25"
        ));
    }

    #[test]
    fn period_reflection_coverage_accepts_an_empty_upstream_set() {
        assert!(
            host_business_source_coverage_sha256(
                FormalTaskKind::MonthlyJournal,
                "2026-08",
                &[],
                &[],
                &[],
            )
            .is_ok()
        );
        assert!(
            host_business_source_coverage_sha256(
                FormalTaskKind::YearlyJournal,
                "2026",
                &[],
                &[],
                &[],
            )
            .is_ok()
        );
    }

    #[test]
    fn iana_week_window_tracks_new_york_dst_transition() {
        let window = period_window(
            FormalTaskKind::WeeklyJournal,
            "2026-W10",
            "America/New_York",
        )
        .expect("window");
        let expected_start = Utc
            .with_ymd_and_hms(2026, 3, 2, 5, 0, 0)
            .single()
            .expect("start")
            .timestamp_millis() as u64;
        let expected_end = Utc
            .with_ymd_and_hms(2026, 3, 9, 4, 0, 0)
            .single()
            .expect("end")
            .timestamp_millis() as u64;
        assert_eq!(window.period_key, "2026-W10");
        assert_eq!(window.start_unix_ms, expected_start);
        assert_eq!(window.end_exclusive_unix_ms, expected_end);
        assert_eq!(
            window.end_exclusive_unix_ms - window.start_unix_ms,
            167 * 60 * 60 * 1_000
        );
    }

    #[test]
    fn yearly_period_automatic_target_and_legacy_coverage_share_previous_year_sources() {
        let timezone = parse_iana_timezone("Asia/Hong_Kong").unwrap();
        let created = local_date_time_ms(NaiveDate::from_ymd_opt(2025, 1, 1).unwrap(), 0, timezone).unwrap();
        let cutoff = local_date_time_ms(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(), 0, timezone).unwrap();
        let before = organizer_due_periods_since(created, cutoff + 29 * 60_000, "Asia/Hong_Kong").unwrap();
        assert!(!before.iter().any(|due| due.task_kind == OrganizerTaskKind::Yearly));
        let after = organizer_due_periods_since(created, cutoff + 30 * 60_000, "Asia/Hong_Kong").unwrap();
        let due = after.iter().find(|due| due.task_kind == OrganizerTaskKind::Yearly).unwrap();
        assert_eq!(due.period_key, "2026");
        let current = period_window(FormalTaskKind::YearlyJournal, "2026", "Asia/Hong_Kong").unwrap();
        assert_eq!(current.end_exclusive_unix_ms, cutoff);
        let legacy = FormalPeriodWindow { period_key: "2025".to_owned(), ..current.clone() };
        for (period, window) in [("2026", &current), ("2025", &legacy)] {
            let coverage = expected_business_source_coverage(created, "Asia/Hong_Kong", FormalTaskKind::YearlyJournal, period, window).unwrap();
            assert_eq!(coverage.source_monthly_period_keys.len(), 12);
            assert!(coverage.source_monthly_period_keys.iter().all(|key| key.starts_with("2025-")));
        }
    }

    #[test]
    fn iana_month_window_tracks_berlin_dst_and_hong_kong_remains_fixed() {
        let berlin = period_window(FormalTaskKind::MonthlyJournal, "2026-03", "Europe/Berlin")
            .expect("Berlin");
        assert_eq!(
            berlin.start_unix_ms,
            Utc.with_ymd_and_hms(2026, 2, 28, 23, 0, 0)
                .single()
                .expect("start")
                .timestamp_millis() as u64
        );
        assert_eq!(
            berlin.end_exclusive_unix_ms,
            Utc.with_ymd_and_hms(2026, 3, 31, 22, 0, 0)
                .single()
                .expect("end")
                .timestamp_millis() as u64
        );
        assert_eq!(
            berlin.end_exclusive_unix_ms - berlin.start_unix_ms,
            743 * 60 * 60 * 1_000
        );

        let hong_kong = period_window(FormalTaskKind::WeeklyJournal, "2026-W10", "Asia/Hong_Kong")
            .expect("Hong Kong");
        assert_eq!(
            hong_kong.end_exclusive_unix_ms - hong_kong.start_unix_ms,
            168 * 60 * 60 * 1_000
        );
    }

    #[test]
    fn iana_ambiguous_and_nonexistent_local_times_follow_zoneinfo_fold_zero() {
        let timezone = parse_iana_timezone("America/New_York").expect("timezone");
        let nonexistent = NaiveDate::from_ymd_opt(2026, 3, 8)
            .expect("date")
            .and_hms_opt(2, 30, 0)
            .expect("time");
        assert_eq!(
            resolve_local_datetime(timezone, nonexistent)
                .expect("nonexistent")
                .with_timezone(&Utc)
                .timestamp(),
            Utc.with_ymd_and_hms(2026, 3, 8, 7, 30, 0)
                .single()
                .expect("expected")
                .timestamp()
        );

        let ambiguous = NaiveDate::from_ymd_opt(2026, 11, 1)
            .expect("date")
            .and_hms_opt(1, 30, 0)
            .expect("time");
        assert_eq!(
            resolve_local_datetime(timezone, ambiguous)
                .expect("ambiguous")
                .with_timezone(&Utc)
                .timestamp(),
            Utc.with_ymd_and_hms(2026, 11, 1, 5, 30, 0)
                .single()
                .expect("expected")
                .timestamp()
        );
    }

    #[test]
    fn worker_binding_reloads_on_generation_or_any_frozen_binding_change() {
        let binding = test_binding();
        assert!(formal_runtime_binding_is_current(
            "person-1",
            "workspace-1",
            7,
            &binding,
            "person-1",
            "workspace-1",
            7,
            &binding,
        ));
        assert!(!formal_runtime_binding_is_current(
            "person-1",
            "workspace-1",
            7,
            &binding,
            "person-1",
            "workspace-1",
            8,
            &binding,
        ));
        for changed in [
            FormalBindingSnapshot {
                graph_hash: "c".repeat(64),
                ..binding.clone()
            },
            FormalBindingSnapshot {
                prompt_bundle_hash: "d".repeat(64),
                ..binding.clone()
            },
            FormalBindingSnapshot {
                binding_version: 2,
                ..binding.clone()
            },
            FormalBindingSnapshot {
                analysis_route: Some(FormalAnalysisRoute {
                    channel_id: "channel-2".to_owned(),
                    model_id: "model-1".to_owned(),
                    generation: 1,
                }),
                ..binding.clone()
            },
            FormalBindingSnapshot {
                analysis_route: Some(FormalAnalysisRoute {
                    channel_id: "channel-1".to_owned(),
                    model_id: "model-2".to_owned(),
                    generation: 1,
                }),
                ..binding.clone()
            },
        ] {
            assert!(!formal_runtime_binding_is_current(
                "person-1",
                "workspace-1",
                7,
                &binding,
                "person-1",
                "workspace-1",
                7,
                &changed,
            ));
        }
        assert!(!formal_runtime_binding_is_current(
            "person-1",
            "workspace-1",
            7,
            &FormalBindingSnapshot {
                analysis_route: None,
                ..binding.clone()
            },
            "person-1",
            "workspace-1",
            7,
            &binding,
        ));
    }

    #[test]
    fn script_only_backup_route_does_not_require_an_analysis_model() {
        let binding = script_only_backup_binding();
        assert_eq!(binding, script_only_backup_binding());
        assert_eq!(binding.graph_id, SCRIPT_ONLY_BACKUP_GRAPH_ID);
        assert!(valid_sha256(&binding.graph_hash));
        assert!(valid_sha256(&binding.prompt_bundle_hash));
        assert_eq!(binding.binding_version, 1);
        assert_eq!(binding.output_contract_version, 1);
        assert_eq!(binding.analysis_route, None);
        assert_eq!(
            binding.ready_node_ids,
            ["monthly_backup_trigger", "monthly_backup_execute"]
        );
        assert_eq!(
            formal_run_route(FormalTaskKind::MonthlyBackup, &binding).expect("backup route"),
            json!({
                "kind": "script_only",
                "contract_version": 1,
                "executor": "yichen.desktop",
                "operation": "xingshi.formal.backup",
            })
        );
        for task_kind in [
            FormalTaskKind::WeeklyJournal,
            FormalTaskKind::MonthlyJournal,
            FormalTaskKind::YearlyJournal,
        ] {
            assert_eq!(
                formal_run_route(task_kind, &binding),
                Err("xingshi.formal_route_unavailable")
            );
        }

        let model_route =
            formal_run_route(FormalTaskKind::WeeklyJournal, &test_binding()).expect("model route");
        assert_eq!(model_route["kind"], "model");
        assert_eq!(model_route["channel_id"], "channel-1");
        assert_eq!(model_route["model_id"], "model-1");
        assert_eq!(model_route["generation"], 1);
    }

    #[test]
    fn backup_task_binding_bypasses_model_resolution_but_model_tasks_do_not() {
        let calls = RefCell::new(Vec::new());
        let backup = resolve_formal_task_binding(FormalTaskKind::MonthlyBackup, || {
            calls.borrow_mut().push("backup");
            Err("xingshi.formal.unexpected_model_resolution")
        })
        .expect("script-only backup binding");
        assert_eq!(backup, script_only_backup_binding());
        assert!(calls.borrow().is_empty());

        let result = resolve_formal_task_binding(FormalTaskKind::DailyEvent, || {
            calls.borrow_mut().push("model");
            Err(FORMAL_DEFAULT_BINDING_UNAVAILABLE)
        });
        assert_eq!(result, Err(FORMAL_DEFAULT_BINDING_UNAVAILABLE));
        assert_eq!(*calls.borrow(), ["model"]);
    }

    #[test]
    fn runtime_binding_falls_back_only_for_an_unavailable_default_graph() {
        assert_eq!(
            resolve_formal_runtime_binding(|| Err(FORMAL_DEFAULT_BINDING_UNAVAILABLE)),
            Ok(script_only_backup_binding())
        );

        let published = test_binding();
        assert_eq!(
            resolve_formal_runtime_binding(|| Ok(published.clone())),
            Ok(published)
        );
        assert_eq!(
            resolve_formal_runtime_binding(|| Err("xingshi.formal.binding_integrity_failed")),
            Err("xingshi.formal.binding_integrity_failed")
        );
    }

    #[test]
    fn formal_state_contract_supervisor_reconciles_failure_without_restarting() {
        let source = include_str!("xingshi_formal.rs");
        let body = source
            .split_once("fn repair_incomplete_formal_jobs(")
            .expect("supervisor reconciliation")
            .1
            .split_once("fn formal_terminal_failure_notice(")
            .expect("next function")
            .0;
        assert!(body.contains("reconcile_terminal_job_failure"));
        assert!(!body.contains("requeue_failed"));
        assert!(!body.contains("retry_failed"));
        assert!(!body.contains("max_attempts"));
    }

    #[test]
    fn formal_state_contract_uncertain_invocation_uses_script_attempt_budget() {
        let physical = FormalExecutionFailure::sidecar(
            HUB_AGENT_MODEL_INVOCATION_UNCERTAIN.to_owned(),
            false,
            None,
        );
        assert_eq!(physical.retryability, Retryability::Manual);
        assert!(physical.should_finish_formal_step());

        let outer = physical.clone().for_script_attempt();
        assert_eq!(outer.retryability, Retryability::Automatic);
        assert_eq!(outer.category, ErrorCategory::DependencyUnavailable);
        assert!(!outer.should_finish_formal_step());

        let permanent =
            FormalExecutionFailure::sidecar("HUB-AGENT-PROTOCOL-INVALID".to_owned(), false, None);
        let unchanged = permanent.clone().for_script_attempt();
        assert_eq!(unchanged.retryability, Retryability::Manual);
        assert_eq!(unchanged.category, permanent.category);
    }

    #[test]
    fn bc01_formal_submit_timeout_does_not_reopen_the_script_attempt() {
        let failure = FormalExecutionFailure::sidecar("beichen.request_timed_out".to_owned(), false, None)
            .for_script_attempt();
        assert_eq!(failure.code, "beichen.request_timed_out");
        assert_eq!(failure.retryability, Retryability::Manual);
        assert_eq!(failure.retry_after_ms, None);
        assert!(failure.should_finish_formal_step());
    }

    #[test]
    fn formal_state_contract_retryable_failure_stays_nonterminal() {
        let retryable = FormalExecutionFailure::sidecar(
            "xingshi.formal.model_output_retryable".to_owned(),
            true,
            Some(30_000),
        );
        assert_eq!(retryable.step_status, FormalStepStatus::Failed);
        assert_eq!(retryable.retryability, Retryability::Automatic);
        assert!(!retryable.should_finish_formal_step());

        let permanent = FormalExecutionFailure::sidecar(
            "xingshi.formal.model_output_invalid".to_owned(),
            false,
            None,
        );
        assert!(permanent.should_finish_formal_step());
    }

    #[test]
    fn formal_state_contract_relationship_uses_the_daily_period_iso_week() {
        let mut daily = test_run();
        daily.task_kind = FormalTaskKind::DailyRelationshipAndOrganization;
        daily.period_key = "2026-08-30".to_owned();
        assert_eq!(
            expected_relationship_occurred_week(&daily).expect("daily relationship week"),
            "2026-W35"
        );

        let weekly = test_run();
        assert_eq!(
            expected_relationship_occurred_week(&weekly).expect("weekly relationship week"),
            weekly.period_key
        );
    }

    #[test]
    fn health_keeps_permanent_failure_visible_while_other_runs_continue() {
        let mut health = FormalHealthState {
            last_error_code: Some("xingshi.formal.output_contract_invalid".to_owned()),
            ..FormalHealthState::default()
        };
        apply_runtime_health(
            &mut health,
            &FormalRuntimeHealth {
                workspace_id: "workspace-1".to_owned(),
                settings_revision: Some(3),
                pending_runs: 1,
                running_runs: 1,
                blocked_runs: 0,
                failed_runs: 1,
                oldest_active_updated_at_unix_ms: Some(100),
                observed_at_unix_ms: 200,
            },
        );
        assert_eq!(health.pending_runs, 1);
        assert_eq!(health.running_runs, 1);
        assert_eq!(health.failed_runs, 1);
        assert_eq!(
            health.last_error_code.as_deref(),
            Some("xingshi.formal.output_contract_invalid")
        );
        assert_eq!(
            health.blocked_reason.as_deref(),
            Some("xingshi.formal_failed_runs_present")
        );
    }

    #[test]
    fn reflection_bundle_carries_week_events_and_latest_journals_whole() {
        let supporting_records = [
            (
                DailySelfReflectionEvidenceKind::DailyEvent,
                "daily-event:event-1:r1",
            ),
            (
                DailySelfReflectionEvidenceKind::WeeklyJournal,
                "weekly-journal:2026-W34:r1",
            ),
            (
                DailySelfReflectionEvidenceKind::MonthlyJournal,
                "monthly-journal:2026-07:r1",
            ),
            (
                DailySelfReflectionEvidenceKind::YearlyJournal,
                "yearly-journal:2025:r1",
            ),
        ]
        .into_iter()
        .map(
            |(evidence_kind, record_ref)| DailySelfReflectionSupportingRecord {
                evidence_kind,
                record_ref: record_ref.to_owned(),
                payload: json!({
                    "whole_content": format!("whole:{record_ref}"),
                    "source_refs": ["memory-1"],
                }),
            },
        )
        .collect::<Vec<_>>();
        let bundle = build_reflection_evidence_bundle(
            DailySelfReflectionEvidenceSnapshot {
                schema_version: 2,
                workspace_id: "workspace-1".to_owned(),
                run_id: "run-reflection".to_owned(),
                target_revision: 7,
                evidence_week_start_unix_ms: 1_777_243_200_000,
                window_start_unix_ms: 1_775_750_400_000,
                window_end_exclusive_unix_ms: 1_777_502_400_000,
                records: Vec::new(),
                supporting_records,
                source_fingerprint_sha256: "a".repeat(64),
            },
            "2026-04-10T00:00:00+00:00",
            "2026-05-02T00:00:00+00:00",
        )
        .expect("whole reflection evidence bundle");

        assert_eq!(bundle["record_count"], 4);
        assert_eq!(
            bundle["p0_batches"][0]["record_refs"],
            json!([
                "daily-event:event-1:r1",
                "weekly-journal:2026-W34:r1",
                "monthly-journal:2026-07:r1",
                "yearly-journal:2025:r1",
            ])
        );
        let lines = bundle["p0_batches"][0]["content"]
            .as_str()
            .expect("batch content")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("evidence line"))
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0]["evidence_kind"], "daily_event");
        assert_eq!(lines[1]["evidence_kind"], "weekly_journal");
        assert_eq!(lines[2]["evidence_kind"], "monthly_journal");
        assert_eq!(lines[3]["evidence_kind"], "yearly_journal");
        assert_eq!(
            lines[3]["payload"]["whole_content"],
            "whole:yearly-journal:2025:r1"
        );
    }

    fn failed_model_ticket_fixture() -> FormalModelStepTicket {
        serde_json::from_value(json!({
            "request_binding_sha256": "a".repeat(64),
            "expected_output_kind": "proposal",
            "job_ref": {
                "run_id": "run-ticket-retry", "job_id": "job-ticket-retry",
                "step_id": "03-daily-event", "attempt": 1,
                "timezone_name": "Asia/Shanghai",
                "window_start_unix_ms": 1, "window_end_exclusive_unix_ms": 2,
                "generation": 1, "supersedes_run_id": null, "supersession_kind": null,
                "source_fingerprint_sha256": "b".repeat(64),
                "target_journal_binding_sha256": "c".repeat(64),
                "beichen_run_id": "beichen-old-attempt", "input_sha256": "d".repeat(64)
            },
            "terminal_error_code": "HUB-AGENT-PROTOCOL-INVALID"
        }))
        .expect("failed model ticket")
    }

    pub(super) fn retry_submit_request_fixture(attempt: u32) -> SidecarFormalSubmitRequest {
        SidecarFormalSubmitRequest {
            run_id: "run-ticket-retry".to_owned(),
            job_id: "job-ticket-retry".to_owned(),
            step_id: "03-daily-event".to_owned(),
            attempt,
            continuation_source_beichen_run_id: None,
            workspace_id: "workspace-ticket-retry".to_owned(),
            actor_id: "actor-ticket-retry".to_owned(),
            task_kind: "daily".to_owned(),
            period_key: "2026-09-05".to_owned(),
            timezone_name: "Asia/Shanghai".to_owned(),
            window_start_unix_ms: 1,
            window_end_exclusive_unix_ms: 2,
            generation: 1,
            supersedes_run_id: None,
            supersession_kind: None,
            source_fingerprint_sha256: "b".repeat(64),
            target_journal_binding: XingshiTargetJournalBinding {
                journal_id: "daily-journal:2026-09-05".to_owned(),
                expected_revision: None,
                snapshot_sha256: "e".repeat(64),
                snapshot: None,
                absence_proof_sha256: Some("f".repeat(64)),
            },
            step_kind: SidecarFormalStepKind::DailyEvent,
            graph_hash: "1".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "2".repeat(64),
            output_contract_version: "xingshi.proposal.v1".to_owned(),
            source_manifest_sha256: "3".repeat(64),
            p0_policy_id: P0_READING_VIEW_POLICY_ID.to_owned(),
            p0_receipt_sha256: Some("4".repeat(64)),
            source_manifest_ref: None,
            source_batch_refs: Vec::new(),
            business_source_bundle: None,
            formal_table_rows: None,
            relationship_subjects: None,
            reflection_task_context: None,
            reflection_evidence_bundle: None,
            channel_id: "channel-ticket-retry".to_owned(),
            model_id: "model-ticket-retry".to_owned(),
            route_generation: 1,
        }
    }

    pub(super) fn running_ticket_for_request(
        request: &SidecarFormalSubmitRequest,
        request_binding_sha256: String,
        target_journal_binding_sha256: String,
    ) -> FormalModelStepTicket {
        let mut ticket = failed_model_ticket_fixture();
        ticket.request_binding_sha256 = request_binding_sha256;
        ticket.expected_output_kind = "proposal".to_owned();
        ticket.job_ref.run_id = request.run_id.clone();
        ticket.job_ref.job_id = request.job_id.clone();
        ticket.job_ref.step_id = request.step_id.clone();
        ticket.job_ref.attempt = request.attempt - 1;
        ticket.job_ref.timezone_name = request.timezone_name.clone();
        ticket.job_ref.window_start_unix_ms = request.window_start_unix_ms;
        ticket.job_ref.window_end_exclusive_unix_ms = request.window_end_exclusive_unix_ms;
        ticket.job_ref.generation = request.generation;
        ticket.job_ref.supersedes_run_id = request.supersedes_run_id.clone();
        ticket.job_ref.supersession_kind = request.supersession_kind;
        ticket.job_ref.source_fingerprint_sha256 = request.source_fingerprint_sha256.clone();
        ticket.job_ref.target_journal_binding_sha256 = target_journal_binding_sha256;
        ticket.job_ref.beichen_run_id = "beichen-legacy-running".to_owned();
        ticket.terminal_error_code = None;
        ticket
    }

    fn target_snapshot_checkpoint_fixture(
        artifacts: &FormalHostArtifactStore,
        request: &SidecarFormalSubmitRequest,
    ) -> FormalTargetSnapshotCheckpoint {
        let save = |value: &Value| {
            let (artifact_ref, file_sha256) = artifacts.save_json(value).expect("durable frozen target");
            FormalFrozenTargetArtifact {
                artifact_ref, file_sha256,
                total_bytes: target_artifact_size(value).expect("exact target bytes"),
            }
        };
        FormalTargetSnapshotCheckpoint {
            schema_version: 1, run_id: request.run_id.clone(), job_id: request.job_id.clone(),
            workspace_id: request.workspace_id.clone(), step_id: request.step_id.clone(),
            generation: request.generation, source_manifest_sha256: request.source_manifest_sha256.clone(),
            request_binding_sha256: formal_submit_recovery_binding_sha256(request).expect("frozen binding"),
            formal_table_rows: request.formal_table_rows.as_ref().map(save),
            relationship_subjects: request.relationship_subjects.as_ref().map(save),
        }
    }

    #[test]
    fn formal_target_checkpoint_reuses_exact_artifacts_after_retry_and_restart() {
        let (artifacts, root) = test_artifact_store();
        let mut original = retry_submit_request_fixture(2);
        original.task_kind = "daily_event".to_owned();
        original.formal_table_rows = Some(json!({"events": (0..10_001).map(|index| {
            json!({"record_id": format!("event-{index:05}"), "revision": 7})
        }).collect::<Vec<_>>()}));
        let saved = target_snapshot_checkpoint_fixture(&artifacts, &original);
        let mut checkpoint = FormalRunCheckpoint {
            run_id: original.run_id.clone(), ..FormalRunCheckpoint::default()
        };
        checkpoint.frozen_target_snapshots.insert(original.step_id.clone(), saved);
        artifacts.save_checkpoint(&mut checkpoint).expect("checkpoint published after artifacts");
        let restarted = FormalHostArtifactStore::new(root.clone()).expect("restart store");
        let restored = restarted.load_checkpoint(&original.run_id).expect("restart checkpoint");
        let mut retry = original.clone();
        retry.attempt = 8;
        retry.formal_table_rows = Some(json!({"events": [{"record_id": "new-live-row", "revision": 99}]}));
        restore_formal_target_snapshot(
            &restarted, &restored.frozen_target_snapshots[&original.step_id], &original.step_id, &mut retry,
        ).expect("retry uses only frozen input");
        assert_eq!(retry.formal_table_rows, original.formal_table_rows);
        assert_eq!(retry.target_journal_binding, original.target_journal_binding);
        assert_eq!(formal_submit_recovery_binding_sha256(&retry).expect("retry binding"),
            formal_submit_recovery_binding_sha256(&original).expect("original binding"));
        let mut wrong_step = retry;
        wrong_step.step_id = "different-step".to_owned();
        assert!(restore_formal_target_snapshot(
            &restarted, &restored.frozen_target_snapshots[&original.step_id], &original.step_id, &mut wrong_step,
        ).is_err());
        fs::remove_dir_all(root).expect("cleanup isolated artifacts");
    }

    #[test]
    fn formal_target_checkpoint_missing_or_corrupt_artifact_fails_closed() {
        let (artifacts, root) = test_artifact_store();
        let mut request = retry_submit_request_fixture(2);
        request.task_kind = "daily_event".to_owned();
        request.formal_table_rows = Some(json!({"events": [{"record_id": "frozen", "revision": 3}]}));
        let saved = target_snapshot_checkpoint_fixture(&artifacts, &request);
        let artifact = saved.formal_table_rows.as_ref().expect("target descriptor");
        let file = root.join(format!("{}.json", artifact.file_sha256));
        fs::write(&file, b"{}").expect("corrupt isolated artifact");
        assert!(restore_formal_target_snapshot(&artifacts, &saved, &request.step_id.clone(), &mut request).is_err());
        fs::remove_file(file).expect("remove isolated artifact");
        assert!(restore_formal_target_snapshot(&artifacts, &saved, &request.step_id.clone(), &mut request).is_err());
        fs::remove_dir_all(root).expect("cleanup isolated artifacts");
    }

    #[test]
    fn formal_target_legacy_mismatch_preserves_terminal_ticket_and_retry_history() {
        let mut original = retry_submit_request_fixture(2);
        original.task_kind = "daily_event".to_owned();
        original.formal_table_rows = Some(json!({"events": [{"record_id": "event-1", "revision": 1}]}));
        let binding = formal_submit_recovery_binding_sha256(&original).expect("original input binding");
        let journal = canonical_value_sha256(&serde_json::to_value(&original.target_journal_binding)
            .expect("journal value")).expect("journal hash");
        let mut ticket = running_ticket_for_request(&original, binding.clone(), journal);
        ticket.terminal_error_code = Some("HUB-AGENT-PROTOCOL-INVALID".to_owned());
        let mut checkpoint = FormalRunCheckpoint { run_id: original.run_id.clone(), ..FormalRunCheckpoint::default() };
        checkpoint.pending_model_steps.insert(original.step_id.clone(), ticket.clone());
        checkpoint.model_step_attempt_history.insert(original.step_id.clone(), vec![FormalModelStepAttemptHistory {
            ticket, terminal_state: "failed".to_owned(), terminal_error_code: Some("HUB-AGENT-PROTOCOL-INVALID".to_owned()),
            retryable: true, cancel_confirmed: false, archived_at_unix_ms: 3,
        }]);
        assert_eq!(validate_formal_target_retry_tickets(&checkpoint, &original.step_id, &original)
            .expect("exact legacy input may be adopted"), binding);
        let before = serde_json::to_value(&checkpoint).expect("old checkpoint state");
        assert!(before.get("frozen_target_snapshots").is_none(), "default field preserves old checkpoint checksum");
        let mut changed = original;
        changed.formal_table_rows.as_mut().expect("target rows")["events"][0]["revision"] = json!(2);
        let error = validate_formal_target_retry_tickets(&checkpoint, &changed.step_id, &changed)
            .expect_err("a newly observed target is not the old request");
        assert_eq!(error.code, "xingshi.formal_checkpoint_integrity_mismatch");
        assert_eq!(serde_json::to_value(&checkpoint).expect("retained checkpoint"), before);
        checkpoint.pending_model_steps.clear();
        assert!(validate_formal_target_retry_tickets(&checkpoint, &changed.step_id, &changed).is_err(),
            "archived retry history alone retains the original binding");
    }

    #[test]
    fn formal_target_snapshot_prepared_and_completed_outputs_skip_live_freeze() {
        let source = include_str!("xingshi_formal.rs");
        let body = source.split_once("fn prepare_formal_target_snapshot<R: Runtime>(")
            .expect("target snapshot helper").1.split_once("fn formal_submit_request(")
            .expect("next helper").0;
        let first_return = body.find("return Ok(());").expect("saved output fast path");
        assert!(body[..first_return].contains("checkpoint.completed_model_steps.contains_key(checkpoint_key)"));
        assert!(body[..first_return].contains("checkpoint.prepared_model_steps.contains_key(checkpoint_key)"));
        assert!(first_return < body.find("restore_formal_target_snapshot(").expect("artifact recovery"));
        assert!(first_return < body.find("freeze_formal_target_materials(").expect("live target freeze"));
        let adoption = body.find("validate_formal_target_retry_tickets(").expect("legacy binding check");
        let publication = body.find("handler.save_json_fenced(").expect("fenced artifact publication");
        assert!(adoption < publication);
        assert!(body.contains("handler.save_checkpoint_fenced(context, checkpoint)"));
    }

    #[test]
    fn formal_target_subject_accumulation_has_no_row_or_model_page_gate() {
        let mut subjects = BTreeMap::new();
        let mut bytes = target_artifact_size(&json!({"subjects": []})).expect("empty artifact bytes");
        for index in 0..10_001 {
            let mut record = relationship_hit_fixture(&format!("record-{index}"), &format!("person-{index}"));
            if index == 0 { record.temporary_notes = Some("n".repeat(60_000)); }
            let (identity, value) = frozen_relationship_subject_from_record(&record).expect("legal relationship");
            if index == 0 { assert!(target_artifact_size(&value).expect("large row bytes") > 40_960); }
            merge_bounded_frozen_relationship_subject(&mut subjects, &mut bytes, identity, value)
                .expect("complete target accumulation");
        }
        assert_eq!(subjects.len(), 10_001);
        let value = json!({"subjects": subjects.into_values().collect::<Vec<_>>()});
        assert_eq!(target_artifact_size(&value).expect("final artifact bytes"), bytes);
        let mut overflow = BTreeMap::new();
        let mut bytes = yichen_xingshi_runtime::FORMAL_TARGET_ARTIFACT_MAX_BYTES;
        let (identity, value) = frozen_relationship_subject_from_record(&relationship_hit_fixture("r", "p"))
            .expect("subject");
        let error = merge_bounded_frozen_relationship_subject(&mut overflow, &mut bytes, identity, value)
            .expect_err("capacity overflow is explicit, not a partial view");
        assert_eq!(error.code, "xingshi.formal.target_artifact_bytes_exceeded");
    }

    #[test]
    fn terminal_model_ticket_retry_preserves_history_and_successful_material() {
        let key = "03-daily-event";
        let mut checkpoint = FormalRunCheckpoint {
            run_id: "run-ticket-retry".to_owned(),
            ..FormalRunCheckpoint::default()
        };
        checkpoint
            .pending_model_steps
            .insert(key.to_owned(), failed_model_ticket_fixture());
        let saved = FormalModelStepCheckpoint {
            input_sha256: "1".repeat(64),
            output_kind: "proposal".to_owned(),
            output_ref: "saved-output".to_owned(),
            output_sha256: "2".repeat(64),
            beichen_run_id: "beichen-success".to_owned(),
            host_artifact_ref: "saved-artifact".to_owned(),
            host_artifact_file_sha256: "3".repeat(64),
        };
        checkpoint
            .completed_model_steps
            .insert("03-weekly-journal-write".to_owned(), saved.clone());
        let successful_before = serde_json::to_value(&checkpoint.completed_model_steps).expect("expected a value in test terminal model ticket retry preserves history and successful material");
        assert!(!archive_failed_model_ticket_for_retry(
            &mut checkpoint,
            key,
            1,
            10
        ));
        assert!(!archive_failed_model_ticket_for_retry(
            &mut checkpoint,
            key,
            0,
            10
        ));
        assert!(archive_failed_model_ticket_for_retry(
            &mut checkpoint,
            key,
            5,
            10
        ));
        assert!(checkpoint.pending_model_steps.is_empty());
        let history = &checkpoint.model_step_attempt_history[key];
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].ticket.job_ref.attempt, 1);
        assert_eq!(history[0].terminal_state, "failed");
        assert!(!history[0].retryable);
        assert_eq!(
            history[0].terminal_error_code.as_deref(),
            Some("HUB-AGENT-PROTOCOL-INVALID")
        );
        assert!(!history[0].cancel_confirmed);
        assert_eq!(
            serde_json::to_value(&checkpoint.completed_model_steps).expect("expected a value in test terminal model ticket retry preserves history and successful material"),
            successful_before
        );
        assert!(
            serde_json::to_value(&checkpoint).expect("expected a value in test terminal model ticket retry preserves history and successful material")["model_step_attempt_history"][key][0]
                .get("retryable")
                .is_none()
        );

        let bytes = serde_json::to_vec(&checkpoint).expect("expected a value in test terminal model ticket retry preserves history and successful material");
        let stored = StoredFormalRunCheckpoint {
            schema_version: 1,
            checkpoint_sha256: sha256_bytes(&bytes),
            checkpoint,
        };
        let mut restored =
            decode_checkpoint(&serde_json::to_vec(&stored).expect("expected a value in test terminal model ticket retry preserves history and successful material"), "run-ticket-retry").expect("expected a value in test terminal model ticket retry preserves history and successful material");
        assert_eq!(restored.model_step_attempt_history[key].len(), 1);
        assert!(!archive_failed_model_ticket_for_retry(
            &mut restored,
            key,
            5,
            11
        ));

        let mut new_ticket = failed_model_ticket_fixture();
        new_ticket.job_ref.attempt = 5;
        new_ticket.job_ref.beichen_run_id = "beichen-new-attempt".to_owned();
        new_ticket.terminal_error_code = None;
        restored
            .pending_model_steps
            .insert(key.to_owned(), new_ticket);
        assert!(!archive_failed_model_ticket_for_retry(
            &mut restored,
            key,
            6,
            12
        ));
        assert_eq!(
            restored.pending_model_steps[key].job_ref.beichen_run_id,
            "beichen-new-attempt"
        );
        restored.pending_model_steps.remove(key);
        restored.completed_model_steps.insert(key.to_owned(), saved);
        assert!(!archive_failed_model_ticket_for_retry(
            &mut restored,
            key,
            6,
            13
        ));
        assert_eq!(restored.completed_model_steps.len(), 2);
        assert_eq!(restored.model_step_attempt_history[key].len(), 1);
    }

    #[test]
    fn retry_continuation_uses_latest_retryable_physical_run_only() {
        let key = "03-daily-event";
        let mut old = failed_model_ticket_fixture();
        old.job_ref.beichen_run_id = "beichen-attempt-1".to_owned();
        let mut latest = failed_model_ticket_fixture();
        latest.job_ref.attempt = 2;
        latest.job_ref.beichen_run_id = "beichen-attempt-2".to_owned();
        let mut permanent = failed_model_ticket_fixture();
        permanent.job_ref.attempt = 4;
        permanent.job_ref.beichen_run_id = "beichen-attempt-4".to_owned();
        let mut legacy_unconfirmed_timeout = failed_model_ticket_fixture();
        legacy_unconfirmed_timeout.job_ref.attempt = 3;
        legacy_unconfirmed_timeout.job_ref.beichen_run_id = "beichen-attempt-3".to_owned();
        let mut checkpoint = FormalRunCheckpoint::default();
        checkpoint.model_step_attempt_history.insert(
            key.to_owned(),
            vec![
                FormalModelStepAttemptHistory {
                    ticket: old,
                    terminal_state: "timed_out".to_owned(),
                    terminal_error_code: Some("xingshi.formal_sidecar_timeout".to_owned()),
                    retryable: false,
                    cancel_confirmed: true,
                    archived_at_unix_ms: 1,
                },
                FormalModelStepAttemptHistory {
                    ticket: latest,
                    terminal_state: "failed".to_owned(),
                    terminal_error_code: Some("HUB-LLM-INVOCATION-TIMEOUT".to_owned()),
                    retryable: true,
                    cancel_confirmed: false,
                    archived_at_unix_ms: 2,
                },
                FormalModelStepAttemptHistory {
                    ticket: legacy_unconfirmed_timeout,
                    terminal_state: "timed_out".to_owned(),
                    terminal_error_code: Some("xingshi.formal_sidecar_timeout".to_owned()),
                    retryable: false,
                    cancel_confirmed: false,
                    archived_at_unix_ms: 3,
                },
                FormalModelStepAttemptHistory {
                    ticket: permanent,
                    terminal_state: "failed".to_owned(),
                    terminal_error_code: Some("HUB-AGENT-PROTOCOL-INVALID".to_owned()),
                    retryable: false,
                    cancel_confirmed: false,
                    archived_at_unix_ms: 4,
                },
            ],
        );

        assert_eq!(
            formal_retry_continuation_source(&checkpoint, key, 5).as_deref(),
            Some("beichen-attempt-2")
        );
        assert_eq!(
            formal_retry_continuation_source(&checkpoint, key, 2).as_deref(),
            Some("beichen-attempt-1")
        );
        assert_eq!(formal_retry_continuation_source(&checkpoint, key, 1), None);
        assert_eq!(
            formal_retry_continuation_source(&checkpoint, "other", 5),
            None
        );
    }

    #[test]
    fn retry_continuation_uses_latest_uncertain_failed_source_only() {
        let key = "03-daily-event";
        let mut old_uncertain = failed_model_ticket_fixture();
        old_uncertain.job_ref.beichen_run_id = "beichen-uncertain-attempt-1".to_owned();
        old_uncertain.terminal_error_code = Some(HUB_AGENT_MODEL_INVOCATION_UNCERTAIN.to_owned());
        let mut latest_uncertain = failed_model_ticket_fixture();
        latest_uncertain.job_ref.attempt = 2;
        latest_uncertain.job_ref.beichen_run_id = "beichen-uncertain-attempt-2".to_owned();
        latest_uncertain.terminal_error_code =
            Some(HUB_AGENT_MODEL_INVOCATION_UNCERTAIN.to_owned());
        let mut permanent = failed_model_ticket_fixture();
        permanent.job_ref.attempt = 4;
        permanent.job_ref.beichen_run_id = "beichen-permanent-attempt-4".to_owned();
        let mut checkpoint = FormalRunCheckpoint::default();
        checkpoint.model_step_attempt_history.insert(
            key.to_owned(),
            vec![
                FormalModelStepAttemptHistory {
                    ticket: old_uncertain,
                    terminal_state: "failed".to_owned(),
                    terminal_error_code: Some(HUB_AGENT_MODEL_INVOCATION_UNCERTAIN.to_owned()),
                    retryable: false,
                    cancel_confirmed: false,
                    archived_at_unix_ms: 1,
                },
                FormalModelStepAttemptHistory {
                    ticket: latest_uncertain,
                    terminal_state: "failed".to_owned(),
                    terminal_error_code: Some(HUB_AGENT_MODEL_INVOCATION_UNCERTAIN.to_owned()),
                    retryable: false,
                    cancel_confirmed: false,
                    archived_at_unix_ms: 2,
                },
                FormalModelStepAttemptHistory {
                    ticket: permanent,
                    terminal_state: "failed".to_owned(),
                    terminal_error_code: Some("HUB-AGENT-PROTOCOL-INVALID".to_owned()),
                    retryable: false,
                    cancel_confirmed: false,
                    archived_at_unix_ms: 3,
                },
            ],
        );

        assert_eq!(
            formal_retry_continuation_source(&checkpoint, key, 5).as_deref(),
            Some("beichen-uncertain-attempt-2")
        );
        assert_eq!(
            formal_retry_continuation_source(&checkpoint, key, 2).as_deref(),
            Some("beichen-uncertain-attempt-1")
        );

        let mut permanent_only = FormalRunCheckpoint::default();
        permanent_only.model_step_attempt_history.insert(
            key.to_owned(),
            vec![FormalModelStepAttemptHistory {
                ticket: failed_model_ticket_fixture(),
                terminal_state: "failed".to_owned(),
                terminal_error_code: Some("HUB-AGENT-PROTOCOL-INVALID".to_owned()),
                retryable: false,
                cancel_confirmed: false,
                archived_at_unix_ms: 4,
            }],
        );
        assert_eq!(
            formal_retry_continuation_source(&permanent_only, key, 5),
            None
        );
    }

    #[test]
    fn legacy_unconfirmed_timeout_restores_running_ticket_across_restart() {
        let key = "03-daily-event";
        let request = retry_submit_request_fixture(2);
        let request_binding_sha256 = formal_submit_recovery_binding_sha256(&request).expect("expected a value in test legacy unconfirmed timeout restores running ticket across restart");
        let target_journal_binding_sha256 =
            canonical_value_sha256(&serde_json::to_value(&request.target_journal_binding).expect("expected a value in test legacy unconfirmed timeout restores running ticket across restart"))
                .expect("expected a value in test legacy unconfirmed timeout restores running ticket across restart");
        let ticket = running_ticket_for_request(
            &request,
            request_binding_sha256.clone(),
            target_journal_binding_sha256.clone(),
        );
        let mut checkpoint = FormalRunCheckpoint {
            run_id: request.run_id.clone(),
            ..FormalRunCheckpoint::default()
        };
        checkpoint.model_step_attempt_history.insert(
            key.to_owned(),
            vec![FormalModelStepAttemptHistory {
                ticket,
                terminal_state: "timed_out".to_owned(),
                terminal_error_code: Some("xingshi.formal_sidecar_timeout".to_owned()),
                retryable: false,
                cancel_confirmed: false,
                archived_at_unix_ms: 10,
            }],
        );

        let checkpoint_bytes = serde_json::to_vec(&checkpoint).expect("expected a value in test legacy unconfirmed timeout restores running ticket across restart");
        let stored = StoredFormalRunCheckpoint {
            schema_version: 1,
            checkpoint_sha256: sha256_bytes(&checkpoint_bytes),
            checkpoint,
        };
        let mut restarted =
            decode_checkpoint(&serde_json::to_vec(&stored).expect("expected a value in test legacy unconfirmed timeout restores running ticket across restart"), &request.run_id).expect("expected a value in test legacy unconfirmed timeout restores running ticket across restart");
        assert!(
            restore_legacy_unconfirmed_timeout_ticket(
                &mut restarted,
                key,
                &request,
                "proposal",
                &request_binding_sha256,
                &target_journal_binding_sha256,
            )
            .expect("expected a value in test legacy unconfirmed timeout restores running ticket across restart")
        );
        assert_eq!(
            restarted.pending_model_steps[key].job_ref.beichen_run_id,
            "beichen-legacy-running"
        );
        assert!(!restarted.model_step_attempt_history.contains_key(key));
        assert_eq!(formal_retry_continuation_source(&restarted, key, 2), None);

        let restarted_bytes = serde_json::to_vec(&restarted).expect("expected a value in test legacy unconfirmed timeout restores running ticket across restart");
        let persisted = StoredFormalRunCheckpoint {
            schema_version: 1,
            checkpoint_sha256: sha256_bytes(&restarted_bytes),
            checkpoint: restarted,
        };
        let mut restarted_again =
            decode_checkpoint(&serde_json::to_vec(&persisted).expect("expected a value in test legacy unconfirmed timeout restores running ticket across restart"), &request.run_id).expect("expected a value in test legacy unconfirmed timeout restores running ticket across restart");
        assert!(
            !restore_legacy_unconfirmed_timeout_ticket(
                &mut restarted_again,
                key,
                &request,
                "proposal",
                &request_binding_sha256,
                &target_journal_binding_sha256,
            )
            .expect("expected a value in test legacy unconfirmed timeout restores running ticket across restart")
        );
        assert_eq!(
            restarted_again.pending_model_steps[key]
                .job_ref
                .beichen_run_id,
            "beichen-legacy-running"
        );
    }

    #[test]
    fn newer_retry_history_prevents_restoring_an_older_legacy_timeout() {
        let key = "03-daily-event";
        let request = retry_submit_request_fixture(4);
        let request_binding_sha256 = formal_submit_recovery_binding_sha256(&request).expect("expected a value in test newer retry history prevents restoring an older legacy timeout");
        let target_journal_binding_sha256 =
            canonical_value_sha256(&serde_json::to_value(&request.target_journal_binding).expect("expected a value in test newer retry history prevents restoring an older legacy timeout"))
                .expect("expected a value in test newer retry history prevents restoring an older legacy timeout");
        let mut latest_controlled = running_ticket_for_request(
            &request,
            request_binding_sha256.clone(),
            target_journal_binding_sha256.clone(),
        );
        latest_controlled.job_ref.beichen_run_id = "beichen-controlled-attempt-3".to_owned();
        let mut retryable = latest_controlled.clone();
        retryable.job_ref.attempt = 2;
        retryable.job_ref.beichen_run_id = "beichen-retryable-attempt-2".to_owned();
        let mut legacy = latest_controlled.clone();
        legacy.job_ref.attempt = 1;
        legacy.job_ref.beichen_run_id = "beichen-legacy-attempt-1".to_owned();
        let mut checkpoint = FormalRunCheckpoint::default();
        // Deliberately store by neither attempt nor archive order. Selection is by global attempt.
        checkpoint.model_step_attempt_history.insert(
            key.to_owned(),
            vec![
                FormalModelStepAttemptHistory {
                    ticket: latest_controlled,
                    terminal_state: "timed_out".to_owned(),
                    terminal_error_code: Some("xingshi.formal_sidecar_timeout".to_owned()),
                    retryable: true,
                    cancel_confirmed: true,
                    archived_at_unix_ms: 30,
                },
                FormalModelStepAttemptHistory {
                    ticket: retryable,
                    terminal_state: "failed".to_owned(),
                    terminal_error_code: Some("HUB-LLM-INVOCATION-TIMEOUT".to_owned()),
                    retryable: true,
                    cancel_confirmed: false,
                    archived_at_unix_ms: 20,
                },
                FormalModelStepAttemptHistory {
                    ticket: legacy,
                    terminal_state: "timed_out".to_owned(),
                    terminal_error_code: Some("xingshi.formal_sidecar_timeout".to_owned()),
                    retryable: false,
                    cancel_confirmed: false,
                    archived_at_unix_ms: 10,
                },
            ],
        );

        assert!(
            !restore_legacy_unconfirmed_timeout_ticket(
                &mut checkpoint,
                key,
                &request,
                "proposal",
                &request_binding_sha256,
                &target_journal_binding_sha256,
            )
            .expect("expected a value in test newer retry history prevents restoring an older legacy timeout")
        );
        assert!(!checkpoint.pending_model_steps.contains_key(key));
        assert_eq!(checkpoint.model_step_attempt_history[key].len(), 3);
        assert_eq!(
            formal_retry_continuation_source(&checkpoint, key, request.attempt).as_deref(),
            Some("beichen-controlled-attempt-3")
        );
    }

    #[test]
    fn legacy_unconfirmed_timeout_binding_mismatch_fails_before_restore() {
        let key = "03-daily-event";
        let request = retry_submit_request_fixture(2);
        let request_binding_sha256 = formal_submit_recovery_binding_sha256(&request).expect("expected a value in test legacy unconfirmed timeout binding mismatch fails before restore");
        let target_journal_binding_sha256 =
            canonical_value_sha256(&serde_json::to_value(&request.target_journal_binding).expect("expected a value in test legacy unconfirmed timeout binding mismatch fails before restore"))
                .expect("expected a value in test legacy unconfirmed timeout binding mismatch fails before restore");
        let mut ticket = running_ticket_for_request(
            &request,
            request_binding_sha256.clone(),
            target_journal_binding_sha256.clone(),
        );
        ticket.request_binding_sha256 = "0".repeat(64);
        let mut checkpoint = FormalRunCheckpoint::default();
        checkpoint.model_step_attempt_history.insert(
            key.to_owned(),
            vec![FormalModelStepAttemptHistory {
                ticket,
                terminal_state: "timed_out".to_owned(),
                terminal_error_code: Some("xingshi.formal_sidecar_timeout".to_owned()),
                retryable: false,
                cancel_confirmed: false,
                archived_at_unix_ms: 10,
            }],
        );

        let failure = restore_legacy_unconfirmed_timeout_ticket(
            &mut checkpoint,
            key,
            &request,
            "proposal",
            &request_binding_sha256,
            &target_journal_binding_sha256,
        )
        .expect_err("mismatched legacy ticket must fail closed");
        assert_eq!(failure.code, "xingshi.formal_checkpoint_integrity_mismatch");
        assert!(!checkpoint.pending_model_steps.contains_key(key));
        assert_eq!(checkpoint.model_step_attempt_history[key].len(), 1);
    }

    #[test]
    fn poll_timeout_keeps_original_ticket_unless_controlled_cancel_is_confirmed() {
        let key = "03-daily-event";
        let mut ticket = failed_model_ticket_fixture();
        ticket.terminal_error_code = None;
        let mut checkpoint = FormalRunCheckpoint::default();
        checkpoint
            .pending_model_steps
            .insert(key.to_owned(), ticket);

        assert!(!archive_poll_timeout_ticket(
            &mut checkpoint,
            key,
            false,
            10,
        ));
        assert!(checkpoint.pending_model_steps.contains_key(key));
        assert!(!checkpoint.model_step_attempt_history.contains_key(key));

        assert!(archive_poll_timeout_ticket(&mut checkpoint, key, true, 11,));
        assert!(!checkpoint.pending_model_steps.contains_key(key));
        let history = &checkpoint.model_step_attempt_history[key];
        assert_eq!(history.len(), 1);
        assert!(history[0].retryable);
        assert!(history[0].cancel_confirmed);
    }

    #[test]
    fn formal_model_poll_budget_follows_the_agent_active_deadline() {
        let started_at = Instant::now();
        let agent_timeout = Duration::from_secs(86_405);
        let mut clock = FormalModelPollClock::new(started_at);

        assert_eq!(formal_model_poll_progress_total(agent_timeout), 345_620);
        assert!(
            formal_model_poll_remaining(
                &mut clock,
                agent_timeout,
                started_at + Duration::from_secs(601),
                Some("running"),
            )
            .is_some(),
            "the removed 600 second poll ceiling must not cancel a valid multi-model run",
        );
        assert!(
            formal_model_poll_remaining(
                &mut clock,
                agent_timeout,
                started_at + agent_timeout,
                Some("running"),
            )
            .is_none(),
            "the configured Agent deadline remains bounded",
        );
    }

    #[test]
    fn formal_model_poll_initial_queue_does_not_spend_active_budget() {
        let started_at = Instant::now();
        let timeout = Duration::from_secs(10);
        let mut clock = FormalModelPollClock::new(started_at);
        for seconds in [100_000, 200_000] {
            assert_eq!(
                formal_model_poll_remaining(
                    &mut clock,
                    timeout,
                    started_at + Duration::from_secs(seconds),
                    Some("queued"),
                ),
                Some(SIDECAR_POLL_INTERVAL),
            );
        }
        assert_eq!(clock.active_elapsed, Duration::ZERO);
        assert_eq!(
            formal_model_poll_remaining(
                &mut clock,
                timeout,
                started_at + Duration::from_secs(200_001),
                Some("running"),
            ),
            Some(timeout),
        );
        assert_eq!(
            formal_model_poll_remaining(
                &mut clock,
                timeout,
                started_at + Duration::from_secs(200_003),
                Some("running"),
            ),
            Some(Duration::from_secs(8)),
        );
    }

    #[test]
    fn formal_model_poll_multiple_yields_preserve_cumulative_active_budget() {
        let started_at = Instant::now();
        let timeout = Duration::from_secs(10);
        let mut clock = FormalModelPollClock::new(started_at);
        for (seconds, status, expected_active) in [
            (3, "running", 3),
            (4, "queued", 3),
            (1_000, "queued", 3),
            (1_001, "running", 3),
            (1_005, "running", 7),
            (1_006, "queued", 7),
            (5_000, "queued", 7),
            (5_001, "running", 7),
        ] {
            assert!(formal_model_poll_remaining(
                &mut clock,
                timeout,
                started_at + Duration::from_secs(seconds),
                Some(status),
            )
            .is_some());
            assert_eq!(clock.active_elapsed, Duration::from_secs(expected_active));
        }
        assert!(formal_model_poll_remaining(
            &mut clock,
            timeout,
            started_at + Duration::from_secs(5_004),
            Some("running"),
        )
        .is_none());
        assert_eq!(clock.active_elapsed, timeout);
        assert_eq!(
            formal_model_poll_remaining(
                &mut clock,
                timeout,
                started_at + Duration::from_secs(9_000),
                Some("queued"),
            ),
            Some(SIDECAR_POLL_INTERVAL),
        );
        assert_eq!(clock.active_elapsed, timeout);
        assert!(formal_model_poll_remaining(
            &mut clock,
            timeout,
            started_at + Duration::from_secs(9_001),
            Some("running"),
        )
        .is_none());
    }

    #[test]
    fn formal_model_poll_unknown_status_does_not_inherit_queued_exemption() {
        let started_at = Instant::now();
        let timeout = Duration::from_secs(10);
        for status in [None, Some("unknown"), Some("waiting_for_input"), Some("Queued")] {
            let mut clock = FormalModelPollClock::new(started_at);
            assert!(formal_model_poll_remaining(
                &mut clock,
                timeout,
                started_at + Duration::from_secs(1_000),
                Some("queued"),
            )
            .is_some());
            assert!(formal_model_poll_remaining(
                &mut clock,
                timeout,
                started_at + Duration::from_secs(1_011),
                status,
            )
            .is_none());
            assert_eq!(clock.active_elapsed, Duration::from_secs(11));
            assert!(!clock.queued);
        }
    }

    #[test]
    fn formal_model_poll_legacy_pending_is_not_confirmed_queue() {
        let poll: SidecarFormalPollResult =
            serde_json::from_value(json!({"state": "pending"})).expect("legacy poll");
        assert!(poll.beichen_status.is_none());
        let queued: SidecarFormalPollResult =
            serde_json::from_value(json!({"state": "pending", "beichen_status": "queued"}))
                .expect("current queued poll");
        assert_eq!(queued.beichen_status.as_deref(), Some("queued"));
        let started_at = Instant::now();
        let timeout = Duration::from_secs(10);
        let mut clock = FormalModelPollClock::new(started_at);
        assert!(formal_model_poll_remaining(
            &mut clock,
            timeout,
            started_at + timeout,
            poll.beichen_status.as_deref(),
        )
        .is_none());
    }

    #[test]
    fn formal_model_poll_terminal_receipts_precede_fallback_deadline() {
        let source = include_str!("xingshi_formal.rs");
        let body = source
            .split("fn run_formal_model_step<R: Runtime>(")
            .nth(1)
            .expect("model step")
            .split("struct FormalHostArtifactStore")
            .next()
            .expect("poll body");
        let (before_dispatch, dispatch) = body
            .split_once("match poll.state.as_str() {")
            .expect("receipt dispatch");
        assert!(before_dispatch.contains("loop {"));
        assert!(!before_dispatch.contains("formal_model_poll_remaining("));
        let (pending_arm, terminal_arms) = dispatch
            .split_once("\"succeeded\" => {")
            .expect("success receipt");
        assert!(pending_arm.contains("formal_model_poll_remaining("));
        assert!(!terminal_arms.contains("formal_model_poll_remaining("));
        assert!(terminal_arms.contains("\"failed\" => {"));
        assert!(terminal_arms.contains("\"xingshi.formal_poll_state_invalid\""));
    }

    #[test]
    fn terminal_ticket_is_retired_before_a_corrected_request_changes_its_binding() {
        let key = "analysis-l01-0001";
        let mut checkpoint = FormalRunCheckpoint {
            run_id: "run-ticket-retry".to_owned(),
            ..FormalRunCheckpoint::default()
        };
        let ticket = failed_model_ticket_fixture();
        let corrected_request_binding = "e".repeat(64);
        assert_ne!(ticket.request_binding_sha256, corrected_request_binding);
        checkpoint
            .pending_model_steps
            .insert(key.to_owned(), ticket);

        assert!(archive_failed_model_ticket_for_retry(
            &mut checkpoint,
            key,
            2,
            20
        ));
        assert!(!checkpoint.pending_model_steps.contains_key(key));
        assert_eq!(checkpoint.model_step_attempt_history[key].len(), 1);
        assert_eq!(
            checkpoint.model_step_attempt_history[key][0]
                .ticket
                .request_binding_sha256,
            "a".repeat(64)
        );
    }

    #[test]
    fn failure_diagnostic_checkpoint_read_never_repairs_backup_only_state() {
        let (store, root) = test_artifact_store();
        let mut checkpoint = FormalRunCheckpoint {
            run_id: "run-failure-read".to_owned(),
            ..FormalRunCheckpoint::default()
        };
        store.save_checkpoint(&mut checkpoint).expect("first save");
        store.save_checkpoint(&mut checkpoint).expect("second save");
        let target = store
            .checkpoint_path(&checkpoint.run_id)
            .expect("target path");
        let backup = store
            .checkpoint_backup_path(&checkpoint.run_id)
            .expect("backup path");
        let backup_before = fs::read(&backup).expect("backup bytes");
        fs::remove_file(&target).expect("leave backup only");

        let observed = store
            .inspect_checkpoint_read_only(&checkpoint.run_id)
            .expect("read backup without repair");

        assert_eq!(observed.run_id, checkpoint.run_id);
        assert!(
            !target.exists(),
            "read-only inspection must not restore primary"
        );
        assert_eq!(fs::read(&backup).expect("backup unchanged"), backup_before);
        fs::remove_dir_all(root).expect("cleanup artifact root");
    }

    #[test]
    fn failure_diagnostic_rejects_oversized_checkpoint_without_mutation() {
        let (store, root) = test_artifact_store();
        let run_id = "run-failure-oversized";
        let target = store.checkpoint_path(run_id).expect("target path");
        let oversized = vec![b'x'; MAX_FORMAL_DIAGNOSTIC_CHECKPOINT_BYTES as usize + 1];
        fs::write(&target, &oversized).expect("oversized fixture");

        assert_eq!(
            store
                .inspect_checkpoint_read_only(run_id)
                .expect_err("oversized diagnostic checkpoint must fail"),
            "xingshi.formal_checkpoint_unavailable"
        );
        assert_eq!(fs::read(&target).expect("fixture unchanged"), oversized);
        fs::remove_dir_all(root).expect("cleanup artifact root");
    }

    #[test]
    fn failure_diagnostic_never_activates_storage_or_reuses_poll() {
        let source = include_str!("xingshi_formal.rs");
        let body = source
            .split_once("pub(crate) fn xingshi_formal_failure_diagnostic_for_authenticated_owner(")
            .expect("failure diagnostic")
            .1
            .split_once("#[tauri::command]")
            .expect("next command")
            .0;
        assert!(body.contains("authenticated_workspace_database_key_for_person"));
        assert!(body.contains("xingshi_formal_if_initialized"));
        assert!(body.contains("inspect_checkpoint_read_only"));
        assert!(body.contains("actor_id: job.created_by.clone()"));
        for forbidden in [
            "ensure_authenticated_resource_store",
            "ensure_formal_postgres_workspace",
            ".load_checkpoint(",
            "xingshi_formal_poll",
            "xingshi_formal_cancel",
        ] {
            assert!(
                !body.contains(forbidden),
                "forbidden diagnostic action {forbidden}"
            );
        }
    }

    #[test]
    fn failure_diagnostic_actual_python_producer_closes_the_typed_boundary() {
        let project_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let python = std::env::var_os("YICHEN_TEST_PYTHON").unwrap_or_else(|| "python".into());
        let output = std::process::Command::new(python).arg("-B")
            .arg(project_root.join("tests/fixtures/formal_failure_diagnostics_bridge.py"))
            .current_dir(&project_root).env("PYTHONPATH", &project_root)
            .stdin(std::process::Stdio::null()).output().expect("in-memory Python producer");
        assert!(output.status.success(), "producer failed: {}", String::from_utf8_lossy(&output.stderr));
        let cases: BTreeMap<String, Value> = serde_json::from_slice(&output.stdout).expect("producer fixtures");
        assert_eq!(cases["owner_mismatch_rejected"], true);
        for (name, value) in cases {
            if name == "owner_mismatch_rejected" { continue; }
            let typed: XingshiFormalFailureDiagnosticProjection = serde_json::from_value(value.clone())
                .unwrap_or_else(|error| panic!("case {name}: {error}"));
            assert!(valid_formal_failure_diagnostic_projection(&typed), "{name}");
            assert_eq!(serde_json::to_value(typed).unwrap(), value, "{name}");
            assert!(!value.to_string().contains("secret"));
        }
    }

    #[test]
    fn notebook_read_projection_is_passive_and_rechecks_ready_owner() {
        let source = include_str!("xingshi_formal.rs");
        let body = source.split_once("pub(crate) fn xingshi_formal_notebook_read(").unwrap().1
            .split_once("#[tauri::command]").unwrap().0;
        assert_eq!(body.matches("ensure_person_ready(&person_id)").count(), 2);
        assert!(body.contains("access.recheck(&app)"));
        assert!(body.contains("\"settings.notebook.read\", json!({})"));
        assert!(body.contains(".map_err(|error| notebook_read_failure_code(&error.code))"));
        assert!(body.contains("identity.session_changed"));
        for forbidden in ["ensure_authenticated_resource_store", "activate_person", "settings.notebook.save"] {
            assert!(!body.contains(forbidden), "passive Notebook read must not call {forbidden}");
        }
    }

    #[test]
    fn notebook_failure_mapping_preserves_only_known_content_free_codes() {
        for code in [
            "beichen.operation_busy",
            "beichen.not_ready",
            "beichen.not_running",
            "beichen.identity_owner_mismatch",
            "beichen.request_owner_mismatch",
            "beichen.request_cancelled",
            "beichen.state_unavailable",
            "beichen.request_failed",
            "beichen.request_timed_out",
            "beichen.ordinary_request_slots_exhausted",
            "beichen.runtime_not_started",
            "beichen.settings_request_invalid",
            "sidecar.handler_failed",
            "sidecar.operation_unsupported",
        ] {
            assert_eq!(notebook_read_failure_code(code), code);
            assert_eq!(notebook_save_failure_code(code), code);
        }
        for code in [
            "",
            "beichen.unknown_failure",
            "sidecar.private_exception",
            "beichen.operation_busy.secret",
            "beichen.settings_request_invalid.secret",
            "beichen.operation_busy\nprivate detail",
            "beichen.operation_busy private detail",
            r"I:\private\settings.json",
        ] {
            assert_eq!(notebook_read_failure_code(code), "xingshi.formal.notebook_read_failed");
            assert_eq!(notebook_save_failure_code(code), "xingshi.formal.notebook_save_failed");
        }
        assert_eq!(notebook_save_failure_code("notebook.active_note_revision_conflict"),
            "notebook.active_note_revision_conflict");
        assert_eq!(notebook_save_failure_code("notebook.active_note_revision_conflict.secret"),
            "xingshi.formal.notebook_save_failed");
        let source = include_str!("xingshi_formal.rs");
        let body = source.split_once("pub(crate) fn xingshi_formal_notebook_save(").unwrap().1
            .split_once("#[tauri::command]").unwrap().0;
        assert!(body.contains(".map_err(|error| notebook_save_failure_code(&error.code))"));
    }

    #[test]
    fn failure_diagnostic_projection_rejects_unbounded_codes() {
        let valid = XingshiFormalFailureDiagnosticProjection {
            schema_version: 1,
            read_only: true,
            beichen_status: "failed".to_owned(),
            outer_error_code: Some("HUB-AGENT-MODEL-FAILED".to_owned()),
            typed_terminal: None,
            legacy_terminal_error_code: None,
            detail_source: "legacy_untyped_unavailable".to_owned(),
        };
        assert!(valid_formal_failure_diagnostic_projection(&valid));
        let mut unsafe_outer = valid.clone();
        unsafe_outer.outer_error_code = Some("provider-secret".to_owned());
        assert!(!valid_formal_failure_diagnostic_projection(&unsafe_outer));
        let mut unsafe_legacy = valid.clone();
        unsafe_legacy.legacy_terminal_error_code = Some("REMOTE-999".to_owned());
        unsafe_legacy.detail_source = "legacy_runner_prefix_v1".to_owned();
        assert!(!valid_formal_failure_diagnostic_projection(&unsafe_legacy));

        let mut typed = valid.clone();
        typed.typed_terminal = Some(XingshiFormalTypedTerminalDiagnostic {
            schema_version: 1,
            source: "llm_terminal_event_v1".to_owned(),
            error_code: "REMOTE-004".to_owned(),
            error_module: "REMOTE".to_owned(),
            llm_error_retryable: true,
            llm_attempt: 3,
            timeout_subtype: None,
            queue_milliseconds: Some(125),
            total_milliseconds: Some(9_500),
            task_started_observed: true,
            stream_started_observed: true,
            stream_delta_observed: false,
            stream_reset_observed: false,
            task_progress_observed: true,
            task_failed_observed: true,
            event_history_truncated: false,
        });
        typed.detail_source = "typed_terminal_event_v1".to_owned();
        assert!(valid_formal_failure_diagnostic_projection(&typed));

        let mut typed_timeout = typed.clone();
        {
            let terminal = typed_timeout
                .typed_terminal
                .as_mut()
                .expect("typed terminal");
            terminal.error_code = "QUEUE-003".to_owned();
            terminal.error_module = "QUEUE".to_owned();
            terminal.timeout_subtype = Some("read".to_owned());
        }
        assert!(valid_formal_failure_diagnostic_projection(&typed_timeout));
        typed_timeout
            .typed_terminal
            .as_mut()
            .expect("typed terminal")
            .timeout_subtype = Some("private-provider-phase".to_owned());
        assert!(!valid_formal_failure_diagnostic_projection(&typed_timeout));

        let mut invalid_typed_attempt = typed.clone();
        invalid_typed_attempt
            .typed_terminal
            .as_mut()
            .expect("typed terminal")
            .llm_attempt = 101;
        assert!(!valid_formal_failure_diagnostic_projection(
            &invalid_typed_attempt
        ));
    }

    #[test]
    fn formal_user_cancellation_retains_unknown_original_ticket_and_retries_only_it() {
        let (artifacts, root) = test_artifact_store();
        eprintln!("formal-cancellation-test-root={}", root.display());
        let mut run = test_run();
        run.task_kind = FormalTaskKind::DailyEvent;
        run.status = FormalRunStatus::Cancelled;
        run.source_fingerprint_sha256 = Some("b".repeat(64));
        let mut job = yichen_xingshi_runtime::build_formal_job(&run,
            TraceContext::root("a".repeat(32), "b".repeat(16)).unwrap(), "person-1").unwrap();
        job.state = JobState::Cancelled;
        let mut ticket = failed_model_ticket_fixture();
        ticket.job_ref.run_id = run.run_id.clone(); ticket.job_ref.job_id = run.job_id.clone();
        ticket.job_ref.step_id = "03-daily-event".to_owned();
        ticket.job_ref.timezone_name = run.timezone_name.clone();
        ticket.job_ref.window_start_unix_ms = run.window_start_unix_ms;
        ticket.job_ref.window_end_exclusive_unix_ms = run.window_end_exclusive_unix_ms;
        ticket.job_ref.generation = run.generation;
        ticket.job_ref.supersession_kind = run.supersession_kind;
        ticket.job_ref.supersedes_run_id = run.supersedes_run_id.clone();
        ticket.job_ref.source_fingerprint_sha256 = "b".repeat(64);
        job.steps.iter_mut().find(|step| step.step_id == ticket.job_ref.step_id).unwrap().attempt = ticket.job_ref.attempt;
        let mut checkpoint = FormalRunCheckpoint { run_id: run.run_id.clone(), ..Default::default() };
        checkpoint.pending_model_steps.insert(ticket.job_ref.step_id.clone(), ticket.clone());
        artifacts.save_checkpoint(&mut checkpoint).unwrap();
        assert!(record_formal_model_cancellation(&artifacts, &run, &job, 10,
            |_| Err("beichen.formal_cancel_worker_busy".to_owned())).is_err());
        let unknown = artifacts.inspect_checkpoint_read_only(&run.run_id).unwrap();
        assert_eq!(unknown.pending_model_steps[&ticket.job_ref.step_id].job_ref, ticket.job_ref);
        assert_eq!(unknown.model_cancellation_observations[&ticket.job_ref.beichen_run_id].state, "unconfirmed");
        let restarted = FormalHostArtifactStore::new(root.clone()).unwrap();
        let mut calls = 0;
        record_formal_model_cancellation(&restarted, &run, &job, 11, |reference| {
            calls += 1; assert_eq!(reference, &ticket.job_ref); Ok("cancelled".to_owned())
        }).unwrap();
        assert_eq!(calls, 1);
        record_formal_model_cancellation(&restarted, &run, &job, 12, |_| panic!("terminal observation must not call again")).unwrap();
        let observed = restarted.inspect_checkpoint_read_only(&run.run_id).unwrap();
        assert_eq!(observed.pending_model_steps[&ticket.job_ref.step_id].job_ref, ticket.job_ref);
        assert_eq!(observed.model_cancellation_observations[&ticket.job_ref.beichen_run_id].state, "cancelled");
        let mut foreign = job; foreign.workspace_id = "foreign".to_owned();
        assert!(record_formal_model_cancellation(&restarted, &run, &foreign, 13, |_| panic!("foreign ticket is not authority")).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn basic_store_recovery_model_cancellation_is_scoped_and_reports_gaps() {
        let mut run = test_run();
        run.task_kind = FormalTaskKind::DailyEvent;
        run.period_key = "2026-09-05".to_owned();
        run.source_fingerprint_sha256 = Some("b".repeat(64));
        let trace = TraceContext::root("a".repeat(32), "b".repeat(16)).expect("expected a value in test basic store recovery model cancellation is scoped and reports gaps");
        let mut job = yichen_xingshi_runtime::build_formal_job(&run, trace, "person-1").expect("expected a value in test basic store recovery model cancellation is scoped and reports gaps");
        let mut ticket = failed_model_ticket_fixture();
        ticket.job_ref.run_id = run.run_id.clone();
        ticket.job_ref.job_id = run.job_id.clone();
        ticket.job_ref.step_id = "03-daily-event".to_owned();
        ticket.job_ref.timezone_name = run.timezone_name.clone();
        ticket.job_ref.window_start_unix_ms = run.window_start_unix_ms;
        ticket.job_ref.window_end_exclusive_unix_ms = run.window_end_exclusive_unix_ms;
        ticket.job_ref.generation = run.generation;
        ticket.job_ref.supersession_kind = run.supersession_kind;
        ticket.job_ref.supersedes_run_id = run.supersedes_run_id.clone();
        ticket.job_ref.source_fingerprint_sha256 = "b".repeat(64);
        let step = job
            .steps
            .iter_mut()
            .find(|step| step.step_id == ticket.job_ref.step_id)
            .expect("expected a value in test basic store recovery model cancellation is scoped and reports gaps");
        step.attempt = ticket.job_ref.attempt;
        let mut checkpoint = FormalRunCheckpoint {
            run_id: run.run_id.clone(),
            ..FormalRunCheckpoint::default()
        };
        checkpoint
            .pending_model_steps
            .insert(ticket.job_ref.step_id.clone(), ticket.clone());
        checkpoint.model_step_attempt_history.insert(
            ticket.job_ref.step_id.clone(),
            vec![FormalModelStepAttemptHistory {
                ticket: ticket.clone(),
                terminal_state: "failed".to_owned(),
                terminal_error_code: Some("xingshi.formal_sidecar_timeout".to_owned()),
                retryable: false,
                cancel_confirmed: false,
                archived_at_unix_ms: 1,
            }],
        );
        assert_eq!(
            recovery_model_tickets(&checkpoint, &run, &job).expect("expected a value in test basic store recovery model cancellation is scoped and reports gaps"),
            vec![ticket.job_ref.clone()]
        );
        let mut foreign = job.clone();
        foreign.workspace_id = "another-workspace".to_owned();
        assert!(recovery_model_tickets(&checkpoint, &run, &foreign).is_err());
        let mut future = checkpoint.clone();
        future
            .pending_model_steps
            .values_mut()
            .next()
            .expect("expected a value in test basic store recovery model cancellation is scoped and reports gaps")
            .job_ref
            .attempt += 1;
        assert!(recovery_model_tickets(&future, &run, &job).is_err());

        let (artifacts, root) = test_artifact_store();
        artifacts.save_checkpoint(&mut checkpoint).expect("expected a value in test basic store recovery model cancellation is scoped and reports gaps");
        let settlement = OfflineRepairFormalSettlement {
            cancelled: vec![yichen_xingshi_runtime::OfflineRepairCancelledFormalJob { run, job }],
            cancelled_runs_without_jobs: vec![],
            cancelled_job_count: 1,
            cancelled_formal_run_count: 1,
            cancelled_organizer_run_count: 0,
        };
        for terminal in ["cancelled", "completed", "failed"] {
            let mut calls = 0;
            let result =
                cancel_settled_recovery_model_runs(&artifacts, &settlement, |_, _| Ok(()), |_, job_ref| {
                    calls += 1;
                    assert_eq!(job_ref, &ticket.job_ref);
                    Ok(terminal.to_owned())
                });
            assert_eq!((calls, result.confirmed_count, result.gap_count), (1, 1, 0));
        }
        let uncertain = cancel_settled_recovery_model_runs(&artifacts, &settlement, |_, _| Ok(()), |_, _| {
            Err("beichen.not_running".to_owned())
        });
        assert_eq!((uncertain.confirmed_count, uncertain.gap_count), (0, 1));
        assert_eq!(
            uncertain.gaps[0].beichen_run_id.as_deref(),
            Some(ticket.job_ref.beichen_run_id.as_str())
        );
        assert_eq!(uncertain.gaps[0].diagnostic_code, "beichen.not_running");
        let still_running = cancel_settled_recovery_model_runs(&artifacts, &settlement, |_, _| Ok(()), |_, _| {
            Ok("running".to_owned())
        });
        assert_eq!(
            (still_running.confirmed_count, still_running.gap_count),
            (0, 1)
        );
        let mut bounded = RecoveryModelCancellation::default();
        for _ in 0..20 {
            bounded.record_gap(
                &settlement.cancelled[0].run,
                None,
                "provider secret\nunsafe",
            );
        }
        assert_eq!((bounded.gap_count, bounded.gaps.len()), (20, 16));
        assert_eq!(
            bounded.gaps[0].diagnostic_code,
            "xingshi.formal.basic_store.model_cancellation_unconfirmed"
        );
        checkpoint
            .model_step_attempt_history
            .values_mut()
            .next()
            .expect("expected a value in test basic store recovery model cancellation is scoped and reports gaps")[0]
            .ticket
            .job_ref
            .beichen_run_id
            .push_str("-older");
        artifacts.save_checkpoint(&mut checkpoint).expect("expected a value in test basic store recovery model cancellation is scoped and reports gaps");
        let mut calls = 0;
        let stalled = cancel_settled_recovery_model_runs(&artifacts, &settlement, |_, _| Ok(()), |_, _| {
            calls += 1;
            Err("beichen.formal_cancel_worker_busy".to_owned())
        });
        assert_eq!(
            (calls, stalled.gap_count),
            (1, 2),
            "one busy control channel must not cause N repeated waits"
        );
        fs::remove_dir_all(root).expect("expected a value in test basic store recovery model cancellation is scoped and reports gaps");
    }

    #[test]
    fn failure_diagnostic_ticket_is_exact_and_rejects_ambiguous_attempts() {
        let mut run = test_run();
        run.task_kind = FormalTaskKind::DailyEvent;
        run.period_key = "2026-09-05".to_owned();
        run.run_id = "run-failure-ticket".to_owned();
        run.job_id = "job-failure-ticket".to_owned();
        run.source_fingerprint_sha256 = Some("b".repeat(64));
        let trace = TraceContext::root("a".repeat(32), "b".repeat(16)).expect("trace");
        let mut job =
            yichen_xingshi_runtime::build_formal_job(&run, trace, "person-1").expect("formal job");
        let mut ticket = failed_model_ticket_fixture();
        ticket.job_ref.run_id = run.run_id.clone();
        ticket.job_ref.job_id = run.job_id.clone();
        ticket.job_ref.step_id = "03-daily-event".to_owned();
        ticket.job_ref.timezone_name = run.timezone_name.clone();
        ticket.job_ref.window_start_unix_ms = run.window_start_unix_ms;
        ticket.job_ref.window_end_exclusive_unix_ms = run.window_end_exclusive_unix_ms;
        ticket.job_ref.generation = run.generation;
        ticket.job_ref.source_fingerprint_sha256 = "b".repeat(64);
        ticket.job_ref.beichen_run_id = format!("run_{}", "c".repeat(32));
        let model_step_index = job
            .steps
            .iter()
            .position(|step| step.step_id == ticket.job_ref.step_id)
            .expect("model step");
        job.steps[model_step_index].attempt = ticket.job_ref.attempt;
        let mut checkpoint = FormalRunCheckpoint {
            run_id: run.run_id.clone(),
            ..FormalRunCheckpoint::default()
        };
        assert_eq!(formal_failure_diagnostic_ticket(&checkpoint, &run, &job),
            Err("xingshi.formal_failure_diagnostic_no_model_ticket"));
        checkpoint.prepared_model_steps.insert("03-daily-event".to_owned(), FormalModelStepCheckpoint {
            input_sha256: "1".repeat(64), output_kind: "proposal".to_owned(),
            output_ref: "original-output".to_owned(), output_sha256: "2".repeat(64),
            beichen_run_id: "original-model-run".to_owned(), host_artifact_ref: "original-artifact".to_owned(),
            host_artifact_file_sha256: "3".repeat(64),
        });
        assert_eq!(formal_failure_diagnostic_ticket(&checkpoint, &run, &job),
            Err("xingshi.formal_failure_diagnostic_unavailable"), "model evidence cannot become no_model_ticket");
        checkpoint.prepared_model_steps.clear();
        checkpoint
            .pending_model_steps
            .insert("03-daily-event".to_owned(), ticket.clone());
        assert_eq!(
            formal_failure_diagnostic_ticket(&checkpoint, &run, &job)
                .expect("exact ticket")
                .beichen_run_id,
            ticket.job_ref.beichen_run_id
        );

        checkpoint.model_step_attempt_history.insert(
            "03-daily-event".to_owned(),
            vec![FormalModelStepAttemptHistory {
                ticket: ticket.clone(),
                terminal_state: "failed".to_owned(),
                terminal_error_code: Some("HUB-AGENT-MODEL-FAILED".to_owned()),
                retryable: false,
                cancel_confirmed: false,
                archived_at_unix_ms: 1,
            }],
        );
        let mut latest = ticket;
        latest.job_ref.attempt = 2;
        latest.job_ref.beichen_run_id = format!("run_{}", "d".repeat(32));
        job.steps[model_step_index].attempt = 2;
        let prior_history = checkpoint
            .model_step_attempt_history
            .remove("03-daily-event")
            .expect("prior history");
        assert_eq!(
            formal_failure_diagnostic_ticket(&checkpoint, &run, &job),
            Err("xingshi.formal_failure_diagnostic_unavailable"),
            "an older backup ticket cannot explain the current physical attempt"
        );
        checkpoint
            .model_step_attempt_history
            .insert("03-daily-event".to_owned(), prior_history);
        checkpoint
            .pending_model_steps
            .insert("03-daily-event".to_owned(), latest.clone());
        job.steps[model_step_index].attempt = 1;
        assert_eq!(
            formal_failure_diagnostic_ticket(&checkpoint, &run, &job),
            Err("xingshi.formal_failure_diagnostic_unavailable"),
            "a future ticket cannot explain an earlier physical attempt"
        );
        job.steps[model_step_index].attempt = 2;
        assert_eq!(
            formal_failure_diagnostic_ticket(&checkpoint, &run, &job)
                .expect("latest exact attempt")
                .beichen_run_id,
            latest.job_ref.beichen_run_id
        );
        checkpoint
            .model_step_attempt_history
            .entry("03-daily-event".to_owned())
            .or_default()
            .push(FormalModelStepAttemptHistory {
                ticket: latest,
                terminal_state: "failed".to_owned(),
                terminal_error_code: Some("HUB-AGENT-MODEL-FAILED".to_owned()),
                retryable: false,
                cancel_confirmed: false,
                archived_at_unix_ms: 2,
            });
        assert_eq!(
            formal_failure_diagnostic_ticket(&checkpoint, &run, &job),
            Err("xingshi.formal_failure_diagnostic_unavailable")
        );
    }

    #[test]
    fn formal_failure_envelope_keeps_hub_cause_and_retry_policy() {
        let trace = TraceContext::root("a".repeat(32), "b".repeat(16)).expect("trace");
        let failure =
            FormalExecutionFailure::sidecar("HUB-AGENT-PROTOCOL-INVALID".to_owned(), false, None);
        let envelope = formal_failure_envelope(&trace, &failure);
        assert_eq!(envelope.code, "xingshi.formal.sidecar_failed");
        assert_eq!(
            envelope.cause_code.as_deref(),
            Some("HUB-AGENT-PROTOCOL-INVALID")
        );
        assert_eq!(envelope.retryability, Retryability::Manual);
        envelope.validate().expect("mapped envelope");
        let unchanged = formal_failure_envelope(
            &trace,
            &FormalExecutionFailure::failed("xingshi.formal_checkpoint_integrity_mismatch"),
        );
        assert_eq!(
            unchanged.code,
            "xingshi.formal_checkpoint_integrity_mismatch"
        );
        assert_eq!(unchanged.cause_code, None);
    }

    #[test]
    fn reflection_cutoff_never_points_past_the_check_time() {
        assert_eq!(reflection_daily_cutoff_unix_ms(200, 150), 150);
        assert_eq!(reflection_daily_cutoff_unix_ms(200, 250), 200);
    }

    fn reflection_preparation_preview_fixture() -> XingshiReflectionTaskPreviewReceipt {
        XingshiReflectionTaskPreviewReceipt {
            schema_version: 1,
            formal_run_id: "run-reflection-task".to_owned(),
            formal_step_id: "03-daily-cognition-and-temporary-knowledge".to_owned(),
            daily_source_manifest_sha256: "c".repeat(64),
            checked_at: "2026-08-10T00:00:00+00:00".to_owned(),
            daily_cutoff: "2026-08-10T00:00:00+00:00".to_owned(),
            target: XingshiReflectionTargetSnapshot {
                field_key: "self_reflection_reference".to_owned(),
                revision: 3,
                content: "Mature observation".to_owned(),
                modified_at: Some("2026-08-01T00:00:00+00:00".to_owned()),
                content_sha256: sha256_bytes(b"Mature observation"),
            },
            blank: false,
            mature_strictly_over_7d: true,
            already_reviewed: false,
            input_sha256: "d".repeat(64),
            preview_receipt_sha256: "e".repeat(64),
        }
    }

    fn reflection_preparation_empty_snapshot_fixture() -> DailySelfReflectionEvidenceSnapshot {
        DailySelfReflectionEvidenceSnapshot {
            schema_version: 2,
            workspace_id: "workspace-1".to_owned(),
            run_id: "run-reflection-task".to_owned(),
            target_revision: 3,
            evidence_week_start_unix_ms: rfc3339_to_utc_ms("2026-08-03T00:00:00+00:00")
                .expect("week start"),
            window_start_unix_ms: rfc3339_to_utc_ms("2026-08-01T00:00:00+00:00")
                .expect("window start"),
            window_end_exclusive_unix_ms: rfc3339_to_utc_ms("2026-08-10T00:00:00+00:00")
                .expect("window end"),
            records: Vec::new(),
            supporting_records: Vec::new(),
            source_fingerprint_sha256: "a".repeat(64),
        }
    }

    #[test]
    fn task_bound_reflection_preparation_propagates_freeze_failure() {
        let preview = reflection_preparation_preview_fixture();
        let failure = prepare_task_bound_reflection_evidence(&preview, None, |_| {
            Err(FormalExecutionFailure::failed(
                "xingshi.formal_reflection_evidence_freeze_failed",
            ))
        })
        .expect_err("failed freeze must stop preparation rather than create an unavailable task");
        assert_eq!(failure.code, "xingshi.formal_reflection_evidence_freeze_failed");
        assert_eq!(failure.step_status, FormalStepStatus::Failed);
    }

    #[test]
    fn task_bound_reflection_preparation_preserves_bundle_build_failure() {
        let preview = reflection_preparation_preview_fixture();
        let mut snapshot = reflection_preparation_empty_snapshot_fixture();
        snapshot.supporting_records.push(DailySelfReflectionSupportingRecord {
            evidence_kind: DailySelfReflectionEvidenceKind::DailyEvent,
            record_ref: "daily-event:event-large:r1".to_owned(),
            payload: json!({"content": "x".repeat(REFLECTION_EVIDENCE_BATCH_HARD_MAX_BYTES)}),
        });
        let failure = prepare_task_bound_reflection_evidence(&preview, None, |_| Ok(snapshot))
            .expect_err("bundle assembly failure must not become unavailable evidence");
        assert_eq!(failure.code, "xingshi.formal_reflection_evidence_too_large");
    }

    #[test]
    fn task_bound_reflection_preparation_accepts_complete_empty_evidence() {
        let preview = reflection_preparation_preview_fixture();
        let bundle = prepare_task_bound_reflection_evidence(&preview, None, |window_start| {
            assert_eq!(Some(window_start), preview.target.modified_at.as_deref());
            Ok(reflection_preparation_empty_snapshot_fixture())
        })
        .expect("empty snapshot is legal evidence")
        .expect("due reflection retains its zero-record evidence bundle");
        assert_eq!(bundle["record_count"], 0);
        assert_eq!(bundle["coverage_complete"], true);
        assert_eq!(bundle["p0_batch_refs"], json!([]));
        assert_eq!(bundle["p0_batches"], json!([]));
        let context = XingshiReflectionTaskContext {
            schema_version: 1,
            eligibility: "due".to_owned(),
            preview,
            evidence_available: true,
            evidence_coverage_sha256: bundle["coverage_sha256"].as_str().map(ToOwned::to_owned),
        };
        validate_reflection_task_context(&context, Some(&bundle))
            .expect("empty evidence remains usable by the due task");
    }

    #[test]
    fn task_bound_reflection_preparation_skips_non_due_evidence() {
        for (blank, mature, reviewed, eligibility) in [
            (true, false, false, "empty"),
            (false, false, false, "not_mature"),
            (false, true, true, "already_reviewed"),
        ] {
            let mut preview = reflection_preparation_preview_fixture();
            preview.blank = blank;
            preview.mature_strictly_over_7d = mature;
            preview.already_reviewed = reviewed;
            preview.target.modified_at = None;
            if blank {
                preview.target.content.clear();
                preview.target.content_sha256 = sha256_bytes(b"");
            }
            let bundle = prepare_task_bound_reflection_evidence(
                &preview,
                Some(json!({"unused_saved_evidence": true})),
                |_| panic!("non-due reflection must not freeze evidence"),
            )
            .expect("non-due evidence preparation is unaffected");
            assert!(bundle.is_none());
            let context = XingshiReflectionTaskContext {
                schema_version: 1,
                eligibility: eligibility.to_owned(),
                preview,
                evidence_available: false,
                evidence_coverage_sha256: None,
            };
            validate_reflection_task_context(&context, None)
                .expect("non-due task remains usable without evidence");
        }
    }

    #[test]
    fn task_bound_reflection_preparation_reuses_saved_evidence() {
        let preview = reflection_preparation_preview_fixture();
        let saved = build_reflection_evidence_bundle(
            reflection_preparation_empty_snapshot_fixture(),
            preview.target.modified_at.as_deref().expect("window start"),
            &preview.daily_cutoff,
        )
        .expect("saved evidence");
        let bundle = prepare_task_bound_reflection_evidence(&preview, Some(saved.clone()), |_| {
            panic!("recovery must reuse frozen evidence without a fresh read")
        })
        .expect("saved evidence reuse");
        assert_eq!(bundle, Some(saved));
    }

    #[test]
    fn task_bound_reflection_preparation_rejects_missing_due_window() {
        let mut preview = reflection_preparation_preview_fixture();
        preview.target.modified_at = None;
        let failure = prepare_task_bound_reflection_evidence(&preview, None, |_| {
            panic!("invalid due preview must fail before freezing")
        })
        .expect_err("missing due window is a preparation failure");
        assert_eq!(failure.code, "xingshi.formal_reflection_preview_response_invalid");
    }

    #[test]
    fn task_bound_reflection_requires_only_a_structural_draft_when_due() {
        let preview = XingshiReflectionTaskPreviewReceipt {
            schema_version: 1,
            formal_run_id: "run-reflection-task".to_owned(),
            formal_step_id: "03-daily-cognition-and-temporary-knowledge".to_owned(),
            daily_source_manifest_sha256: "c".repeat(64),
            checked_at: "2026-08-10T00:00:00+00:00".to_owned(),
            daily_cutoff: "2026-08-10T00:00:00+00:00".to_owned(),
            target: XingshiReflectionTargetSnapshot {
                field_key: "self_reflection_reference".to_owned(),
                revision: 3,
                content: "Mature observation".to_owned(),
                modified_at: Some("2026-08-01T00:00:00+00:00".to_owned()),
                content_sha256: sha256_bytes(b"Mature observation"),
            },
            blank: false,
            mature_strictly_over_7d: true,
            already_reviewed: false,
            input_sha256: "d".repeat(64),
            preview_receipt_sha256: "e".repeat(64),
        };
        let mut checkpoint = FormalRunCheckpoint {
            reflection_task_context: Some(XingshiReflectionTaskContext {
                schema_version: 1,
                eligibility: "due".to_owned(),
                preview: preview.clone(),
                evidence_available: true,
                evidence_coverage_sha256: Some("f".repeat(64)),
            }),
            ..FormalRunCheckpoint::default()
        };
        let mut run = test_run();
        run.task_kind = FormalTaskKind::DailyCognitionAndTemporaryKnowledge;
        let mut envelope: ProposalEnvelope = serde_json::from_value(json!({
            "schema_version": 1,
            "run_id": run.run_id,
            "step_id": preview.formal_step_id,
            "source_manifest_sha256": "c".repeat(64),
            "proposal_mode": "task_bound_direct",
            "events": [],
            "cognitions": [],
            "cognition_revisions": [],
            "relationships": [],
            "temporary_knowledge": [],
            "organizations": [],
            "organization_memberships": [],
            "journals": [],
            "self_reflection": null
        }))
        .expect("direct proposal");
        assert_eq!(
            validate_task_bound_reflection_proposal(&run, &checkpoint, &envelope)
                .expect_err("due task must carry a draft")
                .code,
            "xingshi.formal_reflection_draft_required"
        );

        envelope.self_reflection = Some(TaskBoundReflectionDraft {
            schema_version: 1,
            preview_receipt_sha256: "e".repeat(64),
            evidence_coverage_sha256: Some("f".repeat(64)),
            disposition: TaskBoundReflectionDisposition::NoChange,
            score: None,
            rationale: "No semantic change is warranted.".to_owned(),
            thought: None,
            reference_content: None,
            reference_reason: None,
            work_mode_id: None,
            replacement_utf8: None,
        });
        validate_task_bound_reflection_proposal(&run, &checkpoint, &envelope)
            .expect("scoreless no-change is structurally complete");

        let context = checkpoint
            .reflection_task_context
            .as_mut()
            .expect("reflection context");
        context.eligibility = "not_mature".to_owned();
        context.evidence_available = false;
        context.evidence_coverage_sha256 = None;
        envelope.self_reflection = None;
        validate_task_bound_reflection_proposal(&run, &checkpoint, &envelope)
            .expect("non-due task may omit reflection");
    }

    #[test]
    fn checkpoint_load_recovers_missing_or_corrupt_target_from_backup() {
        let (store, root) = test_artifact_store();
        let mut first = FormalRunCheckpoint {
            run_id: "run-checkpoint".to_owned(),
            ..FormalRunCheckpoint::default()
        };
        first.backup_manifest_sha256 = Some("a".repeat(64));
        store.save_checkpoint(&mut first).expect("first checkpoint");

        let mut second = first.clone();
        second.backup_manifest_sha256 = Some("b".repeat(64));
        store
            .save_checkpoint(&mut second)
            .expect("second checkpoint");
        let target = store
            .checkpoint_path(&first.run_id)
            .expect("checkpoint path");
        fs::remove_file(&target).expect("simulate missing target");
        let recovered = store
            .load_checkpoint(&first.run_id)
            .expect("recover backup");
        assert_eq!(
            recovered.backup_manifest_sha256,
            first.backup_manifest_sha256
        );
        assert!(target.exists());

        fs::write(&target, b"corrupt").expect("corrupt target");
        let recovered_again = store
            .load_checkpoint(&first.run_id)
            .expect("recover corrupt target");
        assert_eq!(
            recovered_again.backup_manifest_sha256,
            first.backup_manifest_sha256
        );
        let repeated = store
            .load_checkpoint(&first.run_id)
            .expect("repeated recovery");
        assert_eq!(
            repeated.backup_manifest_sha256,
            first.backup_manifest_sha256
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn content_addressed_artifacts_are_synced_and_leave_no_shared_staging_file() {
        let (store, root) = test_artifact_store();
        let value = json!({"kind": "checkpoint", "value": "中".repeat(10_000)});
        let first = store.save_json(&value).expect("first save");
        let second = store.save_json(&value).expect("idempotent save");
        assert_eq!(first, second);
        assert_eq!(store.load_json(&first.0, &first.1).expect("load"), value);
        assert!(fs::read_dir(&root).expect("directory").all(|entry| {
            !entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .ends_with(".staging")
        }));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn host_invocation_mapping_replays_once_and_rejects_request_reuse() {
        let (store, root) = test_artifact_store();
        let key = formal_host_invocation_key("invocation-1", "person-1", "workspace-1");
        let stored = StoredFormalHostInvocation {
            schema_version: 1,
            request_sha256: "a".repeat(64),
            result: XingshiFormalRunOnceResult {
                task_group_id: XINGSHI_FORMAL_TASK_GROUP_ID.to_owned(),
                run_id: "run-1".to_owned(),
                job_id: "job-1".to_owned(),
                duplicate: false,
            },
        };
        store
            .save_host_invocation(&key, &stored)
            .expect("persist invocation");
        assert_eq!(
            store.load_host_invocation(&key).expect("load invocation"),
            Some(stored.clone())
        );

        let mut conflicting = stored;
        conflicting.request_sha256 = "b".repeat(64);
        assert_eq!(
            store.save_host_invocation(&key, &conflicting),
            Err("xingshi.formal_host_invocation_reuse_conflict")
        );
        assert_eq!(
            key,
            formal_host_invocation_key("invocation-1", "person-1", "workspace-1")
        );
        assert_ne!(
            key,
            formal_host_invocation_key("invocation-1", "person-2", "workspace-1")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn concurrent_host_invocation_mapping_has_one_canonical_first_writer() {
        let (store, root) = test_artifact_store();
        let store = Arc::new(store);
        let key = formal_host_invocation_key("invocation-concurrent", "person-1", "workspace-1");
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let mut threads = Vec::new();
        for _ in 0..2 {
            let store = Arc::clone(&store);
            let key = key.clone();
            let barrier = Arc::clone(&barrier);
            threads.push(thread::spawn(move || {
                barrier.wait();
                let _invocation = store.lock_host_invocation().expect("invocation lock");
                if store
                    .load_host_invocation(&key)
                    .expect("load invocation")
                    .is_some()
                {
                    return true;
                }
                thread::sleep(Duration::from_millis(20));
                store
                    .save_host_invocation(
                        &key,
                        &StoredFormalHostInvocation {
                            schema_version: 1,
                            request_sha256: "c".repeat(64),
                            result: XingshiFormalRunOnceResult {
                                task_group_id: XINGSHI_FORMAL_TASK_GROUP_ID.to_owned(),
                                run_id: "run-concurrent".to_owned(),
                                job_id: "job-concurrent".to_owned(),
                                duplicate: false,
                            },
                        },
                    )
                    .expect("save invocation");
                false
            }));
        }
        let mut replay_flags = threads
            .into_iter()
            .map(|thread| thread.join().expect("join invocation thread"))
            .collect::<Vec<_>>();
        replay_flags.sort_unstable();
        assert_eq!(replay_flags, [false, true]);
        assert!(
            !store
                .load_host_invocation(&key)
                .expect("load canonical invocation")
                .expect("canonical invocation")
                .result
                .duplicate
        );
        drop(store);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn checkpoint_compare_and_swap_rejects_a_stale_writer() {
        let (store, root) = test_artifact_store();
        let mut first = FormalRunCheckpoint {
            run_id: "run-checkpoint-cas".to_owned(),
            ..FormalRunCheckpoint::default()
        };
        store.save_checkpoint(&mut first).expect("first checkpoint");
        let mut stale = first.clone();
        let mut current = first.clone();
        current.backup_manifest_sha256 = Some("d".repeat(64));
        store
            .save_checkpoint(&mut current)
            .expect("advance checkpoint revision");
        stale.backup_manifest_sha256 = Some("e".repeat(64));
        assert_eq!(
            store.save_checkpoint(&mut stale),
            Err("xingshi.formal_checkpoint_revision_conflict")
        );
        assert_eq!(
            store
                .load_checkpoint("run-checkpoint-cas")
                .expect("load current checkpoint")
                .backup_manifest_sha256,
            Some("d".repeat(64))
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn sha256_parts_matches_the_cross_language_length_prefix_contract() {
        assert_eq!(
            sha256_parts(&["run-1", "source-1", "1", "bundle"]),
            "2737a7fd41f64459b82e3dcc823459e2cb6e27dd8c47558fa61e68bb61af2d0f"
        );
    }

    fn real_acceptance_env_path(name: &str) -> PathBuf {
        let value = std::env::var_os(name).unwrap_or_else(|| panic!("{name} is required"));
        let path = PathBuf::from(value);
        assert!(path.is_absolute(), "{name} must be absolute");
        path
    }

    fn record_real_acceptance_stage(root: &std::path::Path, stage: &str, value: Value) {
        let path = root.join("evidence.jsonl");
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .expect("open real acceptance evidence");
        serde_json::to_writer(
            &mut file,
            &json!({
                "schema_version": 1,
                "stage": stage,
                "value": value,
            }),
        )
        .expect("write real acceptance evidence");
        file.write_all(b"\n")
            .expect("finish real acceptance evidence line");
    }

    struct RealAcceptanceFormalGateway {
        actor_id: String,
        personal_workspace_id: String,
        database_workspace_id: String,
        cognition_query: Arc<yichen_xingshi_runtime::PostgresCognitionQueryService>,
        semantic_search: Arc<PostgresFormalSemanticSearch>,
    }

    impl XingshiFormalHostGateway for RealAcceptanceFormalGateway {
        fn run_once(
            &self,
            _invocation_id: &str,
            _actor_id: &str,
            _workspace_id: &str,
            _payload: Value,
        ) -> Result<Value, &'static str> {
            Err("xingshi.formal.gateway_unavailable")
        }

        fn prepare_task_bound_cognition(
            &self,
            _invocation_id: &str,
            actor_id: &str,
            personal_workspace_id: &str,
            payload: Value,
        ) -> Result<Value, &'static str> {
            if actor_id != self.actor_id || personal_workspace_id != self.personal_workspace_id {
                return Err("xingshi.formal.task_bound_cognition_scope_mismatch");
            }
            let request = serde_json::from_value::<TaskBoundCognitionPrepareRequest>(payload)
                .map_err(|_| "xingshi.formal.task_bound_cognition_invalid_request")?;
            let result = self
                .cognition_query
                .prepare_task_bound_cognition_workspace(
                    &self.database_workspace_id,
                    &request,
                    self.semantic_search.as_ref(),
                    ipc::unix_time_ms()?,
                )
                .map_err(|error| match error.kind() {
                    XingshiFormalErrorKind::InvalidRequest => {
                        "xingshi.formal.task_bound_cognition_invalid_request"
                    }
                    XingshiFormalErrorKind::NotFound
                    | XingshiFormalErrorKind::InvalidTransition
                    | XingshiFormalErrorKind::Conflict => {
                        "xingshi.formal.task_bound_cognition_binding_mismatch"
                    }
                    XingshiFormalErrorKind::CognitionQueryUnavailable => {
                        "xingshi.formal.task_bound_cognition_query_unavailable"
                    }
                    _ => "xingshi.formal.task_bound_cognition_unavailable",
                })?;
            serde_json::to_value(result)
                .map_err(|_| "xingshi.formal.task_bound_cognition_unavailable")
        }
    }

    struct RealAcceptanceShutdownGuard<R: Runtime> {
        app: AppHandle<R>,
    }

    impl<R: Runtime> Drop for RealAcceptanceShutdownGuard<R> {
        fn drop(&mut self) {
            let _ = self
                .app
                .state::<DesktopXingshiFormalState>()
                .shutdown_timeout(Duration::from_secs(10));
            self.app.state::<DesktopBeichenState>().shutdown();
            self.app.state::<DesktopPostgresState>().shutdown();
        }
    }

    fn run_real_acceptance_conversations(
        beichen: &DesktopBeichenState,
        run_root: &std::path::Path,
        input_root: &std::path::Path,
        cases_path: &std::path::Path,
        person_id: &str,
        workspace_id: &str,
    ) {
        let cases: Value = serde_json::from_slice(
            &fs::read(cases_path).expect("read real acceptance conversation cases"),
        )
        .expect("parse real acceptance conversation cases");
        let default_session = cases
            .get("session_id")
            .and_then(Value::as_str)
            .expect("real acceptance default session");
        let keyword_case: Value = serde_json::from_slice(
            &fs::read(input_root.join("formal_memory_query_case.json"))
                .expect("read real acceptance query case"),
        )
        .expect("parse real acceptance query case");
        let keyword = keyword_case
            .get("keyword")
            .and_then(Value::as_str)
            .expect("real acceptance keyword");
        let visibility = beichen
            .personal_tool_visibility(person_id, Some(workspace_id))
            .expect("real acceptance tool visibility");

        for (index, case) in cases
            .get("cases")
            .and_then(Value::as_array)
            .expect("real acceptance case list")
            .iter()
            .enumerate()
        {
            let case_id = case
                .get("id")
                .and_then(Value::as_str)
                .expect("real acceptance case id");
            let session_id = case
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or(default_session);
            let text = case
                .get("text")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    case.get("text_template")
                        .and_then(Value::as_str)
                        .map(|template| template.replace("{keyword}", keyword))
                })
                .expect("real acceptance case text");
            let request_id = format!("real-acceptance-conversation-{index}");
            let cancellation = beichen
                .begin_conversation(&request_id, person_id, false)
                .expect("begin real acceptance conversation");
            let trace = ipc::fresh_trace().expect("real acceptance conversation trace");
            let event_kinds = RefCell::new(Vec::<String>::new());
            let started = Instant::now();
            let result = beichen.run_conversation(
                crate::beichen::BeichenConversationRunInput {
                    request_id,
                    trace,
                    payload: json!({
                        "text": text,
                        "session_id": session_id,
                        "actor_id": person_id,
                        "actor_name": "Real acceptance",
                        "workspace_id": workspace_id,
                        "activity_context": {},
                        "attachments": [],
                        "context_attachments": [],
                        "context_text": "",
                        "speech_input": false,
                        "speech_output": false,
                        "speech_voice_id": null,
                        "interaction_response": null,
                        "native_principal_id": person_id,
                    }),
                    visibility: Some(visibility.clone()),
                    cancellation,
                },
                || {},
                |event| {
                    if let Some(kind) = event.payload.get("kind").and_then(Value::as_str) {
                        event_kinds.borrow_mut().push(kind.to_owned());
                    }
                },
                |_| Ok(()),
            );
            record_real_acceptance_stage(
                run_root,
                "conversation.finished",
                json!({
                    "case_id": case_id,
                    "elapsed_ms": started.elapsed().as_millis(),
                    "event_kinds": event_kinds.into_inner(),
                    "result": match &result {
                        Ok(value) => json!({
                            "status": "succeeded",
                            "top_level_keys": value.as_object().map(|object| object.keys().cloned().collect::<Vec<_>>()).unwrap_or_default(),
                        }),
                        Err(code) => json!({"status": "failed", "code": code}),
                    },
                }),
            );
            result.unwrap_or_else(|code| panic!("real acceptance conversation {case_id}: {code}"));
        }
    }

    fn run_real_acceptance_formal_chain<R: Runtime>(
        app: &AppHandle<R>,
        run_root: &std::path::Path,
        store: &PostgresXingshiFormalStore,
        settings: &FormalSettingsRecord,
        binding: &FormalBindingSnapshot,
        person_id: &str,
        workspace_id: &str,
    ) {
        for (task_kind, period_key) in [
            (FormalTaskKind::DailyEvent, "2026-09-12"),
            (
                FormalTaskKind::DailyCognitionAndTemporaryKnowledge,
                "2026-09-12",
            ),
            (
                FormalTaskKind::DailyRelationshipAndOrganization,
                "2026-09-12",
            ),
            (FormalTaskKind::WeeklyJournal, "2026-W37"),
            (FormalTaskKind::MonthlyJournal, "2025-01"),
            (FormalTaskKind::YearlyJournal, "2024"),
        ] {
            let started = Instant::now();
            let result = claim_and_enqueue_formal_period(
                app,
                settings,
                binding,
                person_id,
                workspace_id,
                task_kind,
                period_window(task_kind, period_key, &settings.timezone_name)
                    .expect("real acceptance formal period"),
                None,
                "manual",
                None,
                false,
                None,
                ipc::unix_time_ms().expect("real acceptance formal claim time"),
            )
            .unwrap_or_else(|code| panic!("real acceptance formal claim {task_kind:?}: {code}"));
            assert!(
                !result.duplicate,
                "real acceptance formal run must be fresh"
            );
            let deadline = Instant::now() + Duration::from_secs(300);
            let terminal = loop {
                let run = store
                    .get_run(&result.run_id)
                    .expect("read real acceptance formal run")
                    .expect("real acceptance formal run exists");
                if matches!(
                    run.status,
                    FormalRunStatus::Completed
                        | FormalRunStatus::CompletedNoop
                        | FormalRunStatus::Blocked
                        | FormalRunStatus::Failed
                        | FormalRunStatus::Cancelled
                ) {
                    break run;
                }
                assert!(
                    Instant::now() < deadline,
                    "real acceptance formal run timed out: {task_kind:?}"
                );
                thread::sleep(Duration::from_millis(250));
            };
            let receipts = store
                .get_commit_receipts_for_run(&terminal.run_id)
                .expect("read real acceptance commit receipts");
            let activation = store
                .get_run_source_activation(&terminal.run_id)
                .expect("read real acceptance source activation");
            let head = store
                .get_period_head(workspace_id, person_id, task_kind, period_key)
                .expect("read real acceptance period head");
            record_real_acceptance_stage(
                run_root,
                "formal.finished",
                json!({
                    "task_kind": task_kind,
                    "period_key": period_key,
                    "run_id": terminal.run_id,
                    "status": terminal.status,
                    "error_code": terminal.error_code,
                    "elapsed_ms": started.elapsed().as_millis(),
                    "commit_receipt_count": receipts.len(),
                    "source_activation_present": activation.is_some(),
                    "formal_completion_confirmed": head.formal_completion_confirmed,
                }),
            );
            assert!(
                matches!(
                    terminal.status,
                    FormalRunStatus::Completed | FormalRunStatus::CompletedNoop
                ),
                "real acceptance formal run failed: {task_kind:?} {:?}",
                terminal.error_code
            );
            assert!(head.formal_completion_confirmed);
        }
    }

    #[test]
    #[ignore = "requires the isolated PostgreSQL runtime and authorized Volcano channel"]
    fn current_source_real_acceptance_single_host() {
        const PERSON_ID: &str = "004c410cce9f060fc1f29aa44407ab9f55ec569d2571ba8bf42de515a057a746";
        const WORKSPACE_ID: &str = "33aa99dff403911f076482fd47d15a4a";

        let run_root = real_acceptance_env_path("YICHEN_REAL_ACCEPTANCE_ROOT");
        let input_root = real_acceptance_env_path("YICHEN_REAL_ACCEPTANCE_INPUT");
        let sidecar_runtime = real_acceptance_env_path("YICHEN_REAL_ACCEPTANCE_SOURCE_RUNTIME");
        let postgres_runtime = real_acceptance_env_path("YICHEN_POSTGRES_RUNTIME");
        let personality_source =
            real_acceptance_env_path("YICHEN_REAL_ACCEPTANCE_PERSONALITY_SOURCE");
        record_real_acceptance_stage(&run_root, "host.start", json!({"status": "started"}));

        let layout = DataRootLayout::initialize(
            &std::env::current_exe().expect("current real acceptance test executable"),
            Some(&run_root.join("data")),
        )
        .expect("initialize real acceptance data root");
        let personality_target = layout
            .directory(DataDirectory::BeichenSidecar)
            .join(PERSON_ID)
            .join("runtime_state")
            .join("beichen_hub")
            .join("personality_model.json");
        fs::create_dir_all(personality_target.parent().expect("personality parent"))
            .expect("create personality target directory");
        fs::copy(&personality_source, &personality_target)
            .expect("copy real acceptance personality binding");

        let postgres =
            DesktopPostgresState::new_with_runtime_root(layout.clone(), postgres_runtime);
        let beichen = DesktopBeichenState::new_with_runtime_root(layout.clone(), sidecar_runtime);
        let formal = DesktopXingshiFormalState::new(
            layout
                .directory(DataDirectory::System)
                .join("xingshi-real-acceptance"),
        )
        .expect("construct real acceptance formal state");
        let app = tauri::test::mock_builder()
            .manage(postgres)
            .manage(beichen)
            .manage(formal)
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("build real acceptance host");
        let app_handle = app.handle().clone();
        let shutdown = RealAcceptanceShutdownGuard {
            app: app_handle.clone(),
        };
        let postgres = app_handle.state::<DesktopPostgresState>();
        postgres
            .activate_workspace(WORKSPACE_ID)
            .expect("activate real acceptance PostgreSQL workspace");
        let store = postgres
            .xingshi_formal()
            .expect("real acceptance formal store");
        let seed = crate::xingshi_recovery::tests::import_real_acceptance_memory_seed(
            store.as_ref(),
            &input_root,
            WORKSPACE_ID,
            ipc::unix_time_ms().expect("real acceptance memory seed time"),
        )
        .expect("import real acceptance formal memory seed");
        assert_eq!(seed.workspace_id, WORKSPACE_ID);
        record_real_acceptance_stage(
            &run_root,
            "postgres.memory_seeded",
            json!({
                "workspace_id": seed.workspace_id,
                "inserted_count": seed.inserted_count,
                "highest_contiguous_origin_m01_seq": seed.highest_contiguous_origin_m01_seq,
                "original_origin_m01_seq_start": seed.original_origin_m01_seq_start,
                "original_origin_m01_seq_end": seed.original_origin_m01_seq_end,
                "query_case_present": seed.query_case_path.is_file(),
                "notebook_target_id": seed.notebook_target_id,
                "notebook_to_change_seq": seed.notebook_to_change_seq,
                "notebook_expected_chain_sha256": seed.expected_notebook_chain_sha256,
                "notebook_backup_directory_present": seed.notebook_backup_directory.is_dir(),
            }),
        );

        let beichen = app_handle.state::<DesktopBeichenState>();
        beichen
            .activate_person(PERSON_ID)
            .expect("activate current-source Beichen sidecar");
        beichen
            .ensure_person_ready(PERSON_ID)
            .expect("current-source Beichen sidecar ready");
        let formal = app_handle.state::<DesktopXingshiFormalState>();
        beichen
            .attach_xingshi_cognition_reader(
                PERSON_ID.to_owned(),
                WORKSPACE_ID.to_owned(),
                WORKSPACE_ID.to_owned(),
                Arc::clone(&store),
                formal.offline_recovery_gate(),
                formal.online_operation_tracker(),
            )
            .expect("attach real acceptance cognition reader");
        beichen
            .attach_xingshi_governance_store(
                postgres
                    .governance()
                    .expect("real acceptance governance store"),
            )
            .expect("attach real acceptance governance store");
        beichen
            .attach_xingshi_formal_gateway(Arc::new(RealAcceptanceFormalGateway {
                actor_id: PERSON_ID.to_owned(),
                personal_workspace_id: WORKSPACE_ID.to_owned(),
                database_workspace_id: WORKSPACE_ID.to_owned(),
                cognition_query: postgres
                    .xingshi_cognition_query()
                    .expect("real acceptance cognition query service"),
                semantic_search: postgres
                    .xingshi_semantic_search()
                    .expect("real acceptance semantic search service"),
            }))
            .expect("attach real acceptance formal gateway");
        let binding = resolve_formal_binding(&beichen, PERSON_ID)
            .expect("resolve current-source formal binding");
        let queue = postgres.jobs().expect("real acceptance job queue");
        start_formal_worker(
            &app_handle,
            &formal,
            PERSON_ID,
            WORKSPACE_ID,
            binding.clone(),
            queue,
        )
        .expect("start real acceptance formal worker");
        record_real_acceptance_stage(
            &run_root,
            "host.ready",
            json!({
                "status": "ready",
                "binding_version": binding.binding_version,
                "ready_node_count": binding.ready_node_ids.len(),
                "model_route_ready": binding.analysis_route.is_some(),
            }),
        );

        run_real_acceptance_conversations(
            &beichen,
            &run_root,
            &input_root,
            &real_acceptance_env_path("YICHEN_REAL_ACCEPTANCE_CASES"),
            PERSON_ID,
            WORKSPACE_ID,
        );
        let settings = store
            .get_settings(WORKSPACE_ID)
            .expect("read real acceptance settings")
            .expect("real acceptance settings exist");
        run_real_acceptance_formal_chain(
            &app_handle,
            &run_root,
            store.as_ref(),
            &settings,
            &binding,
            PERSON_ID,
            WORKSPACE_ID,
        );

        drop(shutdown);
        drop(app_handle);
        drop(app);
    }
}
