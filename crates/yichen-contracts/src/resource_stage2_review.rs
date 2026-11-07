use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::resource_index_publication::validate_resource_index_source_locators;
use crate::resource_stage1_pending::{invalid, validate_json, validate_sha256};
use crate::validation::validate_identifier;
use crate::{
    ContractValidationError, RESOURCE_STAGE2_MAX_FIELDS, RESOURCE_STAGE2_MAX_VALUES_PER_FIELD,
    ResourceIndexPipelineFieldContract, ResourceIndexSourceLocator, ResourceStage2CandidateStatus,
    ResourceStage2Stage1SourceRef, ResourceStage2VerificationStatus,
};

pub const RESOURCE_STAGE2_INFORMATION_REVIEW_SCHEMA_ID: &str =
    "yichen.resource.index.stage2.information-review";
pub const RESOURCE_STAGE2_INFORMATION_REVIEW_SCHEMA_VERSION: u16 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage2InformationReviewState {
    Pending,
    Publishing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage2ReviewDecisionKind {
    AcceptCandidate,
    Replace,
    AcceptUnknown,
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2InformationReviewField {
    pub field_id: String,
    pub field_contract: ResourceIndexPipelineFieldContract,
    pub candidate_status: ResourceStage2CandidateStatus,
    #[cfg_attr(feature = "typescript", ts(type = "unknown[]"))]
    pub candidate_values: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidate_source_refs: Vec<String>,
    pub verification_status: ResourceStage2VerificationStatus,
    pub verification_note: String,
}

/// Read projection for the Information tab. Dynamic controls are rendered from
/// `output_manifest_sha256` plus each frozen field contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2InformationReviewPending {
    pub pending_id: String,
    pub session_id: String,
    pub state: ResourceStage2InformationReviewState,
    pub source: ResourceStage2Stage1SourceRef,
    pub classification_id: String,
    pub classification_explanation: String,
    pub output_manifest_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pending_revision: u64,
    pub fields: Vec<ResourceStage2InformationReviewField>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2InformationReviewFieldDecision {
    pub field_id: String,
    pub decision: ResourceStage2ReviewDecisionKind,
    #[cfg_attr(feature = "typescript", ts(type = "unknown[]"))]
    pub replacement_values: Vec<Value>,
    /// Evidence explicitly retained for a human replacement. Candidate
    /// evidence is never inherited implicitly because it described a
    /// different value.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replacement_source_refs: Vec<String>,
    pub reason: String,
}

/// Human draft is revisioned on the Pending row and is not itself published.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2InformationReviewDraft {
    pub pending_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_pending_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub draft_revision: u64,
    pub classification_id: String,
    pub classification_explanation: String,
    pub field_decisions: Vec<ResourceStage2InformationReviewFieldDecision>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage2AcceptedFieldStatus {
    Accepted,
    Unknown,
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2AcceptedField {
    pub field_id: String,
    pub field_contract: ResourceIndexPipelineFieldContract,
    pub status: ResourceStage2AcceptedFieldStatus,
    #[cfg_attr(feature = "typescript", ts(type = "unknown[]"))]
    pub values: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_refs: Vec<String>,
    pub candidate_writer_run_id: Option<String>,
    pub verification_writer_run_id: Option<String>,
    pub human_modified: bool,
    pub decision_reason: String,
}

/// Immutable accepted payload prepared before the publication state moves to
/// `Publishing`. It freezes values, field definitions and provenance together.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2AcceptedReviewRecord {
    pub pending_id: String,
    pub session_id: String,
    pub source: ResourceStage2Stage1SourceRef,
    pub classification_id: String,
    pub classification_explanation: String,
    pub output_manifest_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub accepted_revision: u64,
    pub fields: Vec<ResourceStage2AcceptedField>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub accepted_at_unix_ms: u64,
}

/// Immutable publication claim persisted before any formal write starts.
/// It binds the accepted payload to one resource item and one exact published
/// record. The data and index digests are computed by the publication builder,
/// not supplied later by the receipt caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2PublicationClaim {
    pub owner_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub resource_id: u64,
    pub item_id: String,
    pub session_id: String,
    pub pending_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub pending_revision: u64,
    pub source: ResourceStage2Stage1SourceRef,
    pub output_manifest_sha256: String,
    pub record_id: String,
    pub stage_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publication_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub data_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub index_revision: u64,
    pub accepted_payload_sha256: String,
    pub canonical_content_sha256: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_source_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "unknown"))]
    pub identity: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_locators: Vec<ResourceIndexSourceLocator>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_catalog_generation: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_resource_revision: u64,
    pub idempotency_key: String,
    pub data_digest: String,
    pub index_digest: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2InformationPublishing {
    pub publication_id: String,
    pub claim: ResourceStage2PublicationClaim,
    pub accepted: ResourceStage2AcceptedReviewRecord,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub started_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2InformationPublicationReceipt {
    pub pending_id: String,
    pub publication_id: String,
    pub record_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub publication_revision: u64,
    pub data_digest: String,
    pub index_digest: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub ycr_document_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub catalog_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_at_unix_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum ResourceStage2ReviewClosureKind {
    /// Closes the current review and requires storage to atomically freeze its
    /// ReadyForReview session and create a clean next generation.
    Returned,
    /// Closes the current review without creating another generation.
    Rejected,
}

/// Immutable receipt that closes one review unit without publication.
/// `Returned` is not a terminal-only close: it must use the dedicated atomic
/// return operation that creates the next generation. `Rejected` creates none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[cfg_attr(not(feature = "typescript"), serde(deny_unknown_fields))]
pub struct ResourceStage2ReviewClosureReceipt {
    pub pending_id: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expected_pending_revision: u64,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub closure_revision: u64,
    pub kind: ResourceStage2ReviewClosureKind,
    pub reason: String,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub closed_at_unix_ms: u64,
}

impl ResourceStage2InformationReviewPending {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage2_review.pending_id", &self.pending_id)?;
        validate_identifier("resource_stage2_review.session_id", &self.session_id)?;
        validate_identifier(
            "resource_stage2_review.classification_id",
            &self.classification_id,
        )?;
        validate_sha256(
            "resource_stage2_review.output_manifest_sha256",
            &self.output_manifest_sha256,
        )?;
        self.source.validate()?;
        if self.pending_revision == 0
            || self.classification_explanation.trim().is_empty()
            || self.fields.len() > RESOURCE_STAGE2_MAX_FIELDS
        {
            return Err(invalid(
                "resource_stage2_review.pending",
                "contains invalid revision, classification explanation, or field count",
            ));
        }
        let mut ids = BTreeSet::new();
        for field in &self.fields {
            field.field_contract.validate()?;
            if field.field_id != field.field_contract.field_id
                || !ids.insert(field.field_id.as_str())
            {
                return Err(invalid(
                    "resource_stage2_review.fields",
                    "must use unique IDs matching frozen contracts",
                ));
            }
            validate_values(
                "resource_stage2_review.candidate_values",
                &field.candidate_values,
            )?;
        }
        Ok(())
    }
}

impl ResourceStage2InformationReviewDraft {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage2_review_draft.pending_id", &self.pending_id)?;
        validate_identifier(
            "resource_stage2_review_draft.classification_id",
            &self.classification_id,
        )?;
        if self.expected_pending_revision == 0
            || self.draft_revision == 0
            || self.classification_explanation.trim().is_empty()
        {
            return Err(invalid(
                "resource_stage2_review_draft",
                "contains invalid revisions or classification explanation",
            ));
        }
        let mut ids = BTreeSet::new();
        for decision in &self.field_decisions {
            validate_identifier("resource_stage2_review_draft.field_id", &decision.field_id)?;
            if !ids.insert(decision.field_id.as_str()) {
                return Err(invalid(
                    "resource_stage2_review_draft.field_decisions",
                    "must use unique field IDs",
                ));
            }
            validate_values(
                "resource_stage2_review_draft.replacement_values",
                &decision.replacement_values,
            )?;
            if decision.replacement_source_refs.len() > 64
                || decision.replacement_source_refs.iter().any(|reference| {
                    reference.trim().is_empty()
                        || reference.len() > 512
                        || reference.chars().any(char::is_whitespace)
                })
                || decision
                    .replacement_source_refs
                    .windows(2)
                    .any(|pair| pair[0] >= pair[1])
            {
                return Err(invalid(
                    "resource_stage2_review_draft.replacement_source_refs",
                    "must be bounded, sorted, unique source references",
                ));
            }
            if matches!(decision.decision, ResourceStage2ReviewDecisionKind::Replace)
                && decision.replacement_values.is_empty()
            {
                return Err(invalid(
                    "resource_stage2_review_draft.replacement_values",
                    "is required for replacement",
                ));
            }
            if !matches!(decision.decision, ResourceStage2ReviewDecisionKind::Replace)
                && (!decision.replacement_values.is_empty()
                    || !decision.replacement_source_refs.is_empty())
            {
                return Err(invalid(
                    "resource_stage2_review_draft.replacement",
                    "is only valid for a replacement decision",
                ));
            }
        }
        Ok(())
    }
}

