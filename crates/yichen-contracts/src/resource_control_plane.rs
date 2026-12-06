use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::resource_stage1_pending::{invalid, validate_sha256};
use crate::{
    ContractValidationError, ResourceIndexReviewBoundaryDraft, ResourceIndexReviewFactDraft,
    ResourceReviewDraftEnvelope, ResourceReviewDraftPayload, ResourceStage1OperatorDecision,
    ResourceStage1ReviewQueueBinding,
};

pub const RESOURCE_CONTROL_PLANE_MAX_PAGE_SIZE: u16 = 200;
pub const RESOURCE_CONTROL_PLANE_MAX_TASKS_PER_RESOURCE: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceReviewSlotKind {
    Facts,
    Information,
    Knowledge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceReviewSlotState {
    Missing,
    Queued,
    Running,
    Waiting,
    Review,
    Publishing,
    Published,
    Returned,
    Rejected,
    Stale,
    IntegrityBlocked,
    Failed,
    Cancelled,
    NotApplicable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceSourceFenceVerification {
    Current,
    Stale,
    Missing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceAttentionDisposition {
    None,
    AutomaticRetry,
    Dependency,
    UserAction,
    Terminal,
}

impl ResourceAttentionDisposition {
    #[must_use]
    pub const fn requires_user_action(self) -> bool {
        matches!(self, Self::UserAction | Self::Terminal)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceSourceFenceProjection {
    pub observed_sha256: Option<String>,
    pub current_sha256: Option<String>,
    pub verification: ResourceSourceFenceVerification,
}

impl ResourceSourceFenceProjection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(value) = &self.observed_sha256 {
            validate_sha256("resource_source_fence.observed_sha256", value)?;
        }
        if let Some(value) = &self.current_sha256 {
            validate_sha256("resource_source_fence.current_sha256", value)?;
        }
        let valid = match self.verification {
            ResourceSourceFenceVerification::Current => {
                self.observed_sha256.is_some() && self.observed_sha256 == self.current_sha256
            }
            ResourceSourceFenceVerification::Stale => {
                self.observed_sha256.is_some()
                    && self.current_sha256.is_some()
                    && self.observed_sha256 != self.current_sha256
            }
            ResourceSourceFenceVerification::Missing => {
                self.observed_sha256.is_none() || self.current_sha256.is_none()
            }
        };
        if !valid {
            return Err(invalid(
                "resource_source_fence",
                "verification must exactly describe the observed and current fences",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewNotApplicableEvidence {
    pub reason_code: String,
    pub declared_by: String,
    pub source_fence: ResourceSourceFenceProjection,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub declared_at_unix_ms: u64,
}

impl ResourceReviewNotApplicableEvidence {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id(
            "resource_review_not_applicable.reason_code",
            &self.reason_code,
        )?;
        validate_id(
            "resource_review_not_applicable.declared_by",
            &self.declared_by,
        )?;
        self.source_fence.validate()?;
        if self.source_fence.verification != ResourceSourceFenceVerification::Current
            || self.declared_at_unix_ms == 0
        {
            return Err(invalid(
                "resource_review_not_applicable",
                "must be an explicit decision against the current source",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", content = "evidence", rename_all = "snake_case")]
pub enum ResourceReviewSlotRequirement {
    Required,
    NotApplicable(ResourceReviewNotApplicableEvidence),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewPublicationEvidence {
    pub receipt_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publication_revision: u64,
    pub source_fence_sha256: String,
    pub content_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub verified_at_unix_ms: u64,
}

impl ResourceReviewPublicationEvidence {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_review_publication.receipt_id", &self.receipt_id)?;
        validate_sha256(
            "resource_review_publication.source_fence_sha256",
            &self.source_fence_sha256,
        )?;
        validate_sha256(
            "resource_review_publication.content_sha256",
            &self.content_sha256,
        )?;
        if self.publication_revision == 0 || self.verified_at_unix_ms == 0 {
            return Err(invalid(
                "resource_review_publication",
                "must carry a positive formal publication revision and verification time",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewSlotBasis {
    pub requirement: ResourceReviewSlotRequirement,
    pub state: ResourceReviewSlotState,
    pub attention: ResourceAttentionDisposition,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub generation: Option<u64>,
    pub source_fence: ResourceSourceFenceProjection,
    pub publication: Option<ResourceReviewPublicationEvidence>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ResourceReviewSlotBasis {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.source_fence.validate()?;
        if let Some(publication) = &self.publication {
            publication.validate()?;
        }
        let valid_requirement = match &self.requirement {
            ResourceReviewSlotRequirement::Required => {
                self.state != ResourceReviewSlotState::NotApplicable
            }
            ResourceReviewSlotRequirement::NotApplicable(evidence) => {
                evidence.validate()?;
                self.state == ResourceReviewSlotState::NotApplicable
                    && self.generation.is_none()
                    && self.publication.is_none()
                    && self.source_fence == evidence.source_fence
            }
        };
        let valid_publication = if self.state == ResourceReviewSlotState::Published {
            self.generation.is_some_and(|value| value > 0)
                && self.source_fence.verification == ResourceSourceFenceVerification::Current
                && self.publication.as_ref().is_some_and(|publication| {
                    self.source_fence.observed_sha256.as_deref()
                        == Some(publication.source_fence_sha256.as_str())
                })
        } else {
            self.publication.is_none()
        };
        let valid_attention = match self.state {
            ResourceReviewSlotState::Missing | ResourceReviewSlotState::Review => {
                self.attention == ResourceAttentionDisposition::UserAction
            }
            ResourceReviewSlotState::Queued | ResourceReviewSlotState::Running => {
                matches!(
                    self.attention,
                    ResourceAttentionDisposition::None
                        | ResourceAttentionDisposition::AutomaticRetry
                )
            }
            ResourceReviewSlotState::Waiting => matches!(
                self.attention,
                ResourceAttentionDisposition::AutomaticRetry
                    | ResourceAttentionDisposition::Dependency
                    | ResourceAttentionDisposition::UserAction
            ),
            ResourceReviewSlotState::Publishing => matches!(
                self.attention,
                ResourceAttentionDisposition::None | ResourceAttentionDisposition::AutomaticRetry
            ),
            ResourceReviewSlotState::Published | ResourceReviewSlotState::NotApplicable => {
                self.attention == ResourceAttentionDisposition::None
            }
            ResourceReviewSlotState::Returned
            | ResourceReviewSlotState::Rejected
            | ResourceReviewSlotState::Stale
            | ResourceReviewSlotState::IntegrityBlocked
            | ResourceReviewSlotState::Failed
            | ResourceReviewSlotState::Cancelled => {
                self.attention == ResourceAttentionDisposition::Terminal
            }
        };
        if !valid_requirement
            || !valid_publication
            || !valid_attention
            || self.generation == Some(0)
            || self.updated_at_unix_ms == 0
        {
            return Err(invalid(
                "resource_review_slot_basis",
                "state, applicability, source verification, generation, or receipt is inconsistent",
            ));
        }
        Ok(())
    }

    #[must_use]
    pub fn satisfies_completion(&self) -> bool {
        match &self.requirement {
            ResourceReviewSlotRequirement::Required => {
                self.state == ResourceReviewSlotState::Published
                    && self.source_fence.verification == ResourceSourceFenceVerification::Current
                    && self.publication.is_some()
            }
            ResourceReviewSlotRequirement::NotApplicable(_) => {
                self.state == ResourceReviewSlotState::NotApplicable
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceFactsReviewSlot {
    pub basis: ResourceReviewSlotBasis,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub required_unit_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pending_unit_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publishing_unit_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub verified_receipt_count: u64,
}

impl ResourceFactsReviewSlot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.basis.validate()?;
        let accounted = self
            .pending_unit_count
            .saturating_add(self.publishing_unit_count)
            .saturating_add(self.verified_receipt_count);
        let required = matches!(
            self.basis.requirement,
            ResourceReviewSlotRequirement::Required
        );
        if (required
            && (accounted > self.required_unit_count
                || (self.basis.state == ResourceReviewSlotState::Published
                    && (self.required_unit_count == 0
                        || self.verified_receipt_count != self.required_unit_count))))
            || (!required
                && (self.required_unit_count != 0
                    || self.pending_unit_count != 0
                    || self.publishing_unit_count != 0
                    || self.verified_receipt_count != 0))
        {
            return Err(invalid(
                "resource_facts_review_slot",
                "counts or required facts semantics are inconsistent",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceInformationReviewSlot {
    pub basis: ResourceReviewSlotBasis,
    pub roster_sha256: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub roster_item_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub non_published_item_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub published_item_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub missing_item_count: u64,
}

impl ResourceInformationReviewSlot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.basis.validate()?;
        if let Some(digest) = &self.roster_sha256 {
            validate_sha256("resource_information_slot.roster_sha256", digest)?;
        }
        let accounted = self
            .non_published_item_count
            .saturating_add(self.published_item_count)
            .saturating_add(self.missing_item_count);
        let required = matches!(
            self.basis.requirement,
            ResourceReviewSlotRequirement::Required
        );
        if (required && self.roster_sha256.is_none())
            || (!required && self.roster_item_count != 0)
            || accounted != self.roster_item_count
            || (self.basis.state == ResourceReviewSlotState::Published
                && (self.roster_item_count == 0
                    || self.published_item_count != self.roster_item_count))
        {
            return Err(invalid(
                "resource_information_review_slot",
                "roster coverage or publication counts are inconsistent",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceKnowledgeReviewSlot {
    pub basis: ResourceReviewSlotBasis,
    pub corpus_id: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub corpus_version: Option<u64>,
    pub candidate_manifest_sha256: Option<String>,
    pub test_only: bool,
}

impl ResourceKnowledgeReviewSlot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.basis.validate()?;
        validate_optional_id(
            "resource_knowledge_slot.corpus_id",
            self.corpus_id.as_deref(),
        )?;
        if let Some(value) = &self.candidate_manifest_sha256 {
            validate_sha256("resource_knowledge_slot.candidate_manifest_sha256", value)?;
        }
        let published = self.basis.state == ResourceReviewSlotState::Published;
        let complete_corpus = self.corpus_id.is_some()
            && self.corpus_version.is_some_and(|value| value > 0)
            && self.candidate_manifest_sha256.is_some()
            && self.test_only;
        if self.corpus_version == Some(0)
            || (published != complete_corpus)
            || (matches!(
                self.basis.requirement,
                ResourceReviewSlotRequirement::NotApplicable(_)
            ) && (self.corpus_id.is_some()
                || self.corpus_version.is_some()
                || self.candidate_manifest_sha256.is_some()
                || self.test_only))
        {
            return Err(invalid(
                "resource_knowledge_review_slot",
                "published knowledge must name one isolated TEST corpus",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewRollup {
    pub owner_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub projection_revision: u64,
    pub facts: ResourceFactsReviewSlot,
    pub information: ResourceInformationReviewSlot,
    pub knowledge: ResourceKnowledgeReviewSlot,
    pub complete: bool,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ResourceReviewRollup {
    #[must_use]
    pub fn computed_complete(&self) -> bool {
        self.facts.basis.satisfies_completion()
            && self.information.basis.satisfies_completion()
            && self.knowledge.basis.satisfies_completion()
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_review_rollup.owner_id", &self.owner_id)?;
        self.facts.validate()?;
        self.information.validate()?;
        self.knowledge.validate()?;
        if self.resource_id == 0
            || self.projection_revision == 0
            || self.updated_at_unix_ms == 0
            || self.complete != self.computed_complete()
        {
            return Err(invalid(
                "resource_review_rollup",
                "identity, revision, time, or computed completion is inconsistent",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceTaskStage {
    Stage1,
    Stage2,
    Stage3,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceTaskSubject {
    Resource,
    Item { item_id: String },
    File { entry_id: String },
}

impl ResourceTaskSubject {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Resource => Ok(()),
            Self::Item { item_id } => validate_id("resource_task_subject.item_id", item_id),
            Self::File { entry_id } => validate_id("resource_task_subject.entry_id", entry_id),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceTaskState {
    Queued,
    Running,
    Cancelling,
    Waiting,
    Review,
    Publishing,
    Published,
    Failed,
    Cancelled,
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceTaskProgress {
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_units: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub total_units: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub basis_points: u16,
}

impl ResourceTaskProgress {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.basis_points > 10_000
            || self.completed_units > self.total_units
            || (self.total_units == 0 && self.completed_units != 0)
        {
            return Err(invalid(
                "resource_task_progress",
                "counts or basis points are inconsistent",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceTaskDependencyState {
    Current,
    Missing,
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceTaskDependency {
    Independent,
    CurrentStage1 {
        state: ResourceTaskDependencyState,
        record_id: Option<String>,
        #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
        publication_revision: Option<u64>,
        source_fence_sha256: Option<String>,
    },
    CurrentStage1Roster {
        state: ResourceTaskDependencyState,
        #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
        generation: Option<u64>,
        source_fence_sha256: Option<String>,
    },
}

impl ResourceTaskDependency {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::Independent => Ok(()),
            Self::CurrentStage1 {
                state,
                record_id,
                publication_revision,
                source_fence_sha256,
            } => {
                validate_optional_id("resource_task_dependency.record_id", record_id.as_deref())?;
                if let Some(value) = source_fence_sha256 {
                    validate_sha256("resource_task_dependency.source_fence_sha256", value)?;
                }
                let complete = record_id.is_some()
                    && publication_revision.is_some_and(|value| value > 0)
                    && source_fence_sha256.is_some();
                let valid_state = match state {
                    ResourceTaskDependencyState::Current => complete,
                    ResourceTaskDependencyState::Missing => {
                        record_id.is_none()
                            && publication_revision.is_none()
                            && source_fence_sha256.is_none()
                    }
                    ResourceTaskDependencyState::Stale => complete,
                };
                if publication_revision == &Some(0) || !valid_state {
                    return Err(invalid(
                        "resource_task_dependency",
                        "a current Stage1 dependency requires its exact record, revision, and source fence",
                    ));
                }
                Ok(())
            }
            Self::CurrentStage1Roster {
                state,
                generation,
                source_fence_sha256,
            } => {
                if let Some(value) = source_fence_sha256 {
                    validate_sha256("resource_task_dependency.source_fence_sha256", value)?;
                }
                let complete =
                    generation.is_some_and(|value| value > 0) && source_fence_sha256.is_some();
                let valid_state = match state {
                    ResourceTaskDependencyState::Current | ResourceTaskDependencyState::Stale => {
                        complete
                    }
                    ResourceTaskDependencyState::Missing => {
                        generation.is_none() && source_fence_sha256.is_none()
                    }
                };
                if generation == &Some(0) || !valid_state {
                    return Err(invalid(
                        "resource_task_dependency",
                        "a Stage1 roster dependency requires its exact generation and source fence",
                    ));
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceTaskProjection {
    pub task_id: String,
    pub owner_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub stage: ResourceTaskStage,
    pub subject: ResourceTaskSubject,
    pub source_kind: String,
    pub source_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub source_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub generation: u64,
    pub state: ResourceTaskState,
    pub attention: ResourceAttentionDisposition,
    pub progress: ResourceTaskProgress,
    pub dependency: ResourceTaskDependency,
    pub source_fence: ResourceSourceFenceProjection,
    pub review_id: Option<String>,
    pub error_code: Option<String>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ResourceTaskProjection {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        for (field, value) in [
            ("resource_task.task_id", self.task_id.as_str()),
            ("resource_task.owner_id", self.owner_id.as_str()),
            ("resource_task.source_kind", self.source_kind.as_str()),
            ("resource_task.source_id", self.source_id.as_str()),
        ] {
            validate_id(field, value)?;
        }
        validate_optional_id("resource_task.review_id", self.review_id.as_deref())?;
        validate_optional_id("resource_task.error_code", self.error_code.as_deref())?;
        self.progress.validate()?;
        self.dependency.validate()?;
        self.source_fence.validate()?;
        self.subject.validate()?;
        let dependency_matches_stage = match self.stage {
            ResourceTaskStage::Stage2 => {
                matches!(
                    self.dependency,
                    ResourceTaskDependency::CurrentStage1 { .. }
                        | ResourceTaskDependency::CurrentStage1Roster { .. }
                )
            }
            ResourceTaskStage::Stage1 | ResourceTaskStage::Stage3 => {
                self.dependency == ResourceTaskDependency::Independent
            }
        };
        let subject_matches_stage = match self.stage {
            ResourceTaskStage::Stage1 => matches!(
                self.subject,
                ResourceTaskSubject::Resource | ResourceTaskSubject::Item { .. }
            ),
            ResourceTaskStage::Stage2 => {
                matches!(
                    self.subject,
                    ResourceTaskSubject::Resource | ResourceTaskSubject::Item { .. }
                )
            }
            ResourceTaskStage::Stage3 => matches!(
                self.subject,
                ResourceTaskSubject::Resource
                    | ResourceTaskSubject::Item { .. }
                    | ResourceTaskSubject::File { .. }
            ),
        };
        let attention_matches_state = match self.state {
            ResourceTaskState::Queued
            | ResourceTaskState::Running
            | ResourceTaskState::Cancelling => matches!(
                self.attention,
                ResourceAttentionDisposition::None | ResourceAttentionDisposition::AutomaticRetry
            ),
            ResourceTaskState::Waiting => matches!(
                self.attention,
                ResourceAttentionDisposition::AutomaticRetry
                    | ResourceAttentionDisposition::Dependency
                    | ResourceAttentionDisposition::UserAction
            ),
            ResourceTaskState::Review => self.attention == ResourceAttentionDisposition::UserAction,
            ResourceTaskState::Publishing | ResourceTaskState::Published => {
                self.attention == ResourceAttentionDisposition::None
            }
            ResourceTaskState::Failed | ResourceTaskState::Cancelled | ResourceTaskState::Stale => {
                self.attention == ResourceAttentionDisposition::Terminal
            }
        };
        let published_dependency_current = self.state != ResourceTaskState::Published
            || self.stage != ResourceTaskStage::Stage2
            || matches!(
                self.dependency,
                ResourceTaskDependency::CurrentStage1 {
                    state: ResourceTaskDependencyState::Current,
                    ..
                } | ResourceTaskDependency::CurrentStage1Roster {
                    state: ResourceTaskDependencyState::Current,
                    ..
                }
            );
        if self.resource_id == 0
            || self.source_revision == 0
            || self.generation == 0
            || self.updated_at_unix_ms == 0
            || !dependency_matches_stage
            || !subject_matches_stage
            || !attention_matches_state
            || !published_dependency_current
            || (self.state == ResourceTaskState::Published
                && (self.progress.basis_points != 10_000
                    || self.source_fence.verification != ResourceSourceFenceVerification::Current))
        {
            return Err(invalid(
                "resource_task",
                "identity, stage dependency, source fence, progress, or publication is inconsistent",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceControlPlaneSummary {
    pub owner_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub projection_revision: u64,
    pub facts_state: ResourceReviewSlotState,
    pub information_state: ResourceReviewSlotState,
    pub knowledge_state: ResourceReviewSlotState,
    pub complete: bool,
    pub action_required: bool,
    pub task_states: Vec<ResourceTaskState>,
    pub task_stages: Vec<ResourceTaskStage>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub task_count: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

impl ResourceControlPlaneSummary {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_control_summary.owner_id", &self.owner_id)?;
        if self.resource_id == 0
            || self.projection_revision == 0
            || self.updated_at_unix_ms == 0
            || !strictly_sorted_unique(&self.task_states)
            || !strictly_sorted_unique(&self.task_stages)
            || (self.task_count == 0
                && (!self.task_states.is_empty() || !self.task_stages.is_empty()))
        {
            return Err(invalid(
                "resource_control_summary",
                "identity, revision, task facets, or timestamp is invalid",
            ));
        }
        Ok(())
    }

    #[must_use]
    pub fn from_detail(detail: &ResourceControlPlaneDetail) -> Self {
        let task_states = detail
            .tasks
            .iter()
            .map(|task| task.state)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let task_stages = detail
            .tasks
            .iter()
            .map(|task| task.stage)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let action_required = [
            &detail.rollup.facts.basis,
            &detail.rollup.information.basis,
            &detail.rollup.knowledge.basis,
        ]
        .into_iter()
        .any(|basis| basis.attention.requires_user_action())
            || detail
                .tasks
                .iter()
                .any(|task| task.attention.requires_user_action());
        Self {
            owner_id: detail.rollup.owner_id.clone(),
            resource_id: detail.rollup.resource_id,
            projection_revision: detail.rollup.projection_revision,
            facts_state: detail.rollup.facts.basis.state,
            information_state: detail.rollup.information.basis.state,
            knowledge_state: detail.rollup.knowledge.basis.state,
            complete: detail.rollup.complete,
            action_required,
            task_states,
            task_stages,
            task_count: detail.tasks.len() as u64,
            updated_at_unix_ms: detail.rollup.updated_at_unix_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceControlPlaneDetail {
    pub summary: ResourceControlPlaneSummary,
    pub rollup: ResourceReviewRollup,
    pub tasks: Vec<ResourceTaskProjection>,
}

impl ResourceControlPlaneDetail {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.summary.validate()?;
        self.rollup.validate()?;
        if self.tasks.len() > RESOURCE_CONTROL_PLANE_MAX_TASKS_PER_RESOURCE {
            return Err(invalid(
                "resource_control_detail.tasks",
                "exceeds the bounded resource task projection count",
            ));
        }
        let mut task_ids = BTreeSet::new();
        for task in &self.tasks {
            task.validate()?;
            if task.owner_id != self.rollup.owner_id
                || task.resource_id != self.rollup.resource_id
                || !task_ids.insert(task.task_id.as_str())
            {
                return Err(invalid(
                    "resource_control_detail.tasks",
                    "contains a foreign or duplicate task",
                ));
            }
        }
        if self.summary != ResourceControlPlaneSummary::from_detail(self) {
            return Err(invalid(
                "resource_control_detail.summary",
                "must be the exact lightweight projection of the detail",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceControlPlaneCursor {
    pub owner_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub projection_revision: u64,
}

impl ResourceControlPlaneCursor {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_control_cursor.owner_id", &self.owner_id)?;
        if self.updated_at_unix_ms == 0 || self.resource_id == 0 || self.projection_revision == 0 {
            return Err(invalid(
                "resource_control_cursor",
                "must contain a positive stable resource projection position",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceControlPlaneListFilter {
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub resource_id: Option<u64>,
    pub complete: Option<bool>,
    pub action_required: Option<bool>,
    pub review_states: Vec<ResourceReviewSlotState>,
    pub review_slots: Vec<ResourceReviewSlotPredicate>,
    pub task_states: Vec<ResourceTaskState>,
    pub task_stages: Vec<ResourceTaskStage>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub page_size: u16,
    pub before: Option<ResourceControlPlaneCursor>,
}

impl ResourceControlPlaneListFilter {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if let Some(cursor) = &self.before {
            cursor.validate()?;
        }
        if self.page_size == 0
            || self.page_size > RESOURCE_CONTROL_PLANE_MAX_PAGE_SIZE
            || self.resource_id == Some(0)
            || !strictly_sorted_unique(&self.review_states)
            || !strictly_sorted_unique_by_key(&self.review_slots, |value| value.slot)
            || !strictly_sorted_unique(&self.task_states)
            || !strictly_sorted_unique(&self.task_stages)
        {
            return Err(invalid(
                "resource_control_filter",
                "facets, page size, or cursor is invalid",
            ));
        }
        for predicate in &self.review_slots {
            predicate.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceReviewSlotPredicate {
    pub slot: ResourceReviewSlotKind,
    pub states: Vec<ResourceReviewSlotState>,
}

impl ResourceReviewSlotPredicate {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        if self.states.is_empty() || !strictly_sorted_unique(&self.states) {
            return Err(invalid(
                "resource_review_slot_predicate.states",
                "must contain a non-empty sorted unique state set",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceControlPlaneListRequest {
    pub owner_id: String,
    pub filter: ResourceControlPlaneListFilter,
}

impl ResourceControlPlaneListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_control_list_request.owner_id", &self.owner_id)?;
        self.filter.validate()?;
        if self
            .filter
            .before
            .as_ref()
            .is_some_and(|cursor| cursor.owner_id != self.owner_id)
        {
            return Err(invalid(
                "resource_control_list_request.before",
                "cursor must belong to the same owner",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceControlPlaneDetailRequest {
    pub owner_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
}

impl ResourceControlPlaneDetailRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_control_detail_request.owner_id", &self.owner_id)?;
        if self.resource_id == 0 {
            return Err(invalid(
                "resource_control_detail_request.resource_id",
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
pub struct ResourceControlPlanePage {
    pub entries: Vec<ResourceControlPlaneSummary>,
    pub next_cursor: Option<ResourceControlPlaneCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceControlPlaneTaskCursor {
    pub owner_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub task_id: String,
}

impl ResourceControlPlaneTaskCursor {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id("resource_control_task_cursor.owner_id", &self.owner_id)?;
        validate_id("resource_control_task_cursor.task_id", &self.task_id)?;
        if self.updated_at_unix_ms == 0 || self.resource_id == 0 {
            return Err(invalid(
                "resource_control_task_cursor",
                "must contain a positive stable task position",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceControlPlaneTaskListRequest {
    pub owner_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number | null"))]
    pub resource_id: Option<u64>,
    pub states: Vec<ResourceTaskState>,
    pub stages: Vec<ResourceTaskStage>,
    pub attention: Vec<ResourceAttentionDisposition>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub page_size: u16,
    pub before: Option<ResourceControlPlaneTaskCursor>,
}

impl ResourceControlPlaneTaskListRequest {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_id(
            "resource_control_task_list_request.owner_id",
            &self.owner_id,
        )?;
        if let Some(cursor) = &self.before {
            cursor.validate()?;
        }
        if self.resource_id == Some(0)
            || self.page_size == 0
            || self.page_size > RESOURCE_CONTROL_PLANE_MAX_PAGE_SIZE
            || !strictly_sorted_unique(&self.states)
            || !strictly_sorted_unique(&self.stages)
            || !strictly_sorted_unique(&self.attention)
            || self
                .before
                .as_ref()
                .is_some_and(|cursor| cursor.owner_id != self.owner_id)
        {
            return Err(invalid(
                "resource_control_task_list_request",
                "owner, facets, page size, or cursor is invalid",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceControlPlaneTaskPage {
    pub entries: Vec<ResourceTaskProjection>,
    pub next_cursor: Option<ResourceControlPlaneTaskCursor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceControlPlaneStage1DirectDraft {
    pub binding: ResourceStage1ReviewQueueBinding,
    pub decision: ResourceStage1OperatorDecision,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceControlPlaneStage1LegacyFactDraft {
    pub entry_id: String,
    pub unit_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub expected_payload_sha256: String,
    pub draft: Option<ResourceIndexReviewFactDraft>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceControlPlaneStage1LegacyBoundaryDraft {
    pub entry_id: String,
    pub unit_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_revision: u64,
    pub expected_payload_sha256: String,
    pub draft: Option<ResourceIndexReviewBoundaryDraft>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub updated_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum ResourceControlPlaneDraftCommand {
    FactsLegacyFact(ResourceControlPlaneStage1LegacyFactDraft),
    FactsLegacyBoundary(ResourceControlPlaneStage1LegacyBoundaryDraft),
    FactsDirect(ResourceControlPlaneStage1DirectDraft),
    Information(ResourceReviewDraftEnvelope),
    Knowledge(ResourceReviewDraftEnvelope),
}

impl ResourceControlPlaneDraftCommand {
    #[must_use]
    pub const fn slot(&self) -> ResourceReviewSlotKind {
        match self {
            Self::FactsLegacyFact(_) | Self::FactsLegacyBoundary(_) | Self::FactsDirect(_) => {
                ResourceReviewSlotKind::Facts
            }
            Self::Information(_) => ResourceReviewSlotKind::Information,
            Self::Knowledge(_) => ResourceReviewSlotKind::Knowledge,
        }
    }

    pub fn validate(&self) -> Result<(), ContractValidationError> {
        match self {
            Self::FactsLegacyFact(value) => {
                validate_stage1_legacy_draft_binding(
                    &value.entry_id,
                    &value.unit_id,
                    value.expected_revision,
                    &value.expected_payload_sha256,
                    value.updated_at_unix_ms,
                )?;
                if let Some(draft) = &value.draft {
                    draft.validate()?;
                    if draft.entry_id != value.entry_id
                        || draft.unit_id != value.unit_id
                        || draft.updated_at_unix_ms != value.updated_at_unix_ms
                    {
                        return Err(invalid(
                            "resource_control_stage1_legacy_fact_draft",
                            "draft must match its exact queue binding",
                        ));
                    }
                }
                Ok(())
            }
            Self::FactsLegacyBoundary(value) => {
                validate_stage1_legacy_draft_binding(
                    &value.entry_id,
                    &value.unit_id,
                    value.expected_revision,
                    &value.expected_payload_sha256,
                    value.updated_at_unix_ms,
                )?;
                if let Some(draft) = &value.draft {
                    draft.validate()?;
                    if draft.entry_id != value.entry_id
                        || draft.unit_id != value.unit_id
                        || draft.updated_at_unix_ms != value.updated_at_unix_ms
                    {
                        return Err(invalid(
                            "resource_control_stage1_legacy_boundary_draft",
                            "draft must match its exact queue binding",
                        ));
                    }
                }
                Ok(())
            }
            Self::FactsDirect(value) => {
                value.binding.validate()?;
                value.decision.validate()?;
                if value.updated_at_unix_ms == 0 {
                    return Err(invalid(
                        "resource_control_stage1_direct_draft.updated_at_unix_ms",
                        "must be positive",
                    ));
                }
                Ok(())
            }
            Self::Information(value) => {
                value.validate()?;
                if !matches!(
                    value.payload,
                    ResourceReviewDraftPayload::Stage2Information(_)
                ) {
                    return Err(invalid(
                        "resource_control_draft.information",
                        "must contain only a Stage2 information draft",
                    ));
                }
                Ok(())
            }
            Self::Knowledge(value) => {
                value.validate()?;
                if !matches!(value.payload, ResourceReviewDraftPayload::Stage3Corpus(_)) {
                    return Err(invalid(
                        "resource_control_draft.knowledge",
                        "must contain only a Stage3 knowledge draft",
                    ));
                }
                Ok(())
            }
        }
    }
}

fn validate_stage1_legacy_draft_binding(
    entry_id: &str,
    unit_id: &str,
    expected_revision: u64,
    expected_payload_sha256: &str,
    updated_at_unix_ms: u64,
) -> Result<(), ContractValidationError> {
    validate_id("resource_control_stage1_legacy_draft.entry_id", entry_id)?;
    validate_id("resource_control_stage1_legacy_draft.unit_id", unit_id)?;
    validate_sha256(
        "resource_control_stage1_legacy_draft.expected_payload_sha256",
        expected_payload_sha256,
    )?;
    if expected_revision == 0 || updated_at_unix_ms == 0 {
        return Err(invalid(
            "resource_control_stage1_legacy_draft",
            "requires a positive queue revision and timestamp",
        ));
    }
    Ok(())
}

fn validate_id(field: &'static str, value: &str) -> Result<(), ContractValidationError> {
    if value.trim().is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        return Err(invalid(field, "must be bounded non-control text"));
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

fn strictly_sorted_unique<T: Ord>(values: &[T]) -> bool {
    values.windows(2).all(|window| window[0] < window[1])
}

fn strictly_sorted_unique_by_key<T, K: Ord + Copy>(values: &[T], key: impl Fn(&T) -> K) -> bool {
    values
        .windows(2)
        .all(|window| key(&window[0]) < key(&window[1]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn current_fence() -> ResourceSourceFenceProjection {
        ResourceSourceFenceProjection {
            observed_sha256: Some("a".repeat(64)),
            current_sha256: Some("a".repeat(64)),
            verification: ResourceSourceFenceVerification::Current,
        }
    }

    fn publication() -> ResourceReviewPublicationEvidence {
        ResourceReviewPublicationEvidence {
            receipt_id: "receipt-1".to_owned(),
            publication_revision: 1,
            source_fence_sha256: "a".repeat(64),
            content_sha256: "b".repeat(64),
            verified_at_unix_ms: 10,
        }
    }

    fn required_basis(state: ResourceReviewSlotState) -> ResourceReviewSlotBasis {
        ResourceReviewSlotBasis {
            requirement: ResourceReviewSlotRequirement::Required,
            state,
            attention: match state {
                ResourceReviewSlotState::Missing | ResourceReviewSlotState::Review => {
                    ResourceAttentionDisposition::UserAction
                }
                ResourceReviewSlotState::Returned
                | ResourceReviewSlotState::Rejected
                | ResourceReviewSlotState::Stale
                | ResourceReviewSlotState::IntegrityBlocked
                | ResourceReviewSlotState::Failed
                | ResourceReviewSlotState::Cancelled => ResourceAttentionDisposition::Terminal,
                ResourceReviewSlotState::Waiting => ResourceAttentionDisposition::AutomaticRetry,
                _ => ResourceAttentionDisposition::None,
            },
            generation: Some(1),
            source_fence: current_fence(),
            publication: (state == ResourceReviewSlotState::Published).then(publication),
            updated_at_unix_ms: 10,
        }
    }

    fn not_applicable_basis() -> ResourceReviewSlotBasis {
        let evidence = ResourceReviewNotApplicableEvidence {
            reason_code: "nontext_source".to_owned(),
            declared_by: "host-preflight".to_owned(),
            source_fence: current_fence(),
            declared_at_unix_ms: 10,
        };
        ResourceReviewSlotBasis {
            requirement: ResourceReviewSlotRequirement::NotApplicable(evidence.clone()),
            state: ResourceReviewSlotState::NotApplicable,
            attention: ResourceAttentionDisposition::None,
            generation: None,
            source_fence: evidence.source_fence,
            publication: None,
            updated_at_unix_ms: 10,
        }
    }

    fn rollup(
        facts: ResourceReviewSlotState,
        information: ResourceReviewSlotState,
        knowledge: ResourceReviewSlotState,
        knowledge_not_applicable: bool,
    ) -> ResourceReviewRollup {
        let mut value = ResourceReviewRollup {
            owner_id: "owner-1".to_owned(),
            resource_id: 1,
            projection_revision: 1,
            facts: ResourceFactsReviewSlot {
                basis: required_basis(facts),
                required_unit_count: 1,
                pending_unit_count: u64::from(facts == ResourceReviewSlotState::Review),
                publishing_unit_count: u64::from(facts == ResourceReviewSlotState::Publishing),
                verified_receipt_count: u64::from(facts == ResourceReviewSlotState::Published),
            },
            information: ResourceInformationReviewSlot {
                basis: required_basis(information),
                roster_sha256: Some("c".repeat(64)),
                roster_item_count: 1,
                non_published_item_count: u64::from(
                    information != ResourceReviewSlotState::Published,
                ),
                published_item_count: u64::from(information == ResourceReviewSlotState::Published),
                missing_item_count: 0,
            },
            knowledge: ResourceKnowledgeReviewSlot {
                basis: if knowledge_not_applicable {
                    not_applicable_basis()
                } else {
                    required_basis(knowledge)
                },
                corpus_id: (knowledge == ResourceReviewSlotState::Published)
                    .then(|| "test-corpus-1".to_owned()),
                corpus_version: (knowledge == ResourceReviewSlotState::Published).then_some(1),
                candidate_manifest_sha256: (knowledge == ResourceReviewSlotState::Published)
                    .then(|| "d".repeat(64)),
                test_only: knowledge == ResourceReviewSlotState::Published,
            },
            complete: false,
            updated_at_unix_ms: 10,
        };
        value.complete = value.computed_complete();
        value
    }

    #[test]
    fn three_slot_completion_truth_table_is_fail_closed() {
        let states = [
            ResourceReviewSlotState::Missing,
            ResourceReviewSlotState::Queued,
            ResourceReviewSlotState::Running,
            ResourceReviewSlotState::Waiting,
            ResourceReviewSlotState::Review,
            ResourceReviewSlotState::Publishing,
            ResourceReviewSlotState::Published,
            ResourceReviewSlotState::Returned,
            ResourceReviewSlotState::Rejected,
            ResourceReviewSlotState::Stale,
            ResourceReviewSlotState::IntegrityBlocked,
            ResourceReviewSlotState::Failed,
            ResourceReviewSlotState::Cancelled,
        ];
        for facts in states {
            for information in states {
                for knowledge in states {
                    let value = rollup(facts, information, knowledge, false);
                    value
                        .validate()
                        .expect("truth-table rollup remains structurally valid");
                    assert_eq!(
                        value.computed_complete(),
                        facts == ResourceReviewSlotState::Published
                            && information == ResourceReviewSlotState::Published
                            && knowledge == ResourceReviewSlotState::Published
                    );
                }
            }
        }
        let value = rollup(
            ResourceReviewSlotState::Published,
            ResourceReviewSlotState::Published,
            ResourceReviewSlotState::NotApplicable,
            true,
        );
        assert!(value.computed_complete());
        value
            .validate()
            .expect("explicit current-source N/A is complete");

        let mut all_not_applicable = value;
        all_not_applicable.facts = ResourceFactsReviewSlot {
            basis: not_applicable_basis(),
            required_unit_count: 0,
            pending_unit_count: 0,
            publishing_unit_count: 0,
            verified_receipt_count: 0,
        };
        all_not_applicable.information = ResourceInformationReviewSlot {
            basis: not_applicable_basis(),
            roster_sha256: None,
            roster_item_count: 0,
            non_published_item_count: 0,
            published_item_count: 0,
            missing_item_count: 0,
        };
        all_not_applicable.complete = all_not_applicable.computed_complete();
        assert!(all_not_applicable.complete);
        all_not_applicable
            .validate()
            .expect("each slot supports explicit current-source N/A");
    }

    #[test]
    fn published_requires_current_source_and_a_formal_receipt() {
        let mut basis = required_basis(ResourceReviewSlotState::Published);
        basis.publication = None;
        assert!(basis.validate().is_err());
        basis.publication = Some(publication());
        basis.source_fence.current_sha256 = Some("f".repeat(64));
        basis.source_fence.verification = ResourceSourceFenceVerification::Stale;
        assert!(basis.validate().is_err());
    }

    #[test]
    fn automatic_incomplete_work_does_not_require_user_action() {
        let rollup = rollup(
            ResourceReviewSlotState::Queued,
            ResourceReviewSlotState::Running,
            ResourceReviewSlotState::Publishing,
            false,
        );
        let mut detail = ResourceControlPlaneDetail {
            summary: ResourceControlPlaneSummary {
                owner_id: "owner-1".to_owned(),
                resource_id: 1,
                projection_revision: 1,
                facts_state: ResourceReviewSlotState::Queued,
                information_state: ResourceReviewSlotState::Running,
                knowledge_state: ResourceReviewSlotState::Publishing,
                complete: false,
                action_required: false,
                task_states: Vec::new(),
                task_stages: Vec::new(),
                task_count: 0,
                updated_at_unix_ms: 10,
            },
            rollup,
            tasks: Vec::new(),
        };
        detail.summary = ResourceControlPlaneSummary::from_detail(&detail);
        detail.validate().expect("automatic work is a valid detail");
        assert!(!detail.summary.complete);
        assert!(!detail.summary.action_required);

        let mut waiting = stage2_task("task-waiting", "item-waiting");
        waiting.state = ResourceTaskState::Waiting;
        waiting.attention = ResourceAttentionDisposition::AutomaticRetry;
        detail.tasks.push(waiting);
        detail.summary = ResourceControlPlaneSummary::from_detail(&detail);
        detail
            .validate()
            .expect("automatic retry waiting is not human attention");
        assert!(!detail.summary.action_required);

        detail.tasks[0].attention = ResourceAttentionDisposition::UserAction;
        detail.summary = ResourceControlPlaneSummary::from_detail(&detail);
        detail
            .validate()
            .expect("manual waiting remains representable");
        assert!(detail.summary.action_required);
    }

    fn stage2_task(task_id: &str, item_id: &str) -> ResourceTaskProjection {
        ResourceTaskProjection {
            task_id: task_id.to_owned(),
            owner_id: "owner-1".to_owned(),
            resource_id: 1,
            stage: ResourceTaskStage::Stage2,
            subject: ResourceTaskSubject::Item {
                item_id: item_id.to_owned(),
            },
            source_kind: "stage2_session".to_owned(),
            source_id: format!("session-{item_id}"),
            source_revision: 1,
            generation: 1,
            state: ResourceTaskState::Running,
            attention: ResourceAttentionDisposition::None,
            progress: ResourceTaskProgress {
                completed_units: 0,
                total_units: 1,
                basis_points: 100,
            },
            dependency: ResourceTaskDependency::CurrentStage1 {
                state: ResourceTaskDependencyState::Current,
                record_id: Some(format!("record-{item_id}")),
                publication_revision: Some(1),
                source_fence_sha256: Some("a".repeat(64)),
            },
            source_fence: current_fence(),
            review_id: None,
            error_code: None,
            updated_at_unix_ms: 10,
        }
    }

    #[test]
    fn task_subjects_keep_multi_item_identity_and_stale_split_history() {
        let mut detail = ResourceControlPlaneDetail {
            summary: ResourceControlPlaneSummary {
                owner_id: "owner-1".to_owned(),
                resource_id: 1,
                projection_revision: 1,
                facts_state: ResourceReviewSlotState::Published,
                information_state: ResourceReviewSlotState::Published,
                knowledge_state: ResourceReviewSlotState::NotApplicable,
                complete: true,
                action_required: false,
                task_states: Vec::new(),
                task_stages: Vec::new(),
                task_count: 0,
                updated_at_unix_ms: 10,
            },
            rollup: rollup(
                ResourceReviewSlotState::Published,
                ResourceReviewSlotState::Published,
                ResourceReviewSlotState::NotApplicable,
                true,
            ),
            tasks: vec![
                stage2_task("task-a", "item-a"),
                stage2_task("task-b", "item-b"),
            ],
        };
        detail.summary = ResourceControlPlaneSummary::from_detail(&detail);
        detail.validate().expect("two distinct item tasks");

        detail.tasks[1].task_id = "task-a".to_owned();
        detail.summary = ResourceControlPlaneSummary::from_detail(&detail);
        assert!(detail.validate().is_err());

        let mut stale = stage2_task("task-old", "item-before-split");
        stale.state = ResourceTaskState::Stale;
        stale.attention = ResourceAttentionDisposition::Terminal;
        stale.progress.basis_points = 10_000;
        let ResourceTaskDependency::CurrentStage1 { state, .. } = &mut stale.dependency else {
            unreachable!();
        };
        *state = ResourceTaskDependencyState::Stale;
        stale
            .validate()
            .expect("old split item remains a typed stale task");

        let mut package_parent = stage2_task("task-resource", "item-a");
        package_parent.subject = ResourceTaskSubject::Resource;
        package_parent
            .validate()
            .expect("a Stage2 package parent is resource-scoped");

        package_parent.subject = ResourceTaskSubject::File {
            entry_id: "file-a".to_owned(),
        };
        assert!(package_parent.validate().is_err());
    }

    #[test]
    fn slot_specific_filters_are_bounded_and_owner_fenced() {
        let filter = ResourceControlPlaneListFilter {
            resource_id: None,
            complete: None,
            action_required: None,
            review_states: Vec::new(),
            review_slots: vec![
                ResourceReviewSlotPredicate {
                    slot: ResourceReviewSlotKind::Information,
                    states: vec![ResourceReviewSlotState::Review],
                },
                ResourceReviewSlotPredicate {
                    slot: ResourceReviewSlotKind::Knowledge,
                    states: vec![ResourceReviewSlotState::Stale],
                },
            ],
            task_states: Vec::new(),
            task_stages: Vec::new(),
            page_size: 20,
            before: Some(ResourceControlPlaneCursor {
                owner_id: "owner-1".to_owned(),
                updated_at_unix_ms: 10,
                resource_id: 1,
                projection_revision: 1,
            }),
        };
        ResourceControlPlaneListRequest {
            owner_id: "owner-1".to_owned(),
            filter: filter.clone(),
        }
        .validate()
        .expect("typed slot predicates");
        let mut duplicate = filter;
        duplicate.review_slots[1].slot = ResourceReviewSlotKind::Information;
        assert!(duplicate.validate().is_err());
    }
}
