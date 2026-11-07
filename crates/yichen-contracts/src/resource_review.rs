use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::resource_stage1_pending::{invalid, validate_sha256};
use crate::{
    ContractValidationError, ResourceStage2InformationReviewDraft,
    ResourceStage2InformationReviewPending, ResourceStage3CandidateManifest,
    ResourceStage3CorpusReviewPending, ResourceStage3ReviewDecision,
};

pub const RESOURCE_REVIEW_MAX_PAGE_SIZE: u16 = 200;
pub const RESOURCE_REVIEW_MAX_BATCH_TARGETS: usize = 64;
pub const RESOURCE_REVIEW_MAX_CLAIM_LEASE_MS: u64 = 86_400_000;
pub const RESOURCE_REVIEW_MAX_ANOMALY_FLAGS: usize = 32;
pub const RESOURCE_REVIEW_MAX_REASON_BYTES: usize = 8_192;
pub const RESOURCE_REVIEW_MAX_EVENT_PAYLOAD_BYTES: usize = 65_536;
pub const RESOURCE_REVIEW_INVALID_DIAGNOSTIC_CODE: &str = "resource.review.record_schema_invalid";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceReviewStage {
    Stage2,
    Stage3,
}

/// Identifies the durable active-review store that produced a degraded row.
/// The opaque fingerprint, not a possibly corrupt database identifier, is the
/// authority used by the explicit quarantine CAS command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceReviewInvalidSource {
    Stage1Legacy,
    Stage1Direct,
    Unified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceReviewQuarantineBlockedReason {
    PublicationUncertain,
}