impl ResourceStage2AcceptedReviewRecord {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage2_accepted.pending_id", &self.pending_id)?;
        validate_identifier("resource_stage2_accepted.session_id", &self.session_id)?;
        validate_identifier(
            "resource_stage2_accepted.classification_id",
            &self.classification_id,
        )?;
        validate_sha256(
            "resource_stage2_accepted.output_manifest_sha256",
            &self.output_manifest_sha256,
        )?;
        self.source.validate()?;
        if self.accepted_revision == 0
            || self.accepted_at_unix_ms == 0
            || self.classification_explanation.trim().is_empty()
            || self.fields.len() > RESOURCE_STAGE2_MAX_FIELDS
        {
            return Err(invalid(
                "resource_stage2_accepted",
                "contains invalid revision, timestamp, explanation, or field count",
            ));
        }
        let mut ids = BTreeSet::new();
        for field in &self.fields {
            field.field_contract.validate()?;
            if field.field_id != field.field_contract.field_id
                || !ids.insert(field.field_id.as_str())
            {
                return Err(invalid(
                    "resource_stage2_accepted.fields",
                    "must use unique IDs matching frozen contracts",
                ));
            }
            validate_values("resource_stage2_accepted.values", &field.values)?;
            if field.status == ResourceStage2AcceptedFieldStatus::Accepted
                && field.values.is_empty()
            {
                return Err(invalid(
                    "resource_stage2_accepted.values",
                    "accepted fields must contain values",
                ));
            }
            if field.status != ResourceStage2AcceptedFieldStatus::Accepted
                && !field.values.is_empty()
            {
                return Err(invalid(
                    "resource_stage2_accepted.values",
                    "unknown or not-applicable fields must not contain values",
                ));
            }
            if field.source_refs.len() > 64
                || field.source_refs.iter().any(|reference| {
                    reference.trim().is_empty()
                        || reference.len() > 512
                        || reference.chars().any(char::is_whitespace)
                })
                || field.source_refs.windows(2).any(|pair| pair[0] >= pair[1])
            {
                return Err(invalid(
                    "resource_stage2_accepted.source_refs",
                    "must be bounded, sorted, unique source references",
                ));
            }
            if field.status == ResourceStage2AcceptedFieldStatus::Accepted
                && field.field_contract.evidence_requirement
                    == crate::ResourceIndexPipelineEvidenceRequirement::Required
                && field.source_refs.is_empty()
            {
                return Err(invalid(
                    "resource_stage2_accepted.source_refs",
                    "required evidence must be retained by the accepted value",
                ));
            }
            if field.human_modified
                && (field.candidate_writer_run_id.is_some()
                    || field.verification_writer_run_id.is_some())
            {
                return Err(invalid(
                    "resource_stage2_accepted.provenance",
                    "human decisions cannot be attributed to machine writers",
                ));
            }
        }
        Ok(())
    }
}

