use chrono::{NaiveDate, Weekday};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use yichen_contracts::JobRecord;

use crate::{XingshiFormalError, XingshiFormalErrorKind};

pub(crate) const MAX_IDENTIFIER_BYTES: usize = 160;
pub(crate) const MAX_TEXT_BYTES: usize = 262_144;
/// Full formal-memory source/body budget, separate from a physical SQL row.
pub const MAX_FORMAL_MEMORY_LOGICAL_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_FORMAL_MEMORY_PHYSICAL_ROW_BYTES: usize = 256 * 1024;
pub const FORMAL_MEMORY_PAYLOAD_SEGMENT_BYTES: usize = 64 * 1024;
/// The native envelope retains several lossless projections of the source.
pub const MAX_FORMAL_MEMORY_DERIVED_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormalTaskKind {
    DailyEvent,
    DailyCognitionAndTemporaryKnowledge,
    DailyRelationshipAndOrganization,
    WeeklyJournal,
    MonthlyJournal,
    YearlyJournal,
    MonthlyBackup,
}

impl FormalTaskKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::DailyEvent => "daily_event",
            Self::DailyCognitionAndTemporaryKnowledge => "daily_cognition_and_temporary_knowledge",
            Self::DailyRelationshipAndOrganization => "daily_relationship_and_organization",
            Self::WeeklyJournal => "weekly_journal",
            Self::MonthlyJournal => "monthly_journal",
            Self::YearlyJournal => "yearly_journal",
            Self::MonthlyBackup => "monthly_backup",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self, XingshiFormalError> {
        match value {
            "daily_event" => Ok(Self::DailyEvent),
            "daily_cognition_and_temporary_knowledge" => {
                Ok(Self::DailyCognitionAndTemporaryKnowledge)
            }
            "daily_relationship_and_organization" => Ok(Self::DailyRelationshipAndOrganization),
            "weekly_journal" => Ok(Self::WeeklyJournal),
            "monthly_journal" => Ok(Self::MonthlyJournal),
            "yearly_journal" => Ok(Self::YearlyJournal),
            "monthly_backup" => Ok(Self::MonthlyBackup),
            _ => Err(XingshiFormalError::new(
                XingshiFormalErrorKind::StorageIntegrity,
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormalRunStatus {
    Pending,
    Running,
    Blocked,
    Completed,
    CompletedNoop,
    Failed,
    Cancelled,
}

impl FormalRunStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Blocked => "blocked",
            Self::Completed => "completed",
            Self::CompletedNoop => "completed_noop",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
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
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(XingshiFormalError::new(
                XingshiFormalErrorKind::StorageIntegrity,
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormalStepKind {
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

impl FormalStepKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Preflight => "preflight",
            Self::SourceManifest => "source_manifest",
            Self::DailyEvent => "daily_event",
            Self::DailyCognitionAndTemporaryKnowledge => "daily_cognition_and_temporary_knowledge",
            Self::DailyRelationshipAndOrganization => "daily_relationship_and_organization",
            Self::WeeklyJournalWrite => "weekly_journal_write",
            Self::MonthlyJournalWrite => "monthly_journal_write",
            Self::YearlyJournalWrite => "yearly_journal_write",
            Self::ContributionCommit => "contribution_commit",
            Self::Backup => "backup",
            Self::Finalize => "finalize",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self, XingshiFormalError> {
        match value {
            "preflight" => Ok(Self::Preflight),
            "source_manifest" => Ok(Self::SourceManifest),
            "daily_event" => Ok(Self::DailyEvent),
            "daily_cognition_and_temporary_knowledge" => {
                Ok(Self::DailyCognitionAndTemporaryKnowledge)
            }
            "daily_relationship_and_organization" => Ok(Self::DailyRelationshipAndOrganization),
            "weekly_journal_write" => Ok(Self::WeeklyJournalWrite),
            "monthly_journal_write" => Ok(Self::MonthlyJournalWrite),
            "yearly_journal_write" => Ok(Self::YearlyJournalWrite),
            "contribution_commit" => Ok(Self::ContributionCommit),
            "backup" => Ok(Self::Backup),
            "finalize" => Ok(Self::Finalize),
            _ => Err(XingshiFormalError::new(
                XingshiFormalErrorKind::StorageIntegrity,
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormalStepStatus {
    Pending,
    Running,
    Blocked,
    Completed,
    CompletedNoop,
    Failed,
    Cancelled,
}

impl FormalStepStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Blocked => "blocked",
            Self::Completed => "completed",
            Self::CompletedNoop => "completed_noop",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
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
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(XingshiFormalError::new(
                XingshiFormalErrorKind::StorageIntegrity,
            )),
        }
    }

    pub(crate) const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Blocked | Self::Completed | Self::CompletedNoop | Self::Failed | Self::Cancelled
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarrierStatus {
    Satisfied,
    Blocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormalBarrierKind {
    SourceFrozen,
    ProposalValidated,
    CommitApplied,
    WeeklyRunsComplete,
    DecemberMonthlyComplete,
    BackupVerified,
}

impl FormalBarrierKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::SourceFrozen => "source_frozen",
            Self::ProposalValidated => "proposal_validated",
            Self::CommitApplied => "commit_applied",
            Self::WeeklyRunsComplete => "weekly_runs_complete",
            Self::DecemberMonthlyComplete => "december_monthly_complete",
            Self::BackupVerified => "backup_verified",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self, XingshiFormalError> {
        match value {
            "source_frozen" => Ok(Self::SourceFrozen),
            "proposal_validated" => Ok(Self::ProposalValidated),
            "commit_applied" => Ok(Self::CommitApplied),
            "weekly_runs_complete" => Ok(Self::WeeklyRunsComplete),
            "december_monthly_complete" => Ok(Self::DecemberMonthlyComplete),
            "backup_verified" => Ok(Self::BackupVerified),
            _ => Err(XingshiFormalError::new(
                XingshiFormalErrorKind::StorageIntegrity,
            )),
        }
    }
}

impl BarrierStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Satisfied => "satisfied",
            Self::Blocked => "blocked",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self, XingshiFormalError> {
        match value {
            "satisfied" => Ok(Self::Satisfied),
            "blocked" => Ok(Self::Blocked),
            _ => Err(XingshiFormalError::new(
                XingshiFormalErrorKind::StorageIntegrity,
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimPeriodRequest {
    pub run_id: String,
    pub job_id: String,
    pub workspace_id: String,
    pub task_kind: FormalTaskKind,
    pub period_key: String,
    pub trigger_kind: String,
    pub timezone_name: String,
    pub window_start_unix_ms: u64,
    pub window_end_exclusive_unix_ms: u64,
    pub graph_id: String,
    pub graph_hash: String,
    pub binding_version: u32,
    pub prompt_bundle_hash: String,
    pub output_contract_version: u32,
    pub route: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_selection: Option<FormalSourceSelection>,
    pub supersession_kind: Option<FormalRunSupersessionKind>,
    pub supersedes_run_id: Option<String>,
    pub source_fingerprint_sha256: Option<String>,
    pub now_unix_ms: u64,
}

impl ClaimPeriodRequest {
    pub(crate) fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.run_id)?;
        validate_identifier(&self.job_id)?;
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.period_key)?;
        validate_formal_period_key(self.task_kind, &self.period_key)?;
        if !matches!(
            self.trigger_kind.as_str(),
            "scheduled" | "manual" | "recovery_repair"
        ) {
            return invalid();
        }
        validate_identifier(&self.timezone_name)?;
        if let Some(selection) = &self.source_selection {
            if self.trigger_kind != "manual" || self.task_kind == FormalTaskKind::MonthlyBackup {
                return invalid();
            }
            selection.normalized(
                self.task_kind,
                &self.timezone_name,
                self.window_start_unix_ms,
                self.window_end_exclusive_unix_ms,
            )?;
        }
        validate_identifier(&self.graph_id)?;
        validate_hash(&self.graph_hash)?;
        validate_hash(&self.prompt_bundle_hash)?;
        if let Some(run_id) = &self.supersedes_run_id {
            validate_identifier(run_id)?;
        }
        if let Some(source_fingerprint) = &self.source_fingerprint_sha256 {
            validate_hash(source_fingerprint)?;
        }
        if !matches!(
            (
                self.supersession_kind,
                self.supersedes_run_id.as_ref(),
                self.source_fingerprint_sha256.as_ref(),
            ),
            (None, None, None | Some(_))
                | (
                    Some(FormalRunSupersessionKind::CancelledRerun),
                    Some(_),
                    None | Some(_)
                )
                | (
                    Some(FormalRunSupersessionKind::LateAmendment),
                    Some(_),
                    Some(_)
                )
                | (
                    Some(FormalRunSupersessionKind::ManualRerun),
                    Some(_),
                    None | Some(_)
                )
        ) {
            return invalid();
        }
        if self.window_start_unix_ms == 0
            || self.window_end_exclusive_unix_ms <= self.window_start_unix_ms
            || self.binding_version == 0
            || self.output_contract_version == 0
            || self.now_unix_ms == 0
            || !self.route.is_object()
            || serde_json::to_vec(&self.route)
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?
                .len()
                > 65_536
        {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimPeriodDisposition {
    Claimed,
    Existing,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClaimPeriodResult {
    pub disposition: ClaimPeriodDisposition,
    pub run: FormalRunRecord,
    pub superseded_run_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormalRunSupersessionKind {
    CancelledRerun,
    LateAmendment,
    ManualRerun,
}

impl FormalRunSupersessionKind {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::CancelledRerun => "cancelled_rerun",
            Self::LateAmendment => "late_amendment",
            Self::ManualRerun => "manual_rerun",
        }
    }

    pub(crate) fn parse(value: &str) -> Result<Self, XingshiFormalError> {
        match value {
            "cancelled_rerun" => Ok(Self::CancelledRerun),
            "late_amendment" => Ok(Self::LateAmendment),
            "manual_rerun" => Ok(Self::ManualRerun),
            _ => Err(XingshiFormalError::new(
                XingshiFormalErrorKind::StorageIntegrity,
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FormalRunRecord {
    pub run_id: String,
    pub job_id: String,
    pub workspace_id: String,
    pub task_kind: FormalTaskKind,
    pub period_key: String,
    pub generation: u64,
    pub supersedes_run_id: Option<String>,
    pub supersession_kind: Option<FormalRunSupersessionKind>,
    pub trigger_kind: String,
    pub status: FormalRunStatus,
    pub timezone_name: String,
    pub window_start_unix_ms: u64,
    pub window_end_exclusive_unix_ms: u64,
    pub graph_id: String,
    pub graph_hash: String,
    pub binding_version: u32,
    pub prompt_bundle_hash: String,
    pub output_contract_version: u32,
    pub route: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_selection: Option<FormalSourceSelection>,
    pub source_manifest_sha256: Option<String>,
    pub source_fingerprint_sha256: Option<String>,
    pub error_code: Option<String>,
    pub revision: u64,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
}

impl FormalRunRecord {
    pub fn effective_period_key(&self) -> Result<String, XingshiFormalError> {
        if self.task_kind == FormalTaskKind::YearlyJournal {
            crate::source::yearly_journal_effective_period_key(&self.period_key,
                &self.timezone_name, self.window_start_unix_ms, self.window_end_exclusive_unix_ms)
        } else {
            Ok(self.period_key.clone())
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalSourceSelection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_before: Option<String>,
    #[serde(default)]
    pub source_ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormalSettingsRecord {
    pub workspace_id: String,
    pub enabled: bool,
    pub timezone_name: String,
    pub binding_profile_id: String,
    pub revision: u64,
    pub created_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertFormalSettingsRequest {
    pub workspace_id: String,
    pub enabled: bool,
    pub timezone_name: String,
    pub binding_profile_id: String,
    pub expected_revision: Option<u64>,
    pub now_unix_ms: u64,
}

impl UpsertFormalSettingsRequest {
    pub(crate) fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.timezone_name)?;
        validate_identifier(&self.binding_profile_id)?;
        if self.binding_profile_id != crate::XINGSHI_FORMAL_BINDING_PROFILE_ID
            || self.expected_revision == Some(0)
            || self.now_unix_ms == 0
        {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormalRuntimeHealth {
    pub workspace_id: String,
    pub settings_revision: Option<u64>,
    pub pending_runs: u64,
    pub running_runs: u64,
    pub blocked_runs: u64,
    pub failed_runs: u64,
    pub oldest_active_updated_at_unix_ms: Option<u64>,
    pub observed_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartStepRequest {
    pub run_id: String,
    pub step_id: String,
    pub step_kind: FormalStepKind,
    pub attempt: u32,
    pub input_sha256: String,
    pub input_artifact_refs: Vec<String>,
    pub now_unix_ms: u64,
}

impl StartStepRequest {
    pub(crate) fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.run_id)?;
        validate_identifier(&self.step_id)?;
        validate_hash(&self.input_sha256)?;
        if self.attempt == 0 || self.input_artifact_refs.len() > 256 || self.now_unix_ms == 0 {
            return invalid();
        }
        for artifact in &self.input_artifact_refs {
            validate_identifier(artifact)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishStepRequest {
    pub run_id: String,
    pub step_id: String,
    pub attempt: u32,
    pub input_sha256: String,
    pub status: FormalStepStatus,
    pub output_sha256: Option<String>,
    pub output_artifact_ref: Option<String>,
    pub beichen_run_id: Option<String>,
    pub error_code: Option<String>,
    pub now_unix_ms: u64,
}

impl FinishStepRequest {
    pub(crate) fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.run_id)?;
        validate_identifier(&self.step_id)?;
        validate_hash(&self.input_sha256)?;
        if let Some(hash) = &self.output_sha256 {
            validate_hash(hash)?;
        }
        for value in [
            self.output_artifact_ref.as_deref(),
            self.beichen_run_id.as_deref(),
            self.error_code.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            validate_identifier(value)?;
        }
        if self.attempt == 0
            || self.now_unix_ms == 0
            || !self.status.is_terminal()
            || matches!(
                self.status,
                FormalStepStatus::Completed | FormalStepStatus::CompletedNoop
            ) != self.output_sha256.is_some()
            || matches!(
                self.status,
                FormalStepStatus::Failed | FormalStepStatus::Blocked
            ) != self.error_code.is_some()
        {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FormalStepRecord {
    pub run_id: String,
    pub step_id: String,
    pub step_kind: FormalStepKind,
    pub status: FormalStepStatus,
    pub attempt: u32,
    pub input_sha256: String,
    pub output_sha256: Option<String>,
    pub input_artifact_refs: Vec<String>,
    pub output_artifact_ref: Option<String>,
    pub beichen_run_id: Option<String>,
    pub error_code: Option<String>,
    pub started_at_unix_ms: u64,
    pub finished_at_unix_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordBarrierRequest {
    pub run_id: String,
    pub barrier_id: String,
    pub barrier_kind: FormalBarrierKind,
    pub status: BarrierStatus,
    pub evidence: Value,
    pub now_unix_ms: u64,
}

impl RecordBarrierRequest {
    pub(crate) fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.run_id)?;
        validate_identifier(&self.barrier_id)?;
        if self.now_unix_ms == 0
            || serde_json::to_vec(&self.evidence)
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?
                .len()
                > MAX_TEXT_BYTES
        {
            return invalid();
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BarrierReceipt {
    pub run_id: String,
    pub barrier_id: String,
    pub barrier_kind: FormalBarrierKind,
    pub status: BarrierStatus,
    pub evidence: Value,
    pub evidence_sha256: String,
    pub recorded_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FormalRunReceipt {
    pub receipt_id: String,
    pub run_id: String,
    pub status: FormalRunStatus,
    pub barrier_summary: Value,
    pub commit_ids: Vec<String>,
    pub result: Value,
    pub result_sha256: String,
    pub completed_at_unix_ms: u64,
}

/// The authoritative, read-only projection of one formal period head.
///
/// This deliberately carries the persisted head fence separately from the run
/// revision. Callers can therefore observe the current owner row without
/// treating a completed run as successful when its matching receipt is absent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FormalPeriodHeadRecord {
    pub run_id: String,
    pub job_id: String,
    pub generation: u64,
    pub run_status: FormalRunStatus,
    pub run_revision: u64,
    pub updated_at_unix_ms: u64,
    pub head_revision: u64,
    pub receipt_id: Option<String>,
    pub receipt_status: Option<FormalRunStatus>,
    pub completed_at_unix_ms: Option<u64>,
    pub job: JobRecord,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FormalPeriodHeadResult {
    pub task_kind: FormalTaskKind,
    pub period_key: String,
    pub head: Option<FormalPeriodHeadRecord>,
    pub formal_completion_confirmed: bool,
}

pub(crate) fn validate_identifier(value: &str) -> Result<(), XingshiFormalError> {
    if value.is_empty()
        || value.len() > MAX_IDENTIFIER_BYTES
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/')
        })
    {
        return invalid();
    }
    Ok(())
}

pub(crate) fn validate_formal_period_key(
    task_kind: FormalTaskKind,
    period_key: &str,
) -> Result<(), XingshiFormalError> {
    let parse_year = |value: &str| -> Option<i32> {
        if value.len() != 4 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let year = value.parse::<i32>().ok()?;
        (1..=9999).contains(&year).then_some(year)
    };
    match task_kind {
        FormalTaskKind::DailyEvent
        | FormalTaskKind::DailyCognitionAndTemporaryKnowledge
        | FormalTaskKind::DailyRelationshipAndOrganization => {
            if period_key.len() != 10
                || period_key.as_bytes().get(4) != Some(&b'-')
                || period_key.as_bytes().get(7) != Some(&b'-')
            {
                return invalid();
            }
            NaiveDate::parse_from_str(period_key, "%Y-%m-%d")
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
        }
        FormalTaskKind::WeeklyJournal => {
            if period_key.len() != 8 || period_key.get(4..6) != Some("-W") {
                return invalid();
            }
            let year = parse_year(&period_key[..4])
                .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
            let week = period_key[6..]
                .parse::<u32>()
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
            if !period_key[6..].bytes().all(|byte| byte.is_ascii_digit())
                || NaiveDate::from_isoywd_opt(year, week, Weekday::Mon).is_none()
            {
                return invalid();
            }
        }
        FormalTaskKind::MonthlyJournal | FormalTaskKind::MonthlyBackup => {
            if period_key.len() != 7 || period_key.as_bytes().get(4) != Some(&b'-') {
                return invalid();
            }
            parse_year(&period_key[..4])
                .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
            let month = period_key[5..]
                .parse::<u32>()
                .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
            if !period_key[5..].bytes().all(|byte| byte.is_ascii_digit())
                || !(1..=12).contains(&month)
            {
                return invalid();
            }
        }
        FormalTaskKind::YearlyJournal => {
            parse_year(period_key)
                .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
        }
    }
    Ok(())
}

pub(crate) fn validate_hash(value: &str) -> Result<(), XingshiFormalError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return invalid();
    }
    Ok(())
}

pub(crate) fn validate_text(
    value: &str,
    allow_empty: bool,
    max_bytes: usize,
) -> Result<(), XingshiFormalError> {
    if (!allow_empty && value.trim().is_empty()) || value.len() > max_bytes {
        return invalid();
    }
    Ok(())
}

pub(crate) fn to_i64(value: u64) -> Result<i64, XingshiFormalError> {
    i64::try_from(value)
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))
}

pub(crate) fn to_u64(value: i64) -> Result<u64, XingshiFormalError> {
    u64::try_from(value)
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))
}

pub(crate) fn to_i32(value: u32) -> Result<i32, XingshiFormalError> {
    i32::try_from(value)
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))
}

pub(crate) fn to_u32(value: i32) -> Result<u32, XingshiFormalError> {
    u32::try_from(value)
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))
}

fn invalid<T>() -> Result<T, XingshiFormalError> {
    Err(XingshiFormalError::new(
        XingshiFormalErrorKind::InvalidRequest,
    ))
}

pub(crate) fn formal_payload_storage_error(error: &postgres::Error) -> Option<XingshiFormalError> {
    let db = error.as_db_error()?;
    match db.code().code() {
        "XX001" if db.message().starts_with("formal memory") => Some(
            XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::StorageIntegrity,
                "xingshi.formal_memory.payload_integrity_failed",
            ),
        ),
        "22001" if db.message().starts_with("formal memory") => Some(
            XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::InvalidRequest,
                "xingshi.formal_memory.logical_or_physical_budget_exceeded",
            ),
        ),
        "22023" if db.message().starts_with("formal memory") => Some(
            XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::InvalidRequest,
                "xingshi.formal_memory.logical_write_intent_required",
            ),
        ),
        "55P03" | "57014" => Some(XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::StorageUnavailable,
            "xingshi.formal.storage_busy",
        )),
        _ => None,
    }
}

#[cfg(test)]
mod period_key_tests {
    use super::*;

    fn claim_request(task_kind: FormalTaskKind, period_key: &str) -> ClaimPeriodRequest {
        ClaimPeriodRequest {
            source_selection: None,
            run_id: "run-1".to_owned(),
            job_id: "job-1".to_owned(),
            workspace_id: "workspace-1".to_owned(),
            task_kind,
            period_key: period_key.to_owned(),
            trigger_kind: "manual".to_owned(),
            timezone_name: "Asia/Hong_Kong".to_owned(),
            window_start_unix_ms: 1,
            window_end_exclusive_unix_ms: 2,
            graph_id: "default-memory".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: serde_json::json!({"model_id": "test"}),
            supersession_kind: None,
            supersedes_run_id: None,
            source_fingerprint_sha256: None,
            now_unix_ms: 1,
        }
    }

    #[test]
    fn formal_period_keys_are_strictly_paired_with_task_kinds() {
        for (task_kind, period_key) in [
            (FormalTaskKind::WeeklyJournal, "2020-W53"),
            (FormalTaskKind::MonthlyJournal, "2026-01"),
            (FormalTaskKind::MonthlyBackup, "2026-12"),
            (FormalTaskKind::YearlyJournal, "2026"),
        ] {
            assert!(validate_formal_period_key(task_kind, period_key).is_ok());
            assert!(claim_request(task_kind, period_key).validate().is_ok());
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
            assert!(validate_formal_period_key(task_kind, period_key).is_err());
            assert!(claim_request(task_kind, period_key).validate().is_err());
        }
    }

    #[test]
    fn trusted_recovery_repair_claim_kind_is_valid() {
        let mut request = claim_request(FormalTaskKind::WeeklyJournal, "2026-W35");
        request.trigger_kind = "recovery_repair".to_owned();
        assert!(request.validate().is_ok());

        request.trigger_kind = "external_repair".to_owned();
        assert_eq!(
            request
                .validate()
                .expect_err("untrusted trigger kind")
                .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );
    }

    #[test]
    fn canonical_step_and_terminal_barrier_have_stable_storage_names() {
        assert_eq!(
            FormalStepKind::DailyCognitionAndTemporaryKnowledge.as_str(),
            "daily_cognition_and_temporary_knowledge"
        );
        assert_eq!(
            FormalStepKind::parse("daily_cognition_and_temporary_knowledge")
                .expect("canonical cognition step"),
            FormalStepKind::DailyCognitionAndTemporaryKnowledge
        );
        assert_eq!(FormalBarrierKind::CommitApplied.as_str(), "commit_applied");
        assert_eq!(
            FormalBarrierKind::parse("commit_applied").expect("commit barrier"),
            FormalBarrierKind::CommitApplied
        );
    }
}