/// Safe, bounded projection for one active review row that cannot be decoded
/// under the current contract. It deliberately contains no pending payload,
/// prompt, source path, or draft body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewInvalidEntry {
    pub source: ResourceReviewInvalidSource,
    pub invalid_id: String,
    pub record_label: Option<String>,
    pub entry_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub resource_id: Option<u64>,
    pub stage: Option<ResourceReviewStage>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub record_fingerprint_sha256: String,
    pub diagnostic_code: String,
    pub quarantine_blocked_reason: Option<ResourceReviewQuarantineBlockedReason>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ResourceReviewInvalidEntry {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_review_invalid.invalid_id", &self.invalid_id)?;
        validate_optional_id(
            "resource_review_invalid.record_label",
            self.record_label.as_deref(),
        )?;
        validate_optional_id("resource_review_invalid.entry_id", self.entry_id.as_deref())?;
        validate_sha256(
            "resource_review_invalid.record_fingerprint_sha256",
            &self.record_fingerprint_sha256,
        )?;
        validate_id(
            "resource_review_invalid.diagnostic_code",
            &self.diagnostic_code,
        )?;
        if self.expected_revision == 0
            || self.updated_at_unix_ms == 0
            || self.resource_id == Some(0)
            || match self.source {
                ResourceReviewInvalidSource::Stage1Legacy
                | ResourceReviewInvalidSource::Stage1Direct => {
                    self.resource_id.is_some() || self.stage.is_some()
                }
                // A damaged or future unified stage identifier must still be
                // representable as one red recovery row.
                ResourceReviewInvalidSource::Unified => self.resource_id.is_none(),
            }
        {
            return Err(invalid(
                "resource_review_invalid",
                "contains an invalid source, identity, revision, or timestamp",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewQuarantineRequest {
    pub source: ResourceReviewInvalidSource,
    pub invalid_id: String,
    /// Exact active-row label returned by the degraded list projection. This
    /// keeps quarantine O(1) instead of scanning an owner's complete queue.
    #[serde(default)]
    pub record_label: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub record_fingerprint_sha256: String,
}

impl ResourceReviewQuarantineRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_review_quarantine.invalid_id", &self.invalid_id)?;
        validate_optional_id(
            "resource_review_quarantine.record_label",
            self.record_label.as_deref(),
        )?;
        validate_sha256(
            "resource_review_quarantine.record_fingerprint_sha256",
            &self.record_fingerprint_sha256,
        )?;
        if self.expected_revision == 0 || self.record_label.is_none() {
            return Err(invalid(
                "resource_review_quarantine",
                "requires an exact record label and positive revision",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewQuarantineResult {
    pub source: ResourceReviewInvalidSource,
    pub invalid_id: String,
    pub diagnostic_event_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub quarantined_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceReviewPayloadKind {
    Stage2Information,
    Stage3Corpus,
}

impl ResourceReviewPayloadKind {
    #[must_use]
    pub const fn stage(self) -> ResourceReviewStage {
        match self {
            Self::Stage2Information => ResourceReviewStage::Stage2,
            Self::Stage3Corpus => ResourceReviewStage::Stage3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceReviewState {
    Pending,
    Publishing,
    Published,
    Returned,
    Rejected,
    Stale,
    IntegrityBlocked,
}

impl ResourceReviewState {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Published | Self::Returned | Self::Rejected | Self::Stale
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceReviewAnomalyFlag {
    MissingStagePayload,
    CandidateDigestMismatch,
    SourceFenceStale,
    PublicationReceiptMissing,
    PublicationReceiptMismatch,
    LegacyUnreconciled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewHeader {
    pub review_id: String,
    pub owner_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: Option<String>,
    pub stage: ResourceReviewStage,
    pub payload_kind: ResourceReviewPayloadKind,
    pub payload_ref: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub classification_id: Option<String>,
    pub pipeline_id: Option<String>,
    pub source_fence_sha256: String,
    pub candidate_sha256: String,
    pub state: ResourceReviewState,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pending_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub draft_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub decision_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publication_revision: u64,
    pub claimed_by: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub claim_expires_at_unix_ms: Option<u64>,
    pub anomaly_flags: Vec<ResourceReviewAnomalyFlag>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ResourceReviewHeader {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        for (field, value) in [
            ("resource_review_header.review_id", self.review_id.as_str()),
            ("resource_review_header.owner_id", self.owner_id.as_str()),
            (
                "resource_review_header.payload_ref",
                self.payload_ref.as_str(),
            ),
        ] {
            validate_id(field, value)?;
        }
        validate_optional_id("resource_review_header.item_id", self.item_id.as_deref())?;
        validate_optional_id(
            "resource_review_header.classification_id",
            self.classification_id.as_deref(),
        )?;
        validate_optional_id(
            "resource_review_header.pipeline_id",
            self.pipeline_id.as_deref(),
        )?;
        validate_sha256(
            "resource_review_header.source_fence_sha256",
            &self.source_fence_sha256,
        )?;
        validate_sha256(
            "resource_review_header.candidate_sha256",
            &self.candidate_sha256,
        )?;
        if self.resource_id == 0
            || self.generation == 0
            || self.revision == 0
            || self.pending_revision == 0
            || self.payload_kind.stage() != self.stage
            || match self.stage {
                ResourceReviewStage::Stage2 => {
                    self.item_id.is_none()
                        || self.classification_id.is_none()
                        || self.pipeline_id.is_none()
                }
                ResourceReviewStage::Stage3 => self.classification_id.is_some(),
            }
            || self.anomaly_flags.len() > RESOURCE_REVIEW_MAX_ANOMALY_FLAGS
            || !strictly_sorted_unique(&self.anomaly_flags)
            || self.created_at_unix_ms == 0
            || self.updated_at_unix_ms < self.created_at_unix_ms
            || self.claimed_by.is_some() != self.claim_expires_at_unix_ms.is_some()
            || self.claimed_by.as_deref().is_some_and(invalid_id)
            || (matches!(
                self.state,
                ResourceReviewState::Publishing | ResourceReviewState::Published
            ) && self.publication_revision == 0)
            || (matches!(
                self.state,
                ResourceReviewState::Returned | ResourceReviewState::Rejected
            ) && self.decision_revision == 0)
        {
            return Err(invalid(
                "resource_review_header",
                "contains inconsistent identity, revisions, state, claim, or anomaly flags",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewCursor {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    pub review_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewListFilter {
    pub stages: Vec<ResourceReviewStage>,
    pub states: Vec<ResourceReviewState>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub resource_id: Option<u64>,
    pub item_id: Option<String>,
    pub classification_id: Option<String>,
    pub pipeline_id: Option<String>,
    pub claimed_by: Option<String>,
    pub has_anomaly: Option<bool>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub page_size: u16,
    pub before: Option<ResourceReviewCursor>,
}

impl ResourceReviewListFilter {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_optional_id("resource_review_filter.item_id", self.item_id.as_deref())?;
        validate_optional_id(
            "resource_review_filter.classification_id",
            self.classification_id.as_deref(),
        )?;
        validate_optional_id(
            "resource_review_filter.pipeline_id",
            self.pipeline_id.as_deref(),
        )?;
        validate_optional_id(
            "resource_review_filter.claimed_by",
            self.claimed_by.as_deref(),
        )?;
        if self.page_size == 0
            || self.page_size > RESOURCE_REVIEW_MAX_PAGE_SIZE
            || self.resource_id == Some(0)
            || self.before.as_ref().is_some_and(|cursor| {
                cursor.updated_at_unix_ms == 0 || invalid_id(&cursor.review_id)
            })
            || !strictly_sorted_unique(&self.stages)
            || !strictly_sorted_unique(&self.states)
        {
            return Err(invalid(
                "resource_review_filter",
                "contains invalid filters, cursor, or page size",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewPage {
    pub entries: Vec<ResourceReviewHeader>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invalid_entries: Vec<ResourceReviewInvalidEntry>,
    pub next_cursor: Option<ResourceReviewCursor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceReviewBatchAction {
    Claim {
        #[cfg_attr(feature = "typescript", ts(type = "number"))]
        lease_duration_ms: u64,
    },
    Release,
}

impl ResourceReviewBatchAction {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Self::Claim { lease_duration_ms } = self
            && (*lease_duration_ms == 0 || *lease_duration_ms > RESOURCE_REVIEW_MAX_CLAIM_LEASE_MS)
        {
            return Err(invalid(
                "resource_review_batch.action.lease_duration_ms",
                "must be within the bounded review claim lease",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewBatchPlanRequest {
    pub query_sha256: String,
    pub action: ResourceReviewBatchAction,
    pub review_ids: Vec<String>,
}

impl ResourceReviewBatchPlanRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_sha256(
            "resource_review_batch_plan.query_sha256",
            &self.query_sha256,
        )?;
        self.action.validate()?;
        if self.review_ids.is_empty() || self.review_ids.len() > RESOURCE_REVIEW_MAX_BATCH_TARGETS {
            return Err(invalid(
                "resource_review_batch_plan.review_ids",
                "must contain a bounded non-empty target set",
            ));
        }
        let mut previous = None;
        for review_id in &self.review_ids {
            validate_numeric_id("resource_review_batch_plan.review_ids", review_id)?;
            if previous.is_some_and(|value: &str| value >= review_id.as_str()) {
                return Err(invalid(
                    "resource_review_batch_plan.review_ids",
                    "must be strictly sorted and unique",
                ));
            }
            previous = Some(review_id.as_str());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewBatchTargetFence {
    pub review_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub review_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pending_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub draft_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub decision_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publication_revision: u64,
    pub source_fence_sha256: String,
    pub candidate_sha256: String,
}

impl ResourceReviewBatchTargetFence {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_numeric_id("resource_review_batch_target.review_id", &self.review_id)?;
        if self.review_revision == 0 || self.pending_revision == 0 {
            return Err(invalid(
                "resource_review_batch_target.revisions",
                "must preserve a positive review and pending revision",
            ));
        }
        validate_sha256(
            "resource_review_batch_target.source_fence_sha256",
            &self.source_fence_sha256,
        )?;
        validate_sha256(
            "resource_review_batch_target.candidate_sha256",
            &self.candidate_sha256,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceReviewBatchPlanDisposition {
    Ready,
    NotFound,
    StateConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewBatchPlanItem {
    pub review_id: String,
    pub disposition: ResourceReviewBatchPlanDisposition,
    pub fence: Option<ResourceReviewBatchTargetFence>,
    pub code: Option<String>,
}

impl ResourceReviewBatchPlanItem {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_numeric_id("resource_review_batch_plan_item.review_id", &self.review_id)?;
        if let Some(fence) = &self.fence {
            fence.validate()?;
            if fence.review_id != self.review_id {
                return Err(invalid(
                    "resource_review_batch_plan_item.fence",
                    "must belong to the same review",
                ));
            }
        }
        let ready = self.disposition == ResourceReviewBatchPlanDisposition::Ready;
        if ready != self.fence.is_some() || ready == self.code.is_some() {
            return Err(invalid(
                "resource_review_batch_plan_item",
                "ready items require only a fence and blocked items require only a code",
            ));
        }
        if let Some(code) = &self.code {
            validate_id("resource_review_batch_plan_item.code", code)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewBatchPlan {
    pub plan_sha256: String,
    pub owner_id: String,
    pub query_sha256: String,
    pub action: ResourceReviewBatchAction,
    pub items: Vec<ResourceReviewBatchPlanItem>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

impl ResourceReviewBatchPlan {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_sha256("resource_review_batch_plan.plan_sha256", &self.plan_sha256)?;
        validate_id("resource_review_batch_plan.owner_id", &self.owner_id)?;
        validate_sha256(
            "resource_review_batch_plan.query_sha256",
            &self.query_sha256,
        )?;
        self.action.validate()?;
        if self.items.is_empty() || self.items.len() > RESOURCE_REVIEW_MAX_BATCH_TARGETS {
            return Err(invalid(
                "resource_review_batch_plan.items",
                "must contain a bounded non-empty target set",
            ));
        }
        let mut previous = None;
        for item in &self.items {
            item.validate()?;
            if previous.is_some_and(|value: &str| value >= item.review_id.as_str()) {
                return Err(invalid(
                    "resource_review_batch_plan.items",
                    "must be strictly sorted and unique",
                ));
            }
            previous = Some(item.review_id.as_str());
        }
        if self.created_at_unix_ms == 0 {
            return Err(invalid(
                "resource_review_batch_plan.created_at_unix_ms",
                "must be positive",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewBatchExecuteRequest {
    pub plan: ResourceReviewBatchPlan,
}

impl ResourceReviewBatchExecuteRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.plan.validate()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceReviewBatchExecutionStatus {
    Succeeded,
    Skipped,
    Conflict,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewBatchExecutionItem {
    pub review_id: String,
    pub status: ResourceReviewBatchExecutionStatus,
    pub header: Option<ResourceReviewHeader>,
    pub code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewBatchExecutionResult {
    pub plan_sha256: String,
    pub items: Vec<ResourceReviewBatchExecutionItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceReviewEventKind {
    Enqueued,
    Claimed,
    ClaimReleased,
    DraftSaved,
    Returned,
    Rejected,
    PublicationClaimed,
    Published,
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewEventCursor {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
    pub event_id: String,
}

impl ResourceReviewEventCursor {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_numeric_id("resource_review_event_cursor.event_id", &self.event_id)?;
        if self.created_at_unix_ms == 0 {
            return Err(invalid(
                "resource_review_event_cursor.created_at_unix_ms",
                "must be positive",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewEventListFilter {
    pub review_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub page_size: u16,
    pub after: Option<ResourceReviewEventCursor>,
}

impl ResourceReviewEventListFilter {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_numeric_id("resource_review_event_filter.review_id", &self.review_id)?;
        if self.page_size == 0 || self.page_size > RESOURCE_REVIEW_MAX_PAGE_SIZE {
            return Err(invalid(
                "resource_review_event_filter.page_size",
                "must be within the bounded review page size",
            ));
        }
        if let Some(cursor) = &self.after {
            cursor.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewEvent {
    pub event_id: String,
    pub owner_id: String,
    pub review_id: String,
    pub kind: ResourceReviewEventKind,
    pub actor_id: String,
    pub from_state: Option<ResourceReviewState>,
    pub to_state: Option<ResourceReviewState>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub review_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub draft_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub decision_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publication_revision: u64,
    pub payload_sha256: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub payload: Value,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub created_at_unix_ms: u64,
}

impl ResourceReviewEvent {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_numeric_id("resource_review_event.event_id", &self.event_id)?;
        validate_numeric_id("resource_review_event.review_id", &self.review_id)?;
        validate_id("resource_review_event.owner_id", &self.owner_id)?;
        validate_id("resource_review_event.actor_id", &self.actor_id)?;
        if let Some(digest) = &self.payload_sha256 {
            validate_sha256("resource_review_event.payload_sha256", digest)?;
        }
        let payload_bytes = serde_json::to_vec(&self.payload).map_err(|_| {
            invalid(
                "resource_review_event.payload",
                "cannot encode the event payload",
            )
        })?;
        let (from_state, to_state, requires_digest) = match self.kind {
            ResourceReviewEventKind::Enqueued => (None, Some(ResourceReviewState::Pending), true),
            ResourceReviewEventKind::Claimed
            | ResourceReviewEventKind::ClaimReleased
            | ResourceReviewEventKind::DraftSaved => (
                Some(ResourceReviewState::Pending),
                Some(ResourceReviewState::Pending),
                matches!(self.kind, ResourceReviewEventKind::DraftSaved),
            ),
            ResourceReviewEventKind::Returned => (
                Some(ResourceReviewState::Pending),
                Some(ResourceReviewState::Returned),
                false,
            ),
            ResourceReviewEventKind::Rejected => (
                Some(ResourceReviewState::Pending),
                Some(ResourceReviewState::Rejected),
                false,
            ),
            ResourceReviewEventKind::PublicationClaimed => (
                Some(ResourceReviewState::Pending),
                Some(ResourceReviewState::Publishing),
                true,
            ),
            ResourceReviewEventKind::Published => {
                let valid_from = matches!(
                    self.from_state,
                    Some(ResourceReviewState::Publishing | ResourceReviewState::IntegrityBlocked)
                );
                if !valid_from {
                    return Err(invalid(
                        "resource_review_event.from_state",
                        "published events must follow publishing or integrity reconciliation",
                    ));
                }
                (self.from_state, Some(ResourceReviewState::Published), true)
            }
            ResourceReviewEventKind::Stale => {
                let valid_from = matches!(
                    self.from_state,
                    Some(
                        ResourceReviewState::Pending
                            | ResourceReviewState::Publishing
                            | ResourceReviewState::Published
                    )
                );
                if !valid_from {
                    return Err(invalid(
                        "resource_review_event.from_state",
                        "stale events must invalidate pending, publishing, or published review work",
                    ));
                }
                (self.from_state, Some(ResourceReviewState::Stale), true)
            }
        };
        if self.from_state != from_state
            || self.to_state != to_state
            || self.review_revision == 0
            || self.created_at_unix_ms == 0
            || !self.payload.is_object()
            || payload_bytes.len() > RESOURCE_REVIEW_MAX_EVENT_PAYLOAD_BYTES
            || self.payload_sha256.is_some() != requires_digest
            || (self.kind == ResourceReviewEventKind::Enqueued
                && (self.review_revision != 1
                    || self.draft_revision != 0
                    || self.decision_revision != 0
                    || self.publication_revision != 0))
            || (self.kind == ResourceReviewEventKind::DraftSaved && self.draft_revision == 0)
            || (matches!(
                self.kind,
                ResourceReviewEventKind::Returned | ResourceReviewEventKind::Rejected
            ) && self.decision_revision == 0)
            || (matches!(
                self.kind,
                ResourceReviewEventKind::PublicationClaimed | ResourceReviewEventKind::Published
            ) && self.publication_revision == 0)
        {
            return Err(invalid(
                "resource_review_event",
                "contains an inconsistent transition, revision, digest, or payload",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewEventPage {
    pub entries: Vec<ResourceReviewEvent>,
    pub next_cursor: Option<ResourceReviewEventCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewClaimCommand {
    pub review_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub actor_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub claim_expires_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub claimed_at_unix_ms: u64,
}

impl ResourceReviewClaimCommand {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_review_claim.review_id", &self.review_id)?;
        validate_id("resource_review_claim.actor_id", &self.actor_id)?;
        if self.expected_revision == 0
            || self.claimed_at_unix_ms == 0
            || self.claim_expires_at_unix_ms <= self.claimed_at_unix_ms
            || self
                .claim_expires_at_unix_ms
                .saturating_sub(self.claimed_at_unix_ms)
                > 86_400_000
        {
            return Err(invalid(
                "resource_review_claim",
                "contains an invalid revision, time, or lease duration",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewReleaseCommand {
    pub review_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub actor_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub released_at_unix_ms: u64,
}

impl ResourceReviewReleaseCommand {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_review_release.review_id", &self.review_id)?;
        validate_id("resource_review_release.actor_id", &self.actor_id)?;
        if self.expected_revision == 0 || self.released_at_unix_ms == 0 {
            return Err(invalid(
                "resource_review_release",
                "contains an invalid revision or timestamp",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewStage3Draft {
    pub pending_id: String,
    pub candidate_manifest_sha256: String,
    pub decision: ResourceStage3ReviewDecision,
    pub reason_code: String,
    pub note: String,
}

impl ResourceReviewStage3Draft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_review_stage3_draft.pending_id", &self.pending_id)?;
        validate_id(
            "resource_review_stage3_draft.reason_code",
            &self.reason_code,
        )?;
        validate_sha256(
            "resource_review_stage3_draft.candidate_manifest_sha256",
            &self.candidate_manifest_sha256,
        )?;
        if self.note.len() > RESOURCE_REVIEW_MAX_REASON_BYTES {
            return Err(invalid(
                "resource_review_stage3_draft.note",
                "exceeds the bounded review-note size",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum ResourceReviewDraftPayload {
    Stage2Information(ResourceStage2InformationReviewDraft),
    Stage3Corpus(ResourceReviewStage3Draft),
}

impl ResourceReviewDraftPayload {
    #[must_use]
    pub const fn payload_kind(&self) -> ResourceReviewPayloadKind {
        match self {
            Self::Stage2Information(_) => ResourceReviewPayloadKind::Stage2Information,
            Self::Stage3Corpus(_) => ResourceReviewPayloadKind::Stage3Corpus,
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Stage2Information(value) => value.validate(),
            Self::Stage3Corpus(value) => value.validate(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewDraftEnvelope {
    pub review_id: String,
    pub candidate_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_draft_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub draft_revision: u64,
    pub actor_id: String,
    pub payload: ResourceReviewDraftPayload,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ResourceReviewDraftEnvelope {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_review_draft.review_id", &self.review_id)?;
        validate_id("resource_review_draft.actor_id", &self.actor_id)?;
        validate_sha256(
            "resource_review_draft.candidate_sha256",
            &self.candidate_sha256,
        )?;
        self.payload.validate()?;
        if self.updated_at_unix_ms == 0
            || self.draft_revision != self.expected_draft_revision.saturating_add(1)
        {
            return Err(invalid(
                "resource_review_draft",
                "must advance the exact draft CAS revision once",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceReviewClosureKind {
    Return,
    Reject,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewClosureCommand {
    pub review_id: String,
    pub kind: ResourceReviewClosureKind,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_decision_revision: u64,
    pub actor_id: String,
    pub reason_code: String,
    pub note: String,
    pub replacement_payload_ref: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub decided_at_unix_ms: u64,
}

impl ResourceReviewClosureCommand {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        for (field, value) in [
            ("resource_review_closure.review_id", self.review_id.as_str()),
            ("resource_review_closure.actor_id", self.actor_id.as_str()),
            (
                "resource_review_closure.reason_code",
                self.reason_code.as_str(),
            ),
        ] {
            validate_id(field, value)?;
        }
        validate_optional_id(
            "resource_review_closure.replacement_payload_ref",
            self.replacement_payload_ref.as_deref(),
        )?;
        if self.expected_revision == 0
            || self.decided_at_unix_ms == 0
            || self.note.len() > RESOURCE_REVIEW_MAX_REASON_BYTES
            || (self.kind == ResourceReviewClosureKind::Return)
                != self.replacement_payload_ref.is_some()
        {
            return Err(invalid(
                "resource_review_closure",
                "contains an invalid revision, reason, time, or replacement reference",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewPublicationClaim {
    pub review_id: String,
    pub claim_id: String,
    pub idempotency_key: String,
    pub candidate_sha256: String,
    pub accepted_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_publication_revision: u64,
    pub actor_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub claimed_at_unix_ms: u64,
}

impl ResourceReviewPublicationClaim {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        for (field, value) in [
            (
                "resource_review_publication.review_id",
                self.review_id.as_str(),
            ),
            (
                "resource_review_publication.claim_id",
                self.claim_id.as_str(),
            ),
            (
                "resource_review_publication.idempotency_key",
                self.idempotency_key.as_str(),
            ),
            (
                "resource_review_publication.actor_id",
                self.actor_id.as_str(),
            ),
        ] {
            validate_id(field, value)?;
        }
        validate_sha256(
            "resource_review_publication.candidate_sha256",
            &self.candidate_sha256,
        )?;
        validate_sha256(
            "resource_review_publication.accepted_sha256",
            &self.accepted_sha256,
        )?;
        if self.expected_revision == 0 || self.claimed_at_unix_ms == 0 {
            return Err(invalid(
                "resource_review_publication",
                "contains an invalid revision or timestamp",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewPublicationReceipt {
    pub review_id: String,
    pub claim_id: String,
    pub accepted_sha256: String,
    pub canonical_content_sha256: String,
    pub stage_receipt_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub published_at_unix_ms: u64,
}

impl ResourceReviewPublicationReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_review_receipt.review_id", &self.review_id)?;
        validate_id("resource_review_receipt.claim_id", &self.claim_id)?;
        for (field, value) in [
            (
                "resource_review_receipt.accepted_sha256",
                self.accepted_sha256.as_str(),
            ),
            (
                "resource_review_receipt.canonical_content_sha256",
                self.canonical_content_sha256.as_str(),
            ),
            (
                "resource_review_receipt.stage_receipt_sha256",
                self.stage_receipt_sha256.as_str(),
            ),
        ] {
            validate_sha256(field, value)?;
        }
        if self.published_at_unix_ms == 0 {
            return Err(invalid(
                "resource_review_receipt.published_at_unix_ms",
                "must be positive",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum ResourceReviewDetailPayload {
    Stage2Information {
        pending: ResourceStage2InformationReviewPending,
        draft: Option<ResourceStage2InformationReviewDraft>,
    },
    Stage3Corpus {
        pending: ResourceStage3CorpusReviewPending,
        candidate: ResourceStage3CandidateManifest,
        draft: Option<ResourceReviewStage3Draft>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewDetail {
    pub header: ResourceReviewHeader,
    pub payload: ResourceReviewDetailPayload,
}

fn validate_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if invalid_id(value) {
        return Err(invalid(field, "must be bounded non-control text"));
    }
    Ok(())
}

fn validate_numeric_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    validate_id(field, value)?;
    let parsed = value
        .parse::<u64>()
        .ok()
        .filter(|parsed| *parsed > 0 && parsed.to_string() == value);
    if parsed.is_none() {
        return Err(invalid(field, "must be a canonical positive numeric ID"));
    }
    Ok(())
}

fn validate_optional_id(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), ContractValidationError> {
    if let Some(value) = value {
        validate_id(field, value)?;
    }
    Ok(())
}

fn invalid_id(value: &str) -> bool {
    value.trim().is_empty() || value.len() > 512 || value.chars().any(char::is_control)
}

fn strictly_sorted_unique<T: Ord>(values: &[T]) -> bool {
    values.windows(2).all(|window| window[0] < window[1])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> ResourceReviewHeader {
        ResourceReviewHeader {
            review_id: "1".to_owned(),
            owner_id: "owner-1".to_owned(),
            resource_id: 1,
            item_id: Some("item-1".to_owned()),
            stage: ResourceReviewStage::Stage2,
            payload_kind: ResourceReviewPayloadKind::Stage2Information,
            payload_ref: "10".to_owned(),
            generation: 1,
            classification_id: Some("resource.text".to_owned()),
            pipeline_id: Some("resource.stage2.text".to_owned()),
            source_fence_sha256: "a".repeat(64),
            candidate_sha256: "b".repeat(64),
            state: ResourceReviewState::Pending,
            revision: 1,
            pending_revision: 1,
            draft_revision: 0,
            decision_revision: 0,
            publication_revision: 0,
            claimed_by: None,
            claim_expires_at_unix_ms: None,
            anomaly_flags: Vec::new(),
            created_at_unix_ms: 10,
            updated_at_unix_ms: 10,
        }
    }

    #[test]
    fn header_rejects_cross_stage_payloads_and_invalid_claim_pairs() {
        let mut value = header();
        value.validate().expect("valid header");
        value.payload_kind = ResourceReviewPayloadKind::Stage3Corpus;
        assert!(value.validate().is_err());
        value.payload_kind = ResourceReviewPayloadKind::Stage2Information;
        value.claimed_by = Some("reviewer-1".to_owned());
        assert!(value.validate().is_err());
        let mut value = header();
        value.item_id = None;
        assert!(value.validate().is_err());

        value.stage = ResourceReviewStage::Stage3;
        value.payload_kind = ResourceReviewPayloadKind::Stage3Corpus;
        value.classification_id = None;
        value.pipeline_id = Some("resource.stage3.text".to_owned());
        value.validate().expect("resource-level Stage 3 header");
        value.item_id = Some("item-1".to_owned());
        value.validate().expect("item-level Stage 3 header");
        value.classification_id = Some("resource.text".to_owned());
        assert!(value.validate().is_err());
        assert!(!ResourceReviewState::IntegrityBlocked.is_terminal());
    }

    #[test]
    fn draft_requires_an_exact_single_revision_step() {
        let mut draft = ResourceReviewDraftEnvelope {
            review_id: "1".to_owned(),
            candidate_sha256: "b".repeat(64),
            expected_draft_revision: 0,
            draft_revision: 1,
            actor_id: "reviewer-1".to_owned(),
            payload: ResourceReviewDraftPayload::Stage3Corpus(ResourceReviewStage3Draft {
                pending_id: "pending-1".to_owned(),
                candidate_manifest_sha256: "b".repeat(64),
                decision: ResourceStage3ReviewDecision::PublishTestCorpus,
                reason_code: "reviewed".to_owned(),
                note: String::new(),
            }),
            updated_at_unix_ms: 20,
        };
        draft.validate().expect("exact CAS draft");
        draft.draft_revision = 3;
        assert!(draft.validate().is_err());
    }

    #[test]
    fn event_filter_uses_a_bounded_review_scoped_numeric_cursor() {
        let mut filter = ResourceReviewEventListFilter {
            review_id: "7".to_owned(),
            page_size: RESOURCE_REVIEW_MAX_PAGE_SIZE,
            after: Some(ResourceReviewEventCursor {
                created_at_unix_ms: 20,
                event_id: "11".to_owned(),
            }),
        };
        filter.validate().expect("bounded event filter");
        filter.page_size = RESOURCE_REVIEW_MAX_PAGE_SIZE + 1;
        assert!(filter.validate().is_err());
        filter.page_size = 1;
        filter.after.as_mut().expect("cursor").event_id = "011".to_owned();
        assert!(filter.validate().is_err());
    }

    #[test]
    fn event_contract_rejects_transition_and_digest_drift() {
        let mut event = ResourceReviewEvent {
            event_id: "1".to_owned(),
            owner_id: "owner-1".to_owned(),
            review_id: "7".to_owned(),
            kind: ResourceReviewEventKind::DraftSaved,
            actor_id: "reviewer-1".to_owned(),
            from_state: Some(ResourceReviewState::Pending),
            to_state: Some(ResourceReviewState::Pending),
            review_revision: 2,
            draft_revision: 1,
            decision_revision: 0,
            publication_revision: 0,
            payload_sha256: Some("a".repeat(64)),
            payload: serde_json::json!({}),
            created_at_unix_ms: 20,
        };
        event.validate().expect("valid draft event");
        event.payload_sha256 = None;
        assert!(event.validate().is_err());
        event.payload_sha256 = Some("a".repeat(64));
        event.kind = ResourceReviewEventKind::Published;
        event.to_state = Some(ResourceReviewState::Published);
        event.publication_revision = 1;
        assert!(event.validate().is_err());
    }

    #[test]
    fn source_fence_batch_stale_event_preserves_published_revision() {
        let event = ResourceReviewEvent {
            event_id: "2".to_owned(),
            owner_id: "owner-1".to_owned(),
            review_id: "7".to_owned(),
            kind: ResourceReviewEventKind::Stale,
            actor_id: "system:source-fence".to_owned(),
            from_state: Some(ResourceReviewState::Published),
            to_state: Some(ResourceReviewState::Stale),
            review_revision: 4,
            draft_revision: 1,
            decision_revision: 0,
            publication_revision: 1,
            payload_sha256: Some("a".repeat(64)),
            payload: serde_json::json!({"reason_code": "source_changed"}),
            created_at_unix_ms: 30,
        };

        event.validate().expect("published review may become stale");
    }
}