pub fn resource_stage2_accepted_payload_sha256(
    accepted: &ResourceStage2AcceptedReviewRecord,
) -> Result<String, ContractValidationError> {
    let bytes = serde_json::to_vec(accepted).map_err(|_| {
        invalid(
            "resource_stage2_accepted.digest",
            "cannot encode accepted payload",
        )
    })?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

impl ResourceStage2PublicationClaim {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage2_publication_claim.owner_id", &self.owner_id)?;
        validate_identifier("resource_stage2_publication_claim.item_id", &self.item_id)?;
        validate_identifier(
            "resource_stage2_publication_claim.session_id",
            &self.session_id,
        )?;
        validate_identifier(
            "resource_stage2_publication_claim.pending_id",
            &self.pending_id,
        )?;
        validate_identifier(
            "resource_stage2_publication_claim.record_id",
            &self.record_id,
        )?;
        validate_identifier("resource_stage2_publication_claim.stage_id", &self.stage_id)?;
        validate_identifier(
            "resource_stage2_publication_claim.idempotency_key",
            &self.idempotency_key,
        )?;
        validate_sha256(
            "resource_stage2_publication_claim.output_manifest_sha256",
            &self.output_manifest_sha256,
        )?;
        validate_sha256(
            "resource_stage2_publication_claim.accepted_payload_sha256",
            &self.accepted_payload_sha256,
        )?;
        validate_sha256(
            "resource_stage2_publication_claim.canonical_content_sha256",
            &self.canonical_content_sha256,
        )?;
        validate_sha256(
            "resource_stage2_publication_claim.data_digest",
            &self.data_digest,
        )?;
        validate_sha256(
            "resource_stage2_publication_claim.index_digest",
            &self.index_digest,
        )?;
        self.source.validate()?;
        validate_json("resource_stage2_publication_claim.identity", &self.identity)?;
        validate_resource_index_source_locators(&self.source_locators)?;
        if self.resource_id == 0
            || self.pending_revision == 0
            || self.publication_revision == 0
            || self.data_revision == 0
            || self.index_revision == 0
            || self.data_revision != self.index_revision
            || self.expected_source_revision == 0
            || self.expected_catalog_generation == 0
            || self.expected_resource_revision == 0
        {
            return Err(invalid(
                "resource_stage2_publication_claim",
                "contains invalid resource or revision",
            ));
        }
        Ok(())
    }
}

impl ResourceStage2InformationPublishing {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_stage2_publishing.publication_id",
            &self.publication_id,
        )?;
        self.claim.validate()?;
        self.accepted.validate()?;
        if self.started_at_unix_ms == 0
            || self.claim.pending_id != self.accepted.pending_id
            || self.claim.session_id != self.accepted.session_id
            || self.claim.source != self.accepted.source
            || self.claim.output_manifest_sha256 != self.accepted.output_manifest_sha256
            || self.claim.accepted_payload_sha256
                != resource_stage2_accepted_payload_sha256(&self.accepted)?
            || self.claim.canonical_content_sha256
                != crate::resource_stage2_accepted_canonical_content_sha256(&self.accepted)?
        {
            return Err(invalid(
                "resource_stage2_publishing",
                "claim does not bind the immutable accepted payload",
            ));
        }
        Ok(())
    }
}

impl ResourceStage2InformationPublicationReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier("resource_stage2_receipt.pending_id", &self.pending_id)?;
        validate_identifier(
            "resource_stage2_receipt.publication_id",
            &self.publication_id,
        )?;
        validate_identifier("resource_stage2_receipt.record_id", &self.record_id)?;
        validate_sha256("resource_stage2_receipt.data_digest", &self.data_digest)?;
        validate_sha256("resource_stage2_receipt.index_digest", &self.index_digest)?;
        if self.publication_revision == 0
            || self.ycr_document_revision == 0
            || self.catalog_revision == 0
            || self.completed_at_unix_ms == 0
        {
            return Err(invalid(
                "resource_stage2_receipt",
                "contains invalid revisions or timestamp",
            ));
        }
        Ok(())
    }
}

impl ResourceStage2ReviewClosureReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        validate_identifier(
            "resource_stage2_review_closure.pending_id",
            &self.pending_id,
        )?;
        if self.expected_pending_revision == 0
            || self.closure_revision == 0
            || self.reason.trim().is_empty()
            || self.closed_at_unix_ms == 0
        {
            return Err(invalid(
                "resource_stage2_review_closure",
                "requires revisions, reason, and timestamp",
            ));
        }
        Ok(())
    }
}

fn validate_values(field: &'static str, values: &[Value]) -> Result<(), ContractValidationError> {
    if values.len() > RESOURCE_STAGE2_MAX_VALUES_PER_FIELD {
        return Err(invalid(field, "contains too many values"));
    }
    for value in values {
        validate_json(field, value)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_requires_values() {
        let draft = ResourceStage2InformationReviewDraft {
            pending_id: "pending-1".to_owned(),
            expected_pending_revision: 1,
            draft_revision: 1,
            classification_id: "article".to_owned(),
            classification_explanation: "Article resources".to_owned(),
            field_decisions: vec![ResourceStage2InformationReviewFieldDecision {
                field_id: "summary".to_owned(),
                decision: ResourceStage2ReviewDecisionKind::Replace,
                replacement_values: Vec::new(),
                replacement_source_refs: Vec::new(),
                reason: "Correction".to_owned(),
            }],
        };
        assert_eq!(
            draft
                .validate()
                .expect_err("empty replacement must fail")
                .field(),
            "resource_stage2_review_draft.replacement_values"
        );
    }

    #[test]
    fn receipt_uses_ordinary_record_id() {
        let receipt = ResourceStage2InformationPublicationReceipt {
            pending_id: "1".to_owned(),
            publication_id: "2".to_owned(),
            record_id: "3".to_owned(),
            publication_revision: 1,
            data_digest: "a".repeat(64),
            index_digest: "b".repeat(64),
            ycr_document_revision: 1,
            catalog_revision: 1,
            completed_at_unix_ms: 1,
        };
        assert!(receipt.validate().is_ok());
    }

    #[test]
    fn accepted_payload_digest_binds_pending_and_source_identity() {
        let mut accepted = ResourceStage2AcceptedReviewRecord {
            pending_id: "1".to_owned(),
            session_id: "2".to_owned(),
            source: ResourceStage2Stage1SourceRef {
                record_id: "3".to_owned(),
                publication_revision: 1,
                data_revision: 1,
                index_revision: 1,
                stage_id: "resource.index.stage1".to_owned(),
                schema_manifest_sha256: "a".repeat(64),
            },
            classification_id: "article".to_owned(),
            classification_explanation: "Article".to_owned(),
            output_manifest_sha256: "b".repeat(64),
            accepted_revision: 1,
            fields: Vec::new(),
            accepted_at_unix_ms: 1,
        };
        let first = resource_stage2_accepted_payload_sha256(&accepted).expect("digest");
        accepted.pending_id = "4".to_owned();
        let second = resource_stage2_accepted_payload_sha256(&accepted).expect("digest");
        assert_ne!(first, second);
    }

    #[test]
    fn accepted_required_evidence_cannot_be_dropped_by_review() {
        let accepted = ResourceStage2AcceptedReviewRecord {
            pending_id: "1".to_owned(),
            session_id: "2".to_owned(),
            source: ResourceStage2Stage1SourceRef {
                record_id: "3".to_owned(),
                publication_revision: 1,
                data_revision: 1,
                index_revision: 1,
                stage_id: "resource.index.stage1".to_owned(),
                schema_manifest_sha256: "a".repeat(64),
            },
            classification_id: "article".to_owned(),
            classification_explanation: "Article".to_owned(),
            output_manifest_sha256: "b".repeat(64),
            accepted_revision: 1,
            fields: vec![ResourceStage2AcceptedField {
                field_id: "summary".to_owned(),
                field_contract: crate::ResourceIndexPipelineFieldContract {
                    field_id: "summary".to_owned(),
                    display_name: "Summary".to_owned(),
                    explanation: "Summary text".to_owned(),
                    filling_requirement: "Provide one summary".to_owned(),
                    value_type: crate::ResourceIndexPipelineFieldValueType::Text,
                    cardinality: crate::ResourceIndexPipelineFieldCardinality::Single,
                    minimum_values: 1,
                    maximum_values: 1,
                    json_object_contract: None,
                    scope: crate::ResourceIndexPipelineFieldScope::ResourceItem,
                    producer: crate::ResourceIndexPipelineFieldProducer::Llm,
                    unknown_policy: crate::ResourceIndexPipelineUnknownPolicy::Forbidden,
                    evidence_requirement: crate::ResourceIndexPipelineEvidenceRequirement::Required,
                    index_projection: crate::ResourceIndexPipelineFieldIndexProjection::Searchable,
                    quality_rules: Vec::new(),
                    activation_profiles: Vec::new(),
                },
                status: ResourceStage2AcceptedFieldStatus::Accepted,
                values: vec![Value::String("summary".to_owned())],
                source_refs: Vec::new(),
                candidate_writer_run_id: None,
                verification_writer_run_id: None,
                human_modified: true,
                decision_reason: "reviewed".to_owned(),
            }],
            accepted_at_unix_ms: 1,
        };
        assert_eq!(
            accepted
                .validate()
                .expect_err("required evidence must survive review")
                .field(),
            "resource_stage2_accepted.source_refs"
        );
    }
}
