use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde_json::Value;
use yichen_contracts::{
    RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES, RESOURCE_INDEX_ARTIFACT_MAX_COUNT,
    RESOURCE_REVIEW_MAX_CLAIM_LEASE_MS, ResourceIndexArtifactKind, ResourceIndexArtifactOrigin,
    ResourceIndexClassificationDefinition, ResourceIndexPipelineEvidenceRequirement,
    ResourceIndexPipelineUnknownPolicy, ResourceReviewClaimCommand, ResourceReviewClosureCommand,
    ResourceReviewClosureKind, ResourceReviewDraftEnvelope, ResourceReviewDraftPayload,
    ResourceReviewHeader, ResourceReviewPayloadKind, ResourceReviewPublicationClaim,
    ResourceReviewPublicationReceipt, ResourceReviewStage, ResourceReviewState,
    ResourceStage1PendingResourceTargetKind, ResourceStage2AcceptedField,
    ResourceStage2AcceptedFieldStatus, ResourceStage2AcceptedReviewRecord,
    ResourceStage2CandidateStatus, ResourceStage2InformationPublicationReceipt,
    ResourceStage2InformationPublishing, ResourceStage2InformationReviewDraft,
    ResourceStage2InformationReviewField, ResourceStage2InformationReviewFieldDecision,
    ResourceStage2InformationReviewPending, ResourceStage2InformationReviewState,
    ResourceStage2PendingField, ResourceStage2PipelineCatalogAggregate,
    ResourceStage2PipelineVersion, ResourceStage2ReviewClosureKind,
    ResourceStage2ReviewClosureReceipt, ResourceStage2ReviewDecisionKind, ResourceStage2Session,
    ResourceStage2SessionState, ResourceStage2Stage1SourceRef,
    resource_stage2_review_source_url_is_valid,
};

use crate::ResourceIndexArtifactCandidate;
use crate::resource_review::{
    NewResourceReviewUnit, ResourceReviewError, ResourceReviewErrorKind,
    begin_publication_in_transaction, claim_resource_review_in_transaction,
    close_resource_review_in_transaction, enqueue_resource_review_in_transaction,
    finish_publication_in_transaction, load_resource_review_header_by_payload_in_transaction,
    mark_resource_review_stale_in_transaction, resource_review_payload_sha256,
    save_resource_review_draft_in_transaction, stage2_common_review_source_fence,
};
use crate::stage2_storage::{Stage2ExecutionAuthority, parse_full_session};
use crate::storage::{PostgresResourceIdentityStore, lock_pending_review_owner_in_transaction};

const ASSERT_LIVE_STAGE2_EXECUTION_AUTHORITY_SQL: &str = "SELECT 1
     FROM yichen_resource.resource_stage2_sessions
     WHERE session_id = $1 AND owner_id = $2
       AND execution_worker_id = $3 AND execution_token = $4
       AND execution_epoch = $5
       AND execution_lease_expires_at_unix_ms >=
           (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint";

const COMMIT_CLAIMED_STAGE2_READY_REVIEW_SQL: &str =
    "UPDATE yichen_resource.resource_stage2_sessions
     SET state = 'ready_for_review', nodes = $3, revision = $4,
         updated_at_unix_ms = $5
     WHERE session_id = $1 AND owner_id = $2 AND revision = $6
       AND state IN ('running', 'paused')
       AND execution_worker_id = $7 AND execution_token = $8
       AND execution_epoch = $9
       AND execution_lease_expires_at_unix_ms >=
           (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage2ReviewErrorKind {
    InvalidInput,
    NotFound,
    RevisionConflict,
    StateConflict,
    StorageUnavailable,
    StorageIntegrity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stage2ReviewError {
    kind: Stage2ReviewErrorKind,
}

impl Stage2ReviewError {
    #[must_use]
    pub const fn kind(&self) -> Stage2ReviewErrorKind {
        self.kind
    }
}

impl fmt::Display for Stage2ReviewError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Stage 2 review error: {:?}", self.kind)
    }
}

impl std::error::Error for Stage2ReviewError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage2ReviewStoredState {
    Pending,
    Publishing,
    Published,
    Returned,
    Rejected,
    Stale,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage2ReviewRecord {
    pub review_id: u64,
    pub session_id: u64,
    pub owner_id: String,
    pub state: Stage2ReviewStoredState,
    pub pending: ResourceStage2InformationReviewPending,
    pub pending_revision: u64,
    pub draft: Option<ResourceStage2InformationReviewDraft>,
    pub draft_revision: u64,
    pub publishing: Option<ResourceStage2InformationPublishing>,
    pub receipt: Option<ResourceStage2InformationPublicationReceipt>,
    pub closure: Option<ResourceStage2ReviewClosureReceipt>,
}

/// One independently readable row for the Stage 2 sheet. Corruption is kept
/// row-local so one bad payload remains a visible red system cell instead of
/// making every other review disappear.
#[derive(Debug, Clone, PartialEq)]
pub struct Stage2ReviewSheetRecord {
    pub session_id: u64,
    pub resource_id: u64,
    pub item_id: String,
    pub review: Option<Stage2ReviewRecord>,
    pub session: Option<ResourceStage2Session>,
    pub sources: Vec<Stage2ReviewSheetSource>,
    pub system_error_codes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2ReviewSheetSource {
    pub field_id: String,
    pub source_ref: String,
    pub url: Option<String>,
    pub title: Option<String>,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2ReviewReplacementSource {
    pub url: String,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage2ReviewSheetPage {
    pub rows: Vec<Stage2ReviewSheetRecord>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage2ReturnTransition {
    pub frozen_session: ResourceStage2Session,
    pub replacement_session: ResourceStage2Session,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stage2ReviewReturnResult {
    pub closed_review: Stage2ReviewRecord,
    pub frozen_session: ResourceStage2Session,
    pub replacement_session: ResourceStage2Session,
}

/// One Stage 2 publication whose typed review and shared publication pair both
/// reached their durable published/verified terminal states. Callers still
/// have to compare this frozen selector with the current Stage 1 roster.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2VerifiedSourcePublication {
    pub item_id: String,
    pub source: ResourceStage2Stage1SourceRef,
}

pub fn stage2_applicable_source_keys_are_fully_verified<'a>(
    entries: impl IntoIterator<
        Item = (
            ResourceStage1PendingResourceTargetKind,
            &'a str,
            &'a ResourceStage2Stage1SourceRef,
        ),
    >,
    verified: &[Stage2VerifiedSourcePublication],
) -> bool {
    entries
        .into_iter()
        .filter(|(target_kind, _, _)| *target_kind == ResourceStage1PendingResourceTargetKind::Item)
        .all(|(_, item_id, source)| {
            verified
                .iter()
                .any(|publication| publication.item_id == item_id && publication.source == *source)
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stage2ReviewCloseFence {
    pub expected_review_revision: u64,
    pub expected_draft_revision: u64,
    pub expected_decision_revision: u64,
    pub expected_publication_revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stage2ReviewPublishFence {
    pub expected_review_revision: u64,
    pub expected_draft_revision: u64,
    pub expected_decision_revision: u64,
    pub expected_publication_revision: u64,
}

/// Derives the two immutable session snapshots used by a review return.
/// Persistence must store both snapshots and close the old review atomically.
pub fn prepare_stage2_return_transition(
    replacement_session_id: &str,
    ready_session: &ResourceStage2Session,
    pipeline: &ResourceStage2PipelineVersion,
) -> Result<Stage2ReturnTransition, Stage2ReviewError> {
    crate::stage2::validate_stage2_session_snapshot(ready_session, pipeline)
        .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
    if ready_session.state != ResourceStage2SessionState::ReadyForReview {
        return Err(review_error(Stage2ReviewErrorKind::StateConflict));
    }
    let resolved = resolved_pipeline_for_session(ready_session, pipeline)?;
    let mut frozen_session = ready_session.clone();
    frozen_session.state = ResourceStage2SessionState::Frozen;
    frozen_session.revision = frozen_session
        .revision
        .checked_add(1)
        .ok_or_else(|| review_error(Stage2ReviewErrorKind::RevisionConflict))?;
    crate::stage2::validate_stage2_session_snapshot(&frozen_session, pipeline)
        .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
    let replacement_session = crate::stage2::prepare_next_stage2_generation(
        replacement_session_id,
        &frozen_session,
        &resolved,
    )
    .map_err(|_| review_error(Stage2ReviewErrorKind::StateConflict))?;
    Ok(Stage2ReturnTransition {
        frozen_session,
        replacement_session,
    })
}

pub fn construct_stage2_information_pending(
    pending_id: String,
    session: &ResourceStage2Session,
    pipeline: &ResourceStage2PipelineVersion,
    fields: &[ResourceStage2PendingField],
) -> Result<ResourceStage2InformationReviewPending, Stage2ReviewError> {
    crate::stage2::validate_stage2_session_snapshot(session, pipeline)
        .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
    let classification = pipeline
        .output_manifest
        .classification_definitions
        .iter()
        .find(|definition| definition.classification_id == session.classification_id)
        .ok_or_else(|| review_error(Stage2ReviewErrorKind::InvalidInput))?;
    let stored = fields
        .iter()
        .map(|field| (field.field_id.as_str(), field))
        .collect::<BTreeMap<_, _>>();
    let manifest_ids = pipeline
        .output_manifest
        .field_definitions
        .iter()
        .map(|field| field.field_id.as_str())
        .collect::<BTreeSet<_>>();
    if stored.len() != fields.len()
        || stored.keys().copied().collect::<BTreeSet<_>>() != manifest_ids
        || fields.iter().any(|field| {
            field.session_id != session.session_id
                || field.validate().is_err()
                || validate_pending_candidate(field).is_err()
        })
        || pipeline
            .output_manifest
            .field_definitions
            .iter()
            .any(|definition| {
                stored
                    .get(definition.field_id.as_str())
                    .is_none_or(|field| field.field_contract != *definition)
            })
    {
        return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
    }
    let review_fields = pipeline
        .output_manifest
        .field_definitions
        .iter()
        .map(|definition| {
            let field = stored
                .get(definition.field_id.as_str())
                .ok_or_else(|| review_error(Stage2ReviewErrorKind::InvalidInput))?;
            Ok(ResourceStage2InformationReviewField {
                field_id: field.field_id.clone(),
                field_contract: field.field_contract.clone(),
                candidate_status: field.candidate_status,
                candidate_values: field.candidate_values.clone(),
                candidate_source_refs: field.candidate_source_refs.clone(),
                verification_status: field.verification_status,
                verification_note: field.verification_note.clone(),
            })
        })
        .collect::<Result<Vec<_>, Stage2ReviewError>>()?;
    let pending = ResourceStage2InformationReviewPending {
        pending_id,
        session_id: session.session_id.clone(),
        state: ResourceStage2InformationReviewState::Pending,
        source: session.source.clone(),
        classification_id: session.classification_id.clone(),
        classification_explanation: classification.explanation.clone(),
        output_manifest_sha256: session.output_schema_manifest_sha256.clone(),
        pending_revision: 1,
        fields: review_fields,
    };
    pending
        .validate()
        .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
    Ok(pending)
}

/// Applies an explicitly decided human draft to every frozen pending field.
/// Partial drafts remain saveable, but cannot be accepted for publication.
pub fn construct_stage2_accepted_review(
    pending: &ResourceStage2InformationReviewPending,
    sparse_fields: &[ResourceStage2PendingField],
    draft: &ResourceStage2InformationReviewDraft,
    accepted_at_unix_ms: u64,
) -> Result<ResourceStage2AcceptedReviewRecord, Stage2ReviewError> {
    pending
        .validate()
        .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
    draft
        .validate()
        .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
    if draft.pending_id != pending.pending_id
        || draft.expected_pending_revision != pending.pending_revision
        || draft.classification_id != pending.classification_id
        || draft.classification_explanation != pending.classification_explanation
        || pending.state != ResourceStage2InformationReviewState::Pending
        || accepted_at_unix_ms == 0
    {
        return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
    }
    let sparse = sparse_fields
        .iter()
        .map(|field| (field.field_id.as_str(), field))
        .collect::<BTreeMap<_, _>>();
    let decisions = draft
        .field_decisions
        .iter()
        .map(|decision| (decision.field_id.as_str(), decision))
        .collect::<BTreeMap<_, _>>();
    if sparse.len() != sparse_fields.len()
        || sparse.len() != pending.fields.len()
        || decisions.len() != draft.field_decisions.len()
        || sparse.keys().any(|field_id| {
            !pending
                .fields
                .iter()
                .any(|field| field.field_id == *field_id)
        })
        || decisions.keys().any(|field_id| {
            !pending
                .fields
                .iter()
                .any(|field| field.field_id == *field_id)
        })
    {
        return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
    }
    let mut accepted_fields = Vec::with_capacity(pending.fields.len());
    for field in &pending.fields {
        let stored = sparse
            .get(field.field_id.as_str())
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        if stored.session_id != pending.session_id
            || stored.field_contract != field.field_contract
            || stored.candidate_status != field.candidate_status
            || stored.candidate_values != field.candidate_values
            || stored.candidate_source_refs != field.candidate_source_refs
            || stored.verification_status != field.verification_status
            || stored.verification_note != field.verification_note
        {
            return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
        }
        let decision = decisions
            .get(field.field_id.as_str())
            .copied()
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        let (
            status,
            values,
            source_refs,
            candidate_writer_run_id,
            verification_writer_run_id,
            human_modified,
            reason,
        ) = match decision.decision {
            ResourceStage2ReviewDecisionKind::Replace => (
                ResourceStage2AcceptedFieldStatus::Accepted,
                decision.replacement_values.clone(),
                normalize_stage2_replacement_artifact_refs(
                    &pending.session_id,
                    &decision.replacement_source_refs,
                )?,
                None,
                None,
                true,
                decision.reason.clone(),
            ),
            ResourceStage2ReviewDecisionKind::AcceptUnknown => (
                ResourceStage2AcceptedFieldStatus::Unknown,
                Vec::new(),
                Vec::new(),
                None,
                None,
                true,
                decision.reason.clone(),
            ),
            ResourceStage2ReviewDecisionKind::NotApplicable => (
                ResourceStage2AcceptedFieldStatus::NotApplicable,
                Vec::new(),
                Vec::new(),
                None,
                None,
                true,
                decision.reason.clone(),
            ),
            ResourceStage2ReviewDecisionKind::AcceptCandidate => {
                let (status, values, human_modified, reason) =
                    accepted_candidate(field, Some(decision.reason.clone()));
                (
                    status,
                    values,
                    normalize_stage2_artifact_refs(
                        &pending.session_id,
                        &field.candidate_source_refs,
                    )?,
                    stored.candidate_writer_run_id.clone(),
                    stored.verification_writer_run_id.clone(),
                    human_modified,
                    reason,
                )
            }
        };
        let accepted_field = ResourceStage2AcceptedField {
            field_id: field.field_id.clone(),
            field_contract: field.field_contract.clone(),
            status,
            values,
            source_refs,
            candidate_writer_run_id,
            verification_writer_run_id,
            human_modified,
            decision_reason: reason,
        };
        match accepted_field.status {
            ResourceStage2AcceptedFieldStatus::Accepted => {
                crate::stage2::validate_stage2_field_values(
                    &accepted_field.field_contract,
                    &accepted_field.values,
                )
                .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
                if accepted_field.field_contract.evidence_requirement
                    == ResourceIndexPipelineEvidenceRequirement::Required
                    && accepted_field.source_refs.is_empty()
                {
                    return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
                }
            }
            ResourceStage2AcceptedFieldStatus::Unknown => {
                if accepted_field.field_contract.unknown_policy
                    == ResourceIndexPipelineUnknownPolicy::Forbidden
                {
                    return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
                }
            }
            ResourceStage2AcceptedFieldStatus::NotApplicable => {
                if accepted_field.field_contract.minimum_values > 0 {
                    return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
                }
            }
        }
        accepted_fields.push(accepted_field);
    }
    let accepted = ResourceStage2AcceptedReviewRecord {
        pending_id: pending.pending_id.clone(),
        session_id: pending.session_id.clone(),
        source: pending.source.clone(),
        classification_id: draft.classification_id.clone(),
        classification_explanation: draft.classification_explanation.clone(),
        output_manifest_sha256: pending.output_manifest_sha256.clone(),
        accepted_revision: draft.draft_revision,
        fields: accepted_fields,
        accepted_at_unix_ms,
    };
    accepted
        .validate()
        .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
    Ok(accepted)
}

/// Builds the complete editable draft seen by the sheet. Existing decisions
/// win; fields that have never been edited receive the direct candidate
/// decision implied by their stored status.
pub fn construct_stage2_complete_review_draft(
    review: &Stage2ReviewRecord,
) -> Result<ResourceStage2InformationReviewDraft, Stage2ReviewError> {
    if review.state != Stage2ReviewStoredState::Pending {
        return Err(review_error(Stage2ReviewErrorKind::StateConflict));
    }
    let saved = review
        .draft
        .as_ref()
        .map(|draft| {
            draft
                .field_decisions
                .iter()
                .map(|decision| (decision.field_id.as_str(), decision))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    let field_decisions = review
        .pending
        .fields
        .iter()
        .map(|field| {
            saved
                .get(field.field_id.as_str())
                .map(|decision| (*decision).clone())
                .unwrap_or_else(|| ResourceStage2InformationReviewFieldDecision {
                    field_id: field.field_id.clone(),
                    decision: match field.candidate_status {
                        ResourceStage2CandidateStatus::Present => {
                            ResourceStage2ReviewDecisionKind::AcceptCandidate
                        }
                        ResourceStage2CandidateStatus::Unknown => {
                            ResourceStage2ReviewDecisionKind::AcceptUnknown
                        }
                        ResourceStage2CandidateStatus::NotApplicable => {
                            ResourceStage2ReviewDecisionKind::NotApplicable
                        }
                        ResourceStage2CandidateStatus::Missing => {
                            ResourceStage2ReviewDecisionKind::Replace
                        }
                    },
                    replacement_values: Vec::new(),
                    replacement_source_refs: Vec::new(),
                    reason: String::new(),
                })
        })
        .collect();
    let draft_revision = review
        .draft_revision
        .checked_add(1)
        .ok_or_else(|| review_error(Stage2ReviewErrorKind::RevisionConflict))?;
    let draft = ResourceStage2InformationReviewDraft {
        pending_id: review.pending.pending_id.clone(),
        expected_pending_revision: review.pending_revision,
        draft_revision,
        classification_id: review.pending.classification_id.clone(),
        classification_explanation: review.pending.classification_explanation.clone(),
        field_decisions,
    };
    draft
        .validate()
        .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
    Ok(draft)
}

fn accepted_candidate(
    field: &ResourceStage2InformationReviewField,
    reason: Option<String>,
) -> (ResourceStage2AcceptedFieldStatus, Vec<Value>, bool, String) {
    let status = match field.candidate_status {
        ResourceStage2CandidateStatus::Present => ResourceStage2AcceptedFieldStatus::Accepted,
        ResourceStage2CandidateStatus::NotApplicable => {
            ResourceStage2AcceptedFieldStatus::NotApplicable
        }
        ResourceStage2CandidateStatus::Missing | ResourceStage2CandidateStatus::Unknown => {
            ResourceStage2AcceptedFieldStatus::Unknown
        }
    };
    let values = if status == ResourceStage2AcceptedFieldStatus::Accepted {
        field.candidate_values.clone()
    } else {
        Vec::new()
    };
    (status, values, false, reason.unwrap_or_default())
}

const STAGE2_PUBLISHED_ARTIFACT_ID_PREFIX: &str = "stage2_artifact_";

fn normalize_stage2_artifact_refs(
    session_id: &str,
    source_refs: &[String],
) -> Result<Vec<String>, Stage2ReviewError> {
    let session_id = canonical_positive_id(session_id)
        .ok_or_else(|| review_error(Stage2ReviewErrorKind::InvalidInput))?;
    let mut normalized = source_refs
        .iter()
        .map(|reference| {
            Ok(match canonical_positive_id(reference) {
                Some(artifact_id) => {
                    format!("{STAGE2_PUBLISHED_ARTIFACT_ID_PREFIX}{session_id}_{artifact_id}")
                }
                None => reference.clone(),
            })
        })
        .collect::<Result<Vec<_>, Stage2ReviewError>>()?;
    normalized.sort();
    normalized.dedup();
    Ok(normalized)
}

fn normalize_stage2_replacement_artifact_refs(
    session_id: &str,
    source_refs: &[String],
) -> Result<Vec<String>, Stage2ReviewError> {
    if source_refs
        .iter()
        .any(|reference| canonical_positive_id(reference).is_none())
    {
        return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
    }
    normalize_stage2_artifact_refs(session_id, source_refs)
}

fn canonical_positive_id(value: &str) -> Option<u64> {
    value
        .parse::<u64>()
        .ok()
        .filter(|parsed| *parsed > 0 && parsed.to_string() == value)
}

fn pending_stage2_artifact_id(session_id: u64, published_ref: &str) -> Option<u64> {
    let suffix = published_ref.strip_prefix(STAGE2_PUBLISHED_ARTIFACT_ID_PREFIX)?;
    let (encoded_session_id, artifact_id) = suffix.split_once('_')?;
    (canonical_positive_id(encoded_session_id) == Some(session_id))
        .then(|| canonical_positive_id(artifact_id))
        .flatten()
}

fn load_stage2_publication_artifact_candidates_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    owner_id: &str,
    publishing: &ResourceStage2InformationPublishing,
) -> Result<Vec<ResourceIndexArtifactCandidate>, Stage2ReviewError> {
    let session_id = canonical_positive_id(&publishing.claim.session_id)
        .ok_or_else(|| review_error(Stage2ReviewErrorKind::InvalidInput))?;
    let current_artifact_prefix = format!("{STAGE2_PUBLISHED_ARTIFACT_ID_PREFIX}{session_id}_");
    let mut referenced = BTreeMap::new();
    for field in &publishing.accepted.fields {
        for published_ref in &field.source_refs {
            if !published_ref.starts_with(&current_artifact_prefix) {
                // Historical accepted payloads may contain pre-promotion
                // provenance or references from an earlier publication.
                continue;
            }
            let artifact_id = pending_stage2_artifact_id(session_id, published_ref)
                .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
            referenced.entry(artifact_id).or_insert(field);
        }
    }
    if referenced.len() > RESOURCE_INDEX_ARTIFACT_MAX_COUNT {
        return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
    }

    let mut candidates = Vec::with_capacity(referenced.len());
    for (artifact_id, field) in referenced {
        let row = transaction
            .query_opt(
                "SELECT artifact.media_type, artifact.content
                 FROM yichen_resource.resource_stage2_pending_artifacts artifact
                 INNER JOIN yichen_resource.resource_stage2_sessions session
                    ON session.session_id = artifact.session_id
                 WHERE artifact.artifact_id = $1 AND artifact.session_id = $2
                   AND session.owner_id = $3
                 FOR SHARE OF artifact",
                &[&to_i64(artifact_id)?, &to_i64(session_id)?, &owner_id],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        let media_type: String = row.get(0);
        let content: Value = row.get(1);
        let body = match (&content, media_type.starts_with("text/")) {
            (Value::String(body), true) => body.clone(),
            _ => serde_json::to_string(&content)
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?,
        };
        if body.len() > RESOURCE_INDEX_ARTIFACT_MAX_BODY_BYTES {
            return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
        }
        candidates.push(ResourceIndexArtifactCandidate {
            artifact_id: format!("{STAGE2_PUBLISHED_ARTIFACT_ID_PREFIX}{session_id}_{artifact_id}"),
            item_id: Some(publishing.claim.item_id.clone()),
            field_id: format!("resource.index.stage2.{session_id}"),
            kind: if media_type.starts_with("text/") {
                ResourceIndexArtifactKind::LongFormText
            } else {
                ResourceIndexArtifactKind::StructuredJson
            },
            origin: ResourceIndexArtifactOrigin::ModelGenerated,
            title: field.field_contract.display_name.clone(),
            lead: field.field_contract.explanation.clone(),
            summary: format!("Stage 2 artifact ({media_type})"),
            source_urls: Vec::new(),
            body: Some(body),
        });
    }
    Ok(candidates)
}

fn validate_pending_candidate(field: &ResourceStage2PendingField) -> Result<(), Stage2ReviewError> {
    match field.candidate_status {
        ResourceStage2CandidateStatus::Missing => {
            Err(review_error(Stage2ReviewErrorKind::InvalidInput))
        }
        ResourceStage2CandidateStatus::Present => {
            crate::stage2::validate_stage2_field_values(
                &field.field_contract,
                &field.candidate_values,
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
            if field.field_contract.evidence_requirement
                == ResourceIndexPipelineEvidenceRequirement::Required
                && field.candidate_source_refs.is_empty()
            {
                return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
            }
            Ok(())
        }
        ResourceStage2CandidateStatus::Unknown | ResourceStage2CandidateStatus::NotApplicable => {
            Ok(())
        }
    }
}

fn resolved_pipeline_for_session(
    session: &ResourceStage2Session,
    pipeline: &ResourceStage2PipelineVersion,
) -> Result<crate::stage2::ResolvedStage2Pipeline, Stage2ReviewError> {
    let classification = pipeline
        .output_manifest
        .classification_definitions
        .iter()
        .find(|definition| definition.classification_id == session.classification_id)
        .cloned()
        .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
    Ok(crate::stage2::ResolvedStage2Pipeline {
        requested_classification_id: session.classification_id.clone(),
        classification_catalog_version: session.classification_catalog_version,
        classification,
        pipeline_id: session.pipeline_id.clone(),
        pipeline: pipeline.clone(),
    })
}

const STAGE2_RETURN_CLOSE_REVIEW_SQL: &str = "UPDATE yichen_resource.resource_stage2_reviews
     SET state = 'returned', closure_payload = $4, updated_at_unix_ms = $5
     WHERE session_id = $1 AND owner_id = $2 AND state = 'pending'
       AND pending_revision = $3
       AND pending_payload ->> 'pending_id' = $6";

const STAGE2_RETURN_FREEZE_SESSION_SQL: &str = "UPDATE yichen_resource.resource_stage2_sessions
     SET state = 'frozen', revision = revision + 1, updated_at_unix_ms = $4
     WHERE session_id = $1 AND owner_id = $2 AND revision = $3
       AND state = 'ready_for_review'";

const STAGE2_RETURN_CREATE_SESSION_SQL: &str =
    "INSERT INTO yichen_resource.resource_stage2_sessions(
        owner_id, resource_id, item_id, source_record_id,
        source_publication_revision, source_data_revision,
        source_index_revision, source_stage_id,
        source_schema_manifest_sha256, classification_catalog_version,
        classification_id, pipeline_id, pipeline_version,
        output_schema_manifest_sha256, generation, revision, state, nodes,
        stage1_fact_context, idempotency_key, created_at_unix_ms, updated_at_unix_ms
     )
     SELECT owner_id, resource_id, item_id, source_record_id,
            source_publication_revision, source_data_revision,
            source_index_revision, source_stage_id,
            source_schema_manifest_sha256, classification_catalog_version,
            classification_id, pipeline_id, pipeline_version,
            output_schema_manifest_sha256, generation + 1, 1, 'prepared', $4,
            stage1_fact_context, $5, $6, $6
     FROM yichen_resource.resource_stage2_sessions
     WHERE session_id = $1 AND owner_id = $2 AND revision = $3
       AND state = 'frozen'
     RETURNING session_id";

const STAGE2_LEGACY_REVIEW_CLAIM_LEASE_MS: u64 = 15 * 60 * 1_000;
const STAGE2_COMMON_REVIEW_ENQUEUE_ACTOR: &str = "system:stage2_review_adapter";
const _: () = assert!(STAGE2_LEGACY_REVIEW_CLAIM_LEASE_MS <= RESOURCE_REVIEW_MAX_CLAIM_LEASE_MS);

fn stage2_review_pair_is_exact(
    session: &ResourceStage2Session,
    pending: &ResourceStage2InformationReviewPending,
) -> bool {
    pending.session_id == session.session_id
        && pending.source == session.source
        && pending.classification_id == session.classification_id
        && pending.output_manifest_sha256 == session.output_schema_manifest_sha256
}

fn lock_stage2_review_owner_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    owner_id: &str,
) -> Result<(), Stage2ReviewError> {
    lock_pending_review_owner_in_transaction(transaction, owner_id)
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))
}

fn enqueue_stage2_common_review(
    transaction: &mut postgres::Transaction<'_>,
    session: &ResourceStage2Session,
    pending: &ResourceStage2InformationReviewPending,
    now_unix_ms: u64,
) -> Result<ResourceReviewHeader, Stage2ReviewError> {
    session
        .validate()
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
    pending
        .validate()
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
    if now_unix_ms == 0 || !stage2_review_pair_is_exact(session, pending) {
        return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
    }
    enqueue_resource_review_in_transaction(
        transaction,
        &NewResourceReviewUnit {
            owner_id: session.owner_id.clone(),
            resource_id: session.resource_id,
            item_id: Some(session.item_id.clone()),
            stage: ResourceReviewStage::Stage2,
            payload_kind: ResourceReviewPayloadKind::Stage2Information,
            payload_ref: session.session_id.clone(),
            generation: session.generation,
            classification_id: Some(session.classification_id.clone()),
            pipeline_id: Some(session.pipeline_id.clone()),
            source_fence_sha256: stage2_common_review_source_fence(session)
                .map_err(map_common_review_error)?,
            candidate_sha256: resource_review_payload_sha256(pending)
                .map_err(map_common_review_error)?,
            pending_revision: pending.pending_revision,
            actor_id: STAGE2_COMMON_REVIEW_ENQUEUE_ACTOR.to_owned(),
            created_at_unix_ms: now_unix_ms,
        },
    )
    .map_err(map_common_review_error)
}

fn lock_stage2_common_before_typed(
    transaction: &mut postgres::Transaction<'_>,
    owner_id: &str,
    session_id: u64,
    now_unix_ms: u64,
) -> Result<
    (
        ResourceReviewHeader,
        Stage2ReviewRecord,
        ResourceStage2Session,
    ),
    Stage2ReviewError,
> {
    let review_snapshot = load_review_in_transaction(transaction, session_id)?
        .filter(|review| review.owner_id == owner_id)
        .ok_or_else(|| review_error(Stage2ReviewErrorKind::NotFound))?;
    let session_snapshot = load_session_in_transaction(transaction, session_id, owner_id)?
        .ok_or_else(|| review_error(Stage2ReviewErrorKind::NotFound))?;
    let header = enqueue_stage2_common_review(
        transaction,
        &session_snapshot,
        &review_snapshot.pending,
        now_unix_ms,
    )?;
    Ok((header, review_snapshot, session_snapshot))
}

fn lock_and_revalidate_stage2_typed_pair(
    transaction: &mut postgres::Transaction<'_>,
    owner_id: &str,
    session_id: u64,
    review_snapshot: &Stage2ReviewRecord,
    session_snapshot: &ResourceStage2Session,
) -> Result<(Stage2ReviewRecord, ResourceStage2Session), Stage2ReviewError> {
    let review = load_review_for_update(transaction, session_id, owner_id)?
        .ok_or_else(|| review_error(Stage2ReviewErrorKind::NotFound))?;
    let session = load_session_for_update(transaction, session_id, owner_id)?
        .ok_or_else(|| review_error(Stage2ReviewErrorKind::NotFound))?;
    if !stage2_typed_pair_matches_snapshot(&review, &session, review_snapshot, session_snapshot) {
        return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
    }
    Ok((review, session))
}

fn stage2_typed_pair_matches_snapshot(
    review: &Stage2ReviewRecord,
    session: &ResourceStage2Session,
    review_snapshot: &Stage2ReviewRecord,
    session_snapshot: &ResourceStage2Session,
) -> bool {
    review == review_snapshot && session == session_snapshot
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage2LegacyClaimAction {
    Keep,
    Acquire,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage2PublicationClaimPreparation {
    RequireExisting,
    KeepExisting,
    Acquire,
}

fn stage2_legacy_claim_action(
    header: &ResourceReviewHeader,
    actor_id: &str,
    now_unix_ms: u64,
) -> Result<Stage2LegacyClaimAction, Stage2ReviewError> {
    if actor_id.trim().is_empty() || now_unix_ms == 0 {
        return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
    }
    if header.state != ResourceReviewState::Pending {
        return Ok(Stage2LegacyClaimAction::Keep);
    }
    let active = header
        .claim_expires_at_unix_ms
        .is_some_and(|expiry| expiry > now_unix_ms);
    if active && header.claimed_by.as_deref() != Some(actor_id) {
        return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
    }
    if active {
        Ok(Stage2LegacyClaimAction::Keep)
    } else {
        Ok(Stage2LegacyClaimAction::Acquire)
    }
}

fn stage2_publication_claim_preparation(
    header: &ResourceReviewHeader,
    actor_id: &str,
    now_unix_ms: u64,
    fence: Option<Stage2ReviewPublishFence>,
) -> Result<Stage2PublicationClaimPreparation, Stage2ReviewError> {
    if fence.is_some() {
        return Ok(Stage2PublicationClaimPreparation::RequireExisting);
    }
    match stage2_legacy_claim_action(header, actor_id, now_unix_ms)? {
        Stage2LegacyClaimAction::Keep => Ok(Stage2PublicationClaimPreparation::KeepExisting),
        Stage2LegacyClaimAction::Acquire => Ok(Stage2PublicationClaimPreparation::Acquire),
    }
}

fn ensure_stage2_legacy_common_claim(
    transaction: &mut postgres::Transaction<'_>,
    header: ResourceReviewHeader,
    actor_id: &str,
    now_unix_ms: u64,
) -> Result<ResourceReviewHeader, Stage2ReviewError> {
    match stage2_legacy_claim_action(&header, actor_id, now_unix_ms)? {
        Stage2LegacyClaimAction::Keep => Ok(header),
        Stage2LegacyClaimAction::Acquire => {
            let claim_expires_at_unix_ms = now_unix_ms
                .checked_add(STAGE2_LEGACY_REVIEW_CLAIM_LEASE_MS)
                .ok_or_else(|| review_error(Stage2ReviewErrorKind::InvalidInput))?;
            claim_resource_review_in_transaction(
                transaction,
                &header.owner_id,
                &ResourceReviewClaimCommand {
                    review_id: header.review_id,
                    expected_revision: header.revision,
                    actor_id: actor_id.to_owned(),
                    claim_expires_at_unix_ms,
                    claimed_at_unix_ms: now_unix_ms,
                },
            )
            .map_err(map_common_review_error)
        }
    }
}

fn stage2_common_draft_envelope(
    header: &ResourceReviewHeader,
    review: &Stage2ReviewRecord,
    draft: &ResourceStage2InformationReviewDraft,
    actor_id: &str,
    now_unix_ms: u64,
) -> Result<ResourceReviewDraftEnvelope, Stage2ReviewError> {
    if header.draft_revision != review.draft_revision
        || draft.draft_revision != review.draft_revision.saturating_add(1)
    {
        return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
    }
    Ok(ResourceReviewDraftEnvelope {
        review_id: header.review_id.clone(),
        candidate_sha256: header.candidate_sha256.clone(),
        expected_draft_revision: header.draft_revision,
        draft_revision: draft.draft_revision,
        actor_id: actor_id.to_owned(),
        payload: ResourceReviewDraftPayload::Stage2Information(draft.clone()),
        updated_at_unix_ms: now_unix_ms,
    })
}

fn stage2_common_publication_claim(
    header: &ResourceReviewHeader,
    publishing: &ResourceStage2InformationPublishing,
    actor_id: &str,
    fence: Option<Stage2ReviewPublishFence>,
    typed_draft_revision: u64,
    claimed_at_unix_ms: u64,
) -> Result<ResourceReviewPublicationClaim, Stage2ReviewError> {
    let (expected_review_revision, expected_publication_revision) = match header.state {
        ResourceReviewState::Pending => (header.revision, header.publication_revision),
        ResourceReviewState::Publishing => (
            header.revision.saturating_sub(1),
            header.publication_revision.saturating_sub(1),
        ),
        _ => return Err(review_error(Stage2ReviewErrorKind::StateConflict)),
    };
    if header.draft_revision != typed_draft_revision {
        return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
    }
    if fence.is_some_and(|fence| {
        fence.expected_review_revision != expected_review_revision
            || fence.expected_draft_revision != header.draft_revision
            || fence.expected_decision_revision != header.decision_revision
            || fence.expected_publication_revision != expected_publication_revision
    }) {
        return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
    }
    Ok(ResourceReviewPublicationClaim {
        review_id: header.review_id.clone(),
        claim_id: publishing.publication_id.clone(),
        idempotency_key: publishing.claim.idempotency_key.clone(),
        candidate_sha256: header.candidate_sha256.clone(),
        accepted_sha256: publishing.claim.accepted_payload_sha256.clone(),
        expected_revision: expected_review_revision,
        expected_publication_revision,
        actor_id: actor_id.to_owned(),
        claimed_at_unix_ms,
    })
}

#[allow(clippy::too_many_arguments)]
fn begin_stage2_common_publication(
    transaction: &mut postgres::Transaction<'_>,
    session: &ResourceStage2Session,
    pending: &ResourceStage2InformationReviewPending,
    publishing: &ResourceStage2InformationPublishing,
    actor_id: &str,
    fence: Option<Stage2ReviewPublishFence>,
    typed_draft_revision: u64,
    now_unix_ms: u64,
) -> Result<ResourceReviewHeader, Stage2ReviewError> {
    let header = enqueue_stage2_common_review(transaction, session, pending, now_unix_ms)?;
    let claimed_at_unix_ms = if header.state == ResourceReviewState::Publishing {
        header.updated_at_unix_ms
    } else {
        now_unix_ms
    };
    let claim = stage2_common_publication_claim(
        &header,
        publishing,
        actor_id,
        fence,
        typed_draft_revision,
        claimed_at_unix_ms,
    )?;
    begin_publication_in_transaction(transaction, &session.owner_id, &claim)
        .map_err(map_common_review_error)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage2CommonPublicationDisposition {
    Published,
    IntegrityBlocked,
}

fn finish_stage2_common_publication(
    transaction: &mut postgres::Transaction<'_>,
    session: &ResourceStage2Session,
    pending: &ResourceStage2InformationReviewPending,
    publishing: &ResourceStage2InformationPublishing,
    receipt: &ResourceStage2InformationPublicationReceipt,
) -> Result<Stage2CommonPublicationDisposition, Stage2ReviewError> {
    let header =
        enqueue_stage2_common_review(transaction, session, pending, receipt.completed_at_unix_ms)?;
    let header = finish_publication_in_transaction(
        transaction,
        &session.owner_id,
        &ResourceReviewPublicationReceipt {
            review_id: header.review_id,
            claim_id: publishing.publication_id.clone(),
            accepted_sha256: publishing.claim.accepted_payload_sha256.clone(),
            canonical_content_sha256: publishing.claim.canonical_content_sha256.clone(),
            stage_receipt_sha256: resource_review_payload_sha256(receipt)
                .map_err(map_common_review_error)?,
            published_at_unix_ms: receipt.completed_at_unix_ms,
        },
    )
    .map_err(map_common_review_error)?;
    match header.state {
        ResourceReviewState::Published => Ok(Stage2CommonPublicationDisposition::Published),
        ResourceReviewState::IntegrityBlocked => {
            Ok(Stage2CommonPublicationDisposition::IntegrityBlocked)
        }
        _ => Err(review_error(Stage2ReviewErrorKind::StorageIntegrity)),
    }
}

#[allow(clippy::too_many_arguments)]
fn close_stage2_common_review(
    transaction: &mut postgres::Transaction<'_>,
    owner_id: &str,
    session_id: u64,
    closure: &ResourceStage2ReviewClosureReceipt,
    replacement_payload_ref: Option<String>,
    actor_id: &str,
    reason_code: &str,
    fence: Option<Stage2ReviewCloseFence>,
) -> Result<(), Stage2ReviewError> {
    let header = load_resource_review_header_by_payload_in_transaction(
        transaction,
        owner_id,
        ResourceReviewPayloadKind::Stage2Information,
        &session_id.to_string(),
    )
    .map_err(map_common_review_error)?;
    let expected_terminal_state = match closure.kind {
        ResourceStage2ReviewClosureKind::Returned => ResourceReviewState::Returned,
        ResourceStage2ReviewClosureKind::Rejected => ResourceReviewState::Rejected,
    };
    let (expected_review_revision, expected_decision_revision) =
        if header.state == expected_terminal_state {
            (
                header.revision.saturating_sub(1),
                header.decision_revision.saturating_sub(1),
            )
        } else {
            (header.revision, header.decision_revision)
        };
    if fence.is_some_and(|fence| {
        fence.expected_review_revision != expected_review_revision
            || fence.expected_draft_revision != header.draft_revision
            || fence.expected_decision_revision != expected_decision_revision
            || fence.expected_publication_revision != header.publication_revision
    }) {
        return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
    }
    if header.state == expected_terminal_state {
        return Ok(());
    }
    close_resource_review_in_transaction(
        transaction,
        owner_id,
        &ResourceReviewClosureCommand {
            review_id: header.review_id,
            kind: match closure.kind {
                ResourceStage2ReviewClosureKind::Returned => ResourceReviewClosureKind::Return,
                ResourceStage2ReviewClosureKind::Rejected => ResourceReviewClosureKind::Reject,
            },
            expected_revision: header.revision,
            expected_decision_revision: header.decision_revision,
            actor_id: actor_id.to_owned(),
            reason_code: reason_code.to_owned(),
            note: closure.reason.clone(),
            replacement_payload_ref,
            decided_at_unix_ms: closure.closed_at_unix_ms,
        },
    )
    .map_err(map_common_review_error)?;
    Ok(())
}

fn prepare_stage2_publication_pair_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    publishing: &ResourceStage2InformationPublishing,
) -> Result<(), Stage2ReviewError> {
    let claim = &publishing.claim;
    transaction
        .execute(
            "INSERT INTO yichen_resource.resource_index_publication_pairs(
                owner_id, record_id, publication_revision, resource_id, item_id,
                stage_id, schema_manifest_sha256, expected_source_revision,
                canonical_content_sha256, data_digest, index_digest,
                ycr_document_revision, ycr_document_digest, catalog_revision,
                state, idempotency_key, attempt_count, last_error_code,
                created_at_unix_ms, updated_at_unix_ms
             ) VALUES (
                $1, $2, $3, $4, $5, $6, $7, $8, $9,
                NULL, NULL, NULL, NULL, NULL, 'prepared', $10, 0, NULL, $11, $11
             ) ON CONFLICT (owner_id, idempotency_key) DO NOTHING",
            &[
                &claim.owner_id,
                &claim.record_id,
                &to_i64(claim.publication_revision)?,
                &to_i64(claim.resource_id)?,
                &claim.item_id,
                &claim.stage_id,
                &claim.output_manifest_sha256,
                &to_i64(claim.expected_source_revision)?,
                &claim.canonical_content_sha256,
                &claim.idempotency_key,
                &to_i64(publishing.started_at_unix_ms)?,
            ],
        )
        .map_err(|_| review_error(Stage2ReviewErrorKind::RevisionConflict))?;
    let row = transaction
        .query_one(
            "SELECT record_id, publication_revision, resource_id, item_id,
                    stage_id, schema_manifest_sha256, expected_source_revision,
                    canonical_content_sha256, data_digest, index_digest, state
             FROM yichen_resource.resource_index_publication_pairs
             WHERE owner_id = $1 AND idempotency_key = $2 FOR UPDATE",
            &[&claim.owner_id, &claim.idempotency_key],
        )
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
    let state: String = row.get(10);
    let data_digest: Option<String> = row.get(8);
    let index_digest: Option<String> = row.get(9);
    if row.get::<_, String>(0) != claim.record_id
        || from_i64(row.get(1))? != claim.publication_revision
        || from_i64(row.get(2))? != claim.resource_id
        || row.get::<_, String>(3) != claim.item_id
        || row.get::<_, String>(4) != claim.stage_id
        || row.get::<_, String>(5) != claim.output_manifest_sha256
        || from_i64(row.get(6))? != claim.expected_source_revision
        || row.get::<_, String>(7) != claim.canonical_content_sha256
        || data_digest
            .as_deref()
            .is_some_and(|digest| digest != claim.data_digest)
        || index_digest
            .as_deref()
            .is_some_and(|digest| digest != claim.index_digest)
        || !matches!(
            state.as_str(),
            "prepared" | "ycr_written" | "data_written" | "index_written" | "verified"
        )
    {
        return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
    }
    Ok(())
}

const fn map_common_review_error(error: ResourceReviewError) -> Stage2ReviewError {
    let kind = match error.kind() {
        ResourceReviewErrorKind::InvalidInput | ResourceReviewErrorKind::PermissionDenied => {
            Stage2ReviewErrorKind::InvalidInput
        }
        ResourceReviewErrorKind::NotFound => Stage2ReviewErrorKind::NotFound,
        ResourceReviewErrorKind::RevisionConflict => Stage2ReviewErrorKind::RevisionConflict,
        ResourceReviewErrorKind::StateConflict => Stage2ReviewErrorKind::StateConflict,
        ResourceReviewErrorKind::StorageUnavailable => Stage2ReviewErrorKind::StorageUnavailable,
        ResourceReviewErrorKind::StorageIntegrity => Stage2ReviewErrorKind::StorageIntegrity,
    };
    review_error(kind)
}

impl PostgresResourceIdentityStore {
    /// Loads the immutable managed artifacts referenced by one exact Stage 2
    /// publishing payload. The caller passes these candidates to the YCR
    /// publication commit, which writes the section and artifact extensions in
    /// the same package replacement.
    pub fn load_stage2_publication_artifact_candidates(
        &self,
        owner_id: &str,
        publishing: &ResourceStage2InformationPublishing,
    ) -> Result<Vec<ResourceIndexArtifactCandidate>, Stage2ReviewError> {
        publishing
            .validate()
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        if owner_id.trim().is_empty() || publishing.claim.owner_id != owner_id {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let candidates = load_stage2_publication_artifact_candidates_in_transaction(
            &mut transaction,
            owner_id,
            publishing,
        )?;
        transaction
            .commit()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        Ok(candidates)
    }

    /// Lists only publications that closed both the typed Stage 2 review and
    /// the shared publication pair. This is receipt truth, not current-source
    /// truth; the credential-owned Stage 1 roster remains the latter.
    pub fn list_verified_stage2_source_publications(
        &self,
        owner_id: &str,
        resource_id: u64,
    ) -> Result<Vec<Stage2VerifiedSourcePublication>, Stage2ReviewError> {
        if owner_id.trim().is_empty() || owner_id.len() > 128 || resource_id == 0 {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let rows = client
            .query(
                "SELECT DISTINCT
                        s.item_id, s.source_record_id, s.source_publication_revision,
                        s.source_data_revision, s.source_index_revision,
                        s.source_stage_id, s.source_schema_manifest_sha256
                 FROM yichen_resource.resource_stage2_sessions s
                 JOIN yichen_resource.resource_stage2_reviews r
                   ON r.session_id = s.session_id
                  AND r.owner_id = s.owner_id
                  AND r.state = 'published'
                  AND r.receipt_payload IS NOT NULL
                  AND r.publishing_payload IS NOT NULL
                 JOIN yichen_resource.resource_index_publication_pairs p
                   ON p.owner_id = s.owner_id
                  AND p.resource_id = s.resource_id
                  AND p.item_id = s.item_id
                  AND p.idempotency_key = r.publishing_payload #>> '{claim,idempotency_key}'
                  AND p.state = 'verified'
                  AND p.expected_source_revision = s.source_publication_revision
                 WHERE s.owner_id = $1 AND s.resource_id = $2
                 ORDER BY s.item_id, s.source_record_id, s.source_publication_revision,
                          s.source_data_revision, s.source_index_revision,
                          s.source_stage_id, s.source_schema_manifest_sha256",
                &[&owner_id, &to_i64(resource_id)?],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        rows.into_iter()
            .map(|row| {
                let publication = Stage2VerifiedSourcePublication {
                    item_id: row.get(0),
                    source: ResourceStage2Stage1SourceRef {
                        record_id: row.get(1),
                        publication_revision: from_i64(row.get(2))?,
                        data_revision: from_i64(row.get(3))?,
                        index_revision: from_i64(row.get(4))?,
                        stage_id: row.get(5),
                        schema_manifest_sha256: row.get(6),
                    },
                };
                publication
                    .source
                    .validate()
                    .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
                Ok(publication)
            })
            .collect()
    }

    pub fn mark_stage2_review_stale(
        &self,
        owner_id: &str,
        session_id: u64,
        actor_id: &str,
        reason_code: &str,
        observed_source_fence_sha256: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        self.mark_stage2_review_stale_inner(
            owner_id,
            session_id,
            None,
            None,
            actor_id,
            reason_code,
            observed_source_fence_sha256,
            now_unix_ms,
        )
    }

    /// Mutation-coordinator entry point. The common review row remains the
    /// owner of staleness, so both its revision and source fence are checked
    /// while the row is locked before any Stage 2 state is changed.
    #[allow(clippy::too_many_arguments)]
    pub fn mark_stage2_review_stale_at_revision(
        &self,
        owner_id: &str,
        session_id: u64,
        expected_review_revision: u64,
        expected_source_fence_sha256: &str,
        actor_id: &str,
        reason_code: &str,
        observed_source_fence_sha256: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        if expected_review_revision == 0 || expected_source_fence_sha256.len() != 64 {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        self.mark_stage2_review_stale_inner(
            owner_id,
            session_id,
            Some(expected_review_revision),
            Some(expected_source_fence_sha256),
            actor_id,
            reason_code,
            observed_source_fence_sha256,
            now_unix_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn mark_stage2_review_stale_inner(
        &self,
        owner_id: &str,
        session_id: u64,
        expected_review_revision: Option<u64>,
        expected_source_fence_sha256: Option<&str>,
        actor_id: &str,
        reason_code: &str,
        observed_source_fence_sha256: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        if owner_id.trim().is_empty()
            || actor_id.trim().is_empty()
            || reason_code.trim().is_empty()
            || session_id == 0
            || now_unix_ms == 0
        {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        lock_stage2_review_owner_in_transaction(&mut transaction, owner_id)?;
        let (header, review_snapshot, session_snapshot) =
            lock_stage2_common_before_typed(&mut transaction, owner_id, session_id, now_unix_ms)?;
        let (review, _session) = lock_and_revalidate_stage2_typed_pair(
            &mut transaction,
            owner_id,
            session_id,
            &review_snapshot,
            &session_snapshot,
        )?;
        if expected_source_fence_sha256
            .is_some_and(|expected| header.source_fence_sha256 != expected)
        {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        if review.state == Stage2ReviewStoredState::Stale
            && header.state == ResourceReviewState::Stale
        {
            if expected_review_revision
                .is_some_and(|expected| header.revision != expected.saturating_add(1))
            {
                return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
            }
            transaction
                .commit()
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
            return Ok(review);
        }
        if expected_review_revision.is_some_and(|expected| header.revision != expected) {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        if !matches!(
            review.state,
            Stage2ReviewStoredState::Pending
                | Stage2ReviewStoredState::Publishing
                | Stage2ReviewStoredState::Published
        ) || !matches!(
            header.state,
            ResourceReviewState::Pending
                | ResourceReviewState::Publishing
                | ResourceReviewState::Published
        ) {
            return Err(review_error(Stage2ReviewErrorKind::StateConflict));
        }
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.resource_stage2_sessions
                 SET state = 'frozen', revision = revision + 1,
                     updated_at_unix_ms = $3
                 WHERE owner_id = $1 AND session_id = $2
                   AND state = 'ready_for_review'
                   AND updated_at_unix_ms <= $3",
                &[&owner_id, &to_i64(session_id)?, &to_i64(now_unix_ms)?],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        if changed != 1 {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.resource_stage2_reviews
                 SET state = 'stale', updated_at_unix_ms = $3
                 WHERE owner_id = $1 AND session_id = $2
                   AND state IN ('pending', 'publishing', 'published')
                   AND updated_at_unix_ms <= $3",
                &[&owner_id, &to_i64(session_id)?, &to_i64(now_unix_ms)?],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        if changed != 1 {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        mark_resource_review_stale_in_transaction(
            &mut transaction,
            owner_id,
            &header.review_id,
            actor_id,
            reason_code,
            observed_source_fence_sha256,
            now_unix_ms,
        )
        .map_err(map_common_review_error)?;
        let stale = load_review_for_update(&mut transaction, session_id, owner_id)?
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        transaction
            .commit()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        Ok(stale)
    }

    /// Moves the session to ReadyForReview and creates Information Pending in
    /// one transaction. The frozen pipeline and every pending field are loaded
    /// and locked by the service; callers cannot report a field subset.
    pub fn mark_stage2_ready_for_review(
        &self,
        owner_id: &str,
        expected_session_revision: u64,
        committed_session: &ResourceStage2Session,
        observed_current_source: &ResourceStage2Stage1SourceRef,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        self.mark_stage2_ready_for_review_with_authority(
            owner_id,
            expected_session_revision,
            committed_session,
            observed_current_source,
            now_unix_ms,
            None,
        )
    }

    pub fn mark_stage2_ready_for_review_claimed(
        &self,
        authority: &Stage2ExecutionAuthority,
        expected_session_revision: u64,
        committed_session: &ResourceStage2Session,
        observed_current_source: &ResourceStage2Stage1SourceRef,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        self.mark_stage2_ready_for_review_with_authority(
            &authority.owner_id,
            expected_session_revision,
            committed_session,
            observed_current_source,
            now_unix_ms,
            Some(authority),
        )
    }

    fn mark_stage2_ready_for_review_with_authority(
        &self,
        owner_id: &str,
        expected_session_revision: u64,
        committed_session: &ResourceStage2Session,
        observed_current_source: &ResourceStage2Stage1SourceRef,
        now_unix_ms: u64,
        execution_authority: Option<&Stage2ExecutionAuthority>,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        committed_session
            .validate()
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        observed_current_source
            .validate()
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        let session_id = committed_session
            .session_id
            .parse::<u64>()
            .ok()
            .filter(|session_id| {
                *session_id > 0
                    && session_id.to_string().as_str() == committed_session.session_id.as_str()
            })
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        let committed_revision = expected_session_revision
            .checked_add(1)
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        if execution_authority.is_some_and(|authority| {
            authority.owner_id != owner_id
                || authority.session_id != session_id
                || authority.worker_id.is_empty()
                || authority.execution_token.is_empty()
                || authority.execution_epoch == 0
        }) {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        if owner_id.is_empty()
            || expected_session_revision == 0
            || committed_session.owner_id != owner_id
            || committed_session.state != ResourceStage2SessionState::ReadyForReview
            || committed_session.revision != committed_revision
            || now_unix_ms == 0
        {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        if committed_session.source != *observed_current_source {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        lock_stage2_review_owner_in_transaction(&mut transaction, owner_id)?;
        if load_session_in_transaction(&mut transaction, session_id, owner_id)?
            .is_some_and(|session| session.state == ResourceStage2SessionState::ReadyForReview)
        {
            let (_header, review_snapshot, session_snapshot) = lock_stage2_common_before_typed(
                &mut transaction,
                owner_id,
                session_id,
                now_unix_ms,
            )?;
            let (existing, stored_session) = lock_and_revalidate_stage2_typed_pair(
                &mut transaction,
                owner_id,
                session_id,
                &review_snapshot,
                &session_snapshot,
            )?;
            if let Some(authority) = execution_authority {
                assert_live_stage2_execution_authority(&mut transaction, authority)?;
            }
            let pipeline =
                load_frozen_pipeline_in_transaction(&mut transaction, owner_id, &stored_session)?;
            if stored_session.source != *observed_current_source {
                return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
            }
            crate::stage2::validate_stage2_session_snapshot(committed_session, &pipeline)
                .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
            let stored_fields = load_pending_fields_in_transaction(&mut transaction, session_id)?;
            let expected_pending = construct_stage2_information_pending(
                existing.pending.pending_id.clone(),
                &stored_session,
                &pipeline,
                &stored_fields,
            )?;
            if stored_session != *committed_session || existing.pending != expected_pending {
                return Err(review_error(Stage2ReviewErrorKind::StateConflict));
            }
            if let Some(authority) = execution_authority {
                assert_live_stage2_execution_authority(&mut transaction, authority)?;
            }
            transaction
                .commit()
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
            return Ok(existing);
        }
        let session = transaction
            .query_opt(
                "SELECT resource_id, item_id, source_record_id,
                        source_publication_revision, source_data_revision,
                        source_index_revision, source_stage_id,
                        source_schema_manifest_sha256, classification_catalog_version,
                        classification_id, pipeline_id, pipeline_version,
                        output_schema_manifest_sha256, generation, revision, state, nodes,
                        stage1_fact_context
                 FROM yichen_resource.resource_stage2_sessions
                 WHERE session_id = $1 AND owner_id = $2 FOR UPDATE",
                &[&to_i64(session_id)?, &owner_id],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::NotFound))?;
        let stored_session = parse_full_session(owner_id, session_id, &session)
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        if let Some(authority) = execution_authority {
            assert_live_stage2_execution_authority(&mut transaction, authority)?;
        }
        let pipeline =
            load_frozen_pipeline_in_transaction(&mut transaction, owner_id, &stored_session)?;
        if stored_session.source != *observed_current_source {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        crate::stage2::validate_stage2_session_snapshot(committed_session, &pipeline)
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        let stored_fields = load_pending_fields_in_transaction(&mut transaction, session_id)?;
        if stored_session.state == ResourceStage2SessionState::ReadyForReview {
            // The unlocked probe raced another Ready transition. Roll back the
            // typed lock and let the retry take the common-first idempotent path.
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        crate::stage2::validate_stage2_session_snapshot(&stored_session, &pipeline)
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        if stored_session.revision != expected_session_revision
            || !matches!(
                stored_session.state,
                ResourceStage2SessionState::Running | ResourceStage2SessionState::Paused
            )
            || !same_frozen_session_identity(&stored_session, committed_session)
        {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        let completion_node_id =
            match crate::stage2::next_stage2_runtime_action(&stored_session, &pipeline)
                .map_err(|_| review_error(Stage2ReviewErrorKind::StateConflict))?
            {
                crate::stage2::Stage2RuntimeAction::CommitReadyForReview { completion_node_id } => {
                    completion_node_id
                }
                _ => return Err(review_error(Stage2ReviewErrorKind::StateConflict)),
            };
        let commit_run_id = committed_session
            .nodes
            .iter()
            .find(|node| node.node_id == completion_node_id)
            .and_then(|node| node.writer_run_id.as_deref())
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        let mut derived_session = stored_session.clone();
        crate::stage2::commit_stage2_ready_for_review(
            &mut derived_session,
            &pipeline,
            commit_run_id,
        )
        .map_err(|_| review_error(Stage2ReviewErrorKind::StateConflict))?;
        if derived_session != *committed_session {
            return Err(review_error(Stage2ReviewErrorKind::StateConflict));
        }
        let pending = construct_stage2_information_pending(
            session_id.to_string(),
            committed_session,
            &pipeline,
            &stored_fields,
        )?;
        let pending_json = serde_json::to_value(&pending)
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        let committed_nodes = serde_json::to_value(&committed_session.nodes)
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        let changed = match execution_authority {
            Some(authority) => transaction.execute(
                COMMIT_CLAIMED_STAGE2_READY_REVIEW_SQL,
                &[
                    &to_i64(session_id)?,
                    &owner_id,
                    &committed_nodes,
                    &to_i64(committed_session.revision)?,
                    &to_i64(now_unix_ms)?,
                    &to_i64(expected_session_revision)?,
                    &authority.worker_id,
                    &authority.execution_token,
                    &to_i64(authority.execution_epoch)?,
                ],
            ),
            None => transaction.execute(
                "UPDATE yichen_resource.resource_stage2_sessions
                 SET state = 'ready_for_review', nodes = $3, revision = $4,
                     updated_at_unix_ms = $5
                 WHERE session_id = $1 AND owner_id = $2 AND revision = $6
                   AND state IN ('running', 'paused')",
                &[
                    &to_i64(session_id)?,
                    &owner_id,
                    &committed_nodes,
                    &to_i64(committed_session.revision)?,
                    &to_i64(now_unix_ms)?,
                    &to_i64(expected_session_revision)?,
                ],
            ),
        }
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        if changed != 1 {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        transaction
            .execute(
                "INSERT INTO yichen_resource.resource_stage2_reviews(
                    session_id, owner_id, state, pending_payload, pending_revision,
                    created_at_unix_ms, updated_at_unix_ms
                 ) VALUES ($1, $2, 'pending', $3, $4, $5, $5)",
                &[
                    &to_i64(session_id)?,
                    &owner_id,
                    &pending_json,
                    &to_i64(pending.pending_revision)?,
                    &to_i64(now_unix_ms)?,
                ],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let result = load_review_in_transaction(&mut transaction, session_id)?
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        enqueue_stage2_common_review(
            &mut transaction,
            committed_session,
            &result.pending,
            now_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        Ok(result)
    }

    pub fn save_stage2_review_draft(
        &self,
        owner_id: &str,
        session_id: u64,
        draft: &ResourceStage2InformationReviewDraft,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        self.save_stage2_review_draft_as(
            owner_id,
            session_id,
            draft,
            "system:legacy_stage2_review",
            now_unix_ms,
        )
    }

    pub fn save_stage2_review_draft_as(
        &self,
        owner_id: &str,
        session_id: u64,
        draft: &ResourceStage2InformationReviewDraft,
        actor_id: &str,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        draft
            .validate()
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        if owner_id.is_empty() || actor_id.trim().is_empty() || session_id == 0 || now_unix_ms == 0
        {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        lock_stage2_review_owner_in_transaction(&mut transaction, owner_id)?;
        let (header, review_snapshot, session_snapshot) =
            lock_stage2_common_before_typed(&mut transaction, owner_id, session_id, now_unix_ms)?;
        let header =
            ensure_stage2_legacy_common_claim(&mut transaction, header, actor_id, now_unix_ms)?;
        let (review, session) = lock_and_revalidate_stage2_typed_pair(
            &mut transaction,
            owner_id,
            session_id,
            &review_snapshot,
            &session_snapshot,
        )?;
        if review.state != Stage2ReviewStoredState::Pending
            || session.state != ResourceStage2SessionState::ReadyForReview
            || draft.pending_id != review.pending.pending_id
            || draft.expected_pending_revision != review.pending_revision
            || draft.classification_id != review.pending.classification_id
            || draft.classification_explanation != review.pending.classification_explanation
            || draft.draft_revision != review.draft_revision.saturating_add(1)
        {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        let envelope =
            stage2_common_draft_envelope(&header, &review, draft, actor_id, now_unix_ms)?;
        save_resource_review_draft_in_transaction(&mut transaction, owner_id, &envelope)
            .map_err(map_common_review_error)?;
        let result = load_review_in_transaction(&mut transaction, session_id)?
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        transaction
            .commit()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        Ok(result)
    }

    /// Merges one edited cell while holding the typed review row lock. The
    /// caller never supplies or sees a revision; ordering is owned here.
    #[allow(clippy::too_many_arguments)]
    pub fn save_stage2_review_cell_as(
        &self,
        owner_id: &str,
        session_id: u64,
        field_id: &str,
        decision: &ResourceStage2InformationReviewFieldDecision,
        replacement_sources: &[Stage2ReviewReplacementSource],
        actor_id: &str,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        if owner_id.trim().is_empty()
            || actor_id.trim().is_empty()
            || field_id.trim().is_empty()
            || decision.field_id != field_id
            || !decision.replacement_source_refs.is_empty()
            || (decision.decision != ResourceStage2ReviewDecisionKind::Replace
                && !replacement_sources.is_empty())
            || replacement_sources.len() > 64
            || session_id == 0
            || now_unix_ms == 0
        {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        lock_stage2_review_owner_in_transaction(&mut transaction, owner_id)?;
        let (header, review_snapshot, session_snapshot) =
            lock_stage2_common_before_typed(&mut transaction, owner_id, session_id, now_unix_ms)?;
        let header =
            ensure_stage2_legacy_common_claim(&mut transaction, header, actor_id, now_unix_ms)?;
        let (review, session) = lock_and_revalidate_stage2_typed_pair(
            &mut transaction,
            owner_id,
            session_id,
            &review_snapshot,
            &session_snapshot,
        )?;
        if review.state != Stage2ReviewStoredState::Pending
            || session.state != ResourceStage2SessionState::ReadyForReview
            || !review
                .pending
                .fields
                .iter()
                .any(|field| field.field_id == field_id)
        {
            return Err(review_error(Stage2ReviewErrorKind::StateConflict));
        }
        let mut replacement_refs = Vec::with_capacity(replacement_sources.len());
        let mut seen_urls = BTreeSet::new();
        for source in replacement_sources {
            let url = source.url.trim();
            if !resource_stage2_review_source_url_is_valid(url)
                || !seen_urls.insert(url)
                || source.title.as_deref().is_some_and(|title| {
                    title.trim().is_empty()
                        || title.trim() != title
                        || title.len() > 512
                        || title.chars().any(char::is_control)
                })
            {
                return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
            }
            let content = serde_json::json!({
                "url": source.url,
                "title": source.title,
            });
            let artifact_id = match transaction
                .query_opt(
                    "SELECT artifact_id
                     FROM yichen_resource.resource_stage2_pending_artifacts
                     WHERE session_id = $1
                       AND media_type = 'application/vnd.yichen.source+json'
                       AND content = $2
                     ORDER BY artifact_id LIMIT 1",
                    &[&to_i64(session_id)?, &content],
                )
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?
            {
                Some(row) => from_i64(row.get(0))?,
                None => {
                    let writer_run_id = format!("review:{session_id}");
                    let row = transaction
                        .query_one(
                            "INSERT INTO yichen_resource.resource_stage2_pending_artifacts(
                                session_id, writer_run_id, media_type, content,
                                created_at_unix_ms
                             ) VALUES ($1, $2, 'application/vnd.yichen.source+json', $3, $4)
                             RETURNING artifact_id",
                            &[
                                &to_i64(session_id)?,
                                &writer_run_id,
                                &content,
                                &to_i64(now_unix_ms)?,
                            ],
                        )
                        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
                    from_i64(row.get(0))?
                }
            };
            replacement_refs.push(artifact_id.to_string());
        }
        let mut draft = construct_stage2_complete_review_draft(&review)?;
        let stored = draft
            .field_decisions
            .iter_mut()
            .find(|stored| stored.field_id == field_id)
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        *stored = decision.clone();
        stored.replacement_source_refs = replacement_refs;
        draft
            .validate()
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        let envelope =
            stage2_common_draft_envelope(&header, &review, &draft, actor_id, now_unix_ms)?;
        save_resource_review_draft_in_transaction(&mut transaction, owner_id, &envelope)
            .map_err(map_common_review_error)?;
        let result = load_review_in_transaction(&mut transaction, session_id)?
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        transaction
            .commit()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        Ok(result)
    }

    pub fn begin_stage2_review_publication(
        &self,
        owner_id: &str,
        session_id: u64,
        publishing: &ResourceStage2InformationPublishing,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        self.begin_stage2_review_publication_as(
            owner_id,
            session_id,
            publishing,
            "system:stage2_publisher",
            now_unix_ms,
        )
    }

    pub fn begin_stage2_review_publication_as(
        &self,
        owner_id: &str,
        session_id: u64,
        publishing: &ResourceStage2InformationPublishing,
        actor_id: &str,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        self.begin_stage2_review_publication_inner(
            owner_id,
            session_id,
            publishing,
            actor_id,
            None,
            now_unix_ms,
        )
    }

    pub fn begin_stage2_review_publication_with_review_fence(
        &self,
        owner_id: &str,
        session_id: u64,
        publishing: &ResourceStage2InformationPublishing,
        actor_id: &str,
        fence: Stage2ReviewPublishFence,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        self.begin_stage2_review_publication_inner(
            owner_id,
            session_id,
            publishing,
            actor_id,
            Some(fence),
            now_unix_ms,
        )
    }

    fn begin_stage2_review_publication_inner(
        &self,
        owner_id: &str,
        session_id: u64,
        publishing: &ResourceStage2InformationPublishing,
        actor_id: &str,
        fence: Option<Stage2ReviewPublishFence>,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        publishing
            .validate()
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        if owner_id.is_empty()
            || actor_id.trim().is_empty()
            || session_id == 0
            || now_unix_ms == 0
            || now_unix_ms < publishing.started_at_unix_ms
        {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        let payload = serde_json::to_value(publishing)
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        lock_stage2_review_owner_in_transaction(&mut transaction, owner_id)?;
        let (header, review_snapshot, session_snapshot) =
            lock_stage2_common_before_typed(&mut transaction, owner_id, session_id, now_unix_ms)?;
        let claim_preparation =
            stage2_publication_claim_preparation(&header, actor_id, now_unix_ms, fence)?;
        let _header = match claim_preparation {
            Stage2PublicationClaimPreparation::Acquire => {
                ensure_stage2_legacy_common_claim(&mut transaction, header, actor_id, now_unix_ms)?
            }
            Stage2PublicationClaimPreparation::KeepExisting
            | Stage2PublicationClaimPreparation::RequireExisting => header,
        };
        let (review, session) = lock_and_revalidate_stage2_typed_pair(
            &mut transaction,
            owner_id,
            session_id,
            &review_snapshot,
            &session_snapshot,
        )?;
        if review.state == Stage2ReviewStoredState::Publishing {
            if review.publishing.as_ref() != Some(publishing) {
                return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
            }
            begin_stage2_common_publication(
                &mut transaction,
                &session,
                &review.pending,
                publishing,
                actor_id,
                fence,
                review.draft_revision,
                now_unix_ms,
            )?;
            load_stage2_publication_artifact_candidates_in_transaction(
                &mut transaction,
                owner_id,
                publishing,
            )?;
            prepare_stage2_publication_pair_in_transaction(&mut transaction, publishing)?;
            transaction
                .commit()
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
            return Ok(review);
        }
        if review.state != Stage2ReviewStoredState::Pending {
            return Err(review_error(Stage2ReviewErrorKind::StateConflict));
        }
        let claim = &publishing.claim;
        if session.state != ResourceStage2SessionState::ReadyForReview
            || claim.owner_id != owner_id
            || claim.resource_id != session.resource_id
            || claim.item_id != session.item_id
            || claim.session_id != session.session_id
            || claim.pending_id != review.pending.pending_id
            || claim.pending_revision != review.pending_revision
            || claim.source != session.source
            || claim.output_manifest_sha256 != session.output_schema_manifest_sha256
            || claim.stage_id != crate::stage2::RESOURCE_STAGE2_PUBLICATION_STAGE_ID
        {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        let draft = review
            .draft
            .as_ref()
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StateConflict))?;
        if draft.draft_revision != review.draft_revision {
            return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
        }
        let fields = load_pending_fields_in_transaction(&mut transaction, session_id)?;
        let accepted = construct_stage2_accepted_review(
            &review.pending,
            &fields,
            draft,
            publishing.accepted.accepted_at_unix_ms,
        )?;
        if accepted != publishing.accepted {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        load_stage2_publication_artifact_candidates_in_transaction(
            &mut transaction,
            owner_id,
            publishing,
        )?;
        begin_stage2_common_publication(
            &mut transaction,
            &session,
            &review.pending,
            publishing,
            actor_id,
            fence,
            review.draft_revision,
            now_unix_ms,
        )?;
        prepare_stage2_publication_pair_in_transaction(&mut transaction, publishing)?;
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.resource_stage2_reviews
                 SET state = 'publishing', publishing_payload = $4,
                     updated_at_unix_ms = $5
                 WHERE session_id = $1 AND owner_id = $2 AND state = 'pending'
                   AND pending_revision = $3
                   AND pending_payload ->> 'pending_id' = $6",
                &[
                    &to_i64(session_id)?,
                    &owner_id,
                    &to_i64(claim.pending_revision)?,
                    &payload,
                    &to_i64(now_unix_ms)?,
                    &claim.pending_id,
                ],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        if changed != 1 {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        let result = load_review_in_transaction(&mut transaction, session_id)?
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        transaction
            .commit()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        Ok(result)
    }

    pub fn close_stage2_review(
        &self,
        owner_id: &str,
        session_id: u64,
        closure: &ResourceStage2ReviewClosureReceipt,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        self.close_stage2_review_as(
            owner_id,
            session_id,
            closure,
            "system:stage2_reviewer",
            "stage2_rejected",
            now_unix_ms,
        )
    }

    pub fn close_stage2_review_as(
        &self,
        owner_id: &str,
        session_id: u64,
        closure: &ResourceStage2ReviewClosureReceipt,
        actor_id: &str,
        reason_code: &str,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        self.close_stage2_review_inner(
            owner_id,
            session_id,
            closure,
            actor_id,
            reason_code,
            None,
            now_unix_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn close_stage2_review_with_review_fence(
        &self,
        owner_id: &str,
        session_id: u64,
        closure: &ResourceStage2ReviewClosureReceipt,
        actor_id: &str,
        reason_code: &str,
        fence: Stage2ReviewCloseFence,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        self.close_stage2_review_inner(
            owner_id,
            session_id,
            closure,
            actor_id,
            reason_code,
            Some(fence),
            now_unix_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn close_stage2_review_inner(
        &self,
        owner_id: &str,
        session_id: u64,
        closure: &ResourceStage2ReviewClosureReceipt,
        actor_id: &str,
        reason_code: &str,
        fence: Option<Stage2ReviewCloseFence>,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        closure
            .validate()
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        validate_legacy_review_close_kind(closure.kind)?;
        if owner_id.is_empty() || session_id == 0 || now_unix_ms == 0 {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        let payload = serde_json::to_value(closure)
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        lock_stage2_review_owner_in_transaction(&mut transaction, owner_id)?;
        let (header, review_snapshot, session_snapshot) =
            lock_stage2_common_before_typed(&mut transaction, owner_id, session_id, now_unix_ms)?;
        if fence.is_none() {
            ensure_stage2_legacy_common_claim(&mut transaction, header, actor_id, now_unix_ms)?;
        }
        let (_review, _session) = lock_and_revalidate_stage2_typed_pair(
            &mut transaction,
            owner_id,
            session_id,
            &review_snapshot,
            &session_snapshot,
        )?;
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.resource_stage2_reviews
                 SET state = 'rejected', closure_payload = $4, updated_at_unix_ms = $5
                 WHERE session_id = $1 AND owner_id = $2 AND state = 'pending'
                   AND pending_revision = $3
                   AND pending_payload ->> 'pending_id' = $6",
                &[
                    &to_i64(session_id)?,
                    &owner_id,
                    &to_i64(closure.expected_pending_revision)?,
                    &payload,
                    &to_i64(now_unix_ms)?,
                    &closure.pending_id,
                ],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        if changed != 1 {
            let existing = transaction
                .query_opt(
                    "SELECT state, closure_payload
                     FROM yichen_resource.resource_stage2_reviews
                     WHERE session_id = $1 AND owner_id = $2",
                    &[&to_i64(session_id)?, &owner_id],
                )
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
            let same = existing
                .map(|row| {
                    row.get::<_, String>(0) == "rejected"
                        && row.get::<_, Option<Value>>(1) == Some(payload.clone())
                })
                .unwrap_or(false);
            if !same {
                return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
            }
        }
        close_stage2_common_review(
            &mut transaction,
            owner_id,
            session_id,
            closure,
            None,
            actor_id,
            reason_code,
            fence,
        )?;
        let result = load_review_in_transaction(&mut transaction, session_id)?
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        transaction
            .commit()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        Ok(result)
    }

    /// Returns one review unit and creates its replacement generation in one
    /// transaction. The deterministic key is plain text and scoped by owner;
    /// the generated session identity remains the database's monotonic ID.
    pub fn return_stage2_review_to_new_generation(
        &self,
        owner_id: &str,
        session_id: u64,
        closure: &ResourceStage2ReviewClosureReceipt,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewReturnResult, Stage2ReviewError> {
        self.return_stage2_review_to_new_generation_as(
            owner_id,
            session_id,
            closure,
            "system:stage2_reviewer",
            "stage2_returned",
            now_unix_ms,
        )
    }

    pub fn return_stage2_review_to_new_generation_as(
        &self,
        owner_id: &str,
        session_id: u64,
        closure: &ResourceStage2ReviewClosureReceipt,
        actor_id: &str,
        reason_code: &str,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewReturnResult, Stage2ReviewError> {
        self.return_stage2_review_to_new_generation_inner(
            owner_id,
            session_id,
            closure,
            actor_id,
            reason_code,
            None,
            now_unix_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn return_stage2_review_to_new_generation_with_review_fence(
        &self,
        owner_id: &str,
        session_id: u64,
        closure: &ResourceStage2ReviewClosureReceipt,
        actor_id: &str,
        reason_code: &str,
        fence: Stage2ReviewCloseFence,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewReturnResult, Stage2ReviewError> {
        self.return_stage2_review_to_new_generation_inner(
            owner_id,
            session_id,
            closure,
            actor_id,
            reason_code,
            Some(fence),
            now_unix_ms,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn return_stage2_review_to_new_generation_inner(
        &self,
        owner_id: &str,
        session_id: u64,
        closure: &ResourceStage2ReviewClosureReceipt,
        actor_id: &str,
        reason_code: &str,
        fence: Option<Stage2ReviewCloseFence>,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewReturnResult, Stage2ReviewError> {
        closure
            .validate()
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        if owner_id.is_empty()
            || session_id == 0
            || now_unix_ms == 0
            || closure.kind != ResourceStage2ReviewClosureKind::Returned
        {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        let idempotency_key = stage2_return_idempotency_key(session_id, closure.closure_revision);
        let closure_payload = serde_json::to_value(closure)
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        lock_stage2_review_owner_in_transaction(&mut transaction, owner_id)?;
        let (header, review_snapshot, session_snapshot) =
            lock_stage2_common_before_typed(&mut transaction, owner_id, session_id, now_unix_ms)?;
        if fence.is_none() {
            ensure_stage2_legacy_common_claim(&mut transaction, header, actor_id, now_unix_ms)?;
        }
        let (review, stored_session) = lock_and_revalidate_stage2_typed_pair(
            &mut transaction,
            owner_id,
            session_id,
            &review_snapshot,
            &session_snapshot,
        )?;
        let pipeline =
            load_frozen_pipeline_in_transaction(&mut transaction, owner_id, &stored_session)?;
        if review.state == Stage2ReviewStoredState::Returned {
            if review.closure.as_ref() != Some(closure)
                || stored_session.state != ResourceStage2SessionState::Frozen
            {
                return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
            }
            let replacement_session =
                load_return_replacement_for_update(&mut transaction, owner_id, &idempotency_key)?
                    .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
            validate_existing_return_replacement(&stored_session, &replacement_session, &pipeline)?;
            close_stage2_common_review(
                &mut transaction,
                owner_id,
                session_id,
                closure,
                Some(replacement_session.session_id.clone()),
                actor_id,
                reason_code,
                fence,
            )?;
            transaction
                .commit()
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
            return Ok(Stage2ReviewReturnResult {
                closed_review: review,
                frozen_session: stored_session,
                replacement_session,
            });
        }
        if review.state != Stage2ReviewStoredState::Pending
            || review.pending.pending_id != closure.pending_id
            || review.pending_revision != closure.expected_pending_revision
            || stored_session.state != ResourceStage2SessionState::ReadyForReview
        {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        if load_return_replacement_for_update(&mut transaction, owner_id, &idempotency_key)?
            .is_some()
        {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        let transition =
            prepare_stage2_return_transition("stage2-return-preview", &stored_session, &pipeline)?;
        to_i64(transition.replacement_session.generation)?;
        let replacement_nodes = serde_json::to_value(&transition.replacement_session.nodes)
            .map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))?;

        let closed = transaction
            .execute(
                STAGE2_RETURN_CLOSE_REVIEW_SQL,
                &[
                    &to_i64(session_id)?,
                    &owner_id,
                    &to_i64(closure.expected_pending_revision)?,
                    &closure_payload,
                    &to_i64(now_unix_ms)?,
                    &closure.pending_id,
                ],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        if closed != 1 {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        let frozen = transaction
            .execute(
                STAGE2_RETURN_FREEZE_SESSION_SQL,
                &[
                    &to_i64(session_id)?,
                    &owner_id,
                    &to_i64(stored_session.revision)?,
                    &to_i64(now_unix_ms)?,
                ],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        if frozen != 1 {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        let persisted_frozen_session =
            load_session_for_update(&mut transaction, session_id, owner_id)?
                .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        if persisted_frozen_session != transition.frozen_session {
            return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
        }
        let replacement_row = transaction
            .query_opt(
                STAGE2_RETURN_CREATE_SESSION_SQL,
                &[
                    &to_i64(session_id)?,
                    &owner_id,
                    &to_i64(transition.frozen_session.revision)?,
                    &replacement_nodes,
                    &idempotency_key,
                    &to_i64(now_unix_ms)?,
                ],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::RevisionConflict))?;
        let replacement_session_id = from_i64(replacement_row.get(0))?;
        let replacement_session =
            load_session_for_update(&mut transaction, replacement_session_id, owner_id)?
                .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        let mut expected_replacement = transition.replacement_session;
        expected_replacement.session_id = replacement_session_id.to_string();
        if replacement_session != expected_replacement {
            return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
        }
        close_stage2_common_review(
            &mut transaction,
            owner_id,
            session_id,
            closure,
            Some(replacement_session.session_id.clone()),
            actor_id,
            reason_code,
            fence,
        )?;
        let closed_review = load_review_in_transaction(&mut transaction, session_id)?
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        transaction
            .commit()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        Ok(Stage2ReviewReturnResult {
            closed_review,
            frozen_session: persisted_frozen_session,
            replacement_session,
        })
    }

    pub fn finish_stage2_review_publication(
        &self,
        owner_id: &str,
        session_id: u64,
        publication_id: &str,
        now_unix_ms: u64,
    ) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
        if owner_id.is_empty() || session_id == 0 || publication_id.is_empty() || now_unix_ms == 0 {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        lock_stage2_review_owner_in_transaction(&mut transaction, owner_id)?;
        let (header, review_snapshot, session_snapshot) =
            lock_stage2_common_before_typed(&mut transaction, owner_id, session_id, now_unix_ms)?;
        let (review, session) = lock_and_revalidate_stage2_typed_pair(
            &mut transaction,
            owner_id,
            session_id,
            &review_snapshot,
            &session_snapshot,
        )?;
        if !matches!(
            review.state,
            Stage2ReviewStoredState::Publishing | Stage2ReviewStoredState::Published
        ) {
            return Err(review_error(Stage2ReviewErrorKind::StateConflict));
        }
        let publishing = review
            .publishing
            .as_ref()
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        if publishing.publication_id != publication_id {
            return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
        }
        if header.state == ResourceReviewState::Pending {
            ensure_stage2_legacy_common_claim(
                &mut transaction,
                header,
                "system:stage2_publisher",
                now_unix_ms,
            )?;
            begin_stage2_common_publication(
                &mut transaction,
                &session,
                &review.pending,
                publishing,
                "system:stage2_publisher",
                None,
                review.draft_revision,
                now_unix_ms,
            )?;
        }
        if review.state == Stage2ReviewStoredState::Published {
            let receipt = review
                .receipt
                .as_ref()
                .filter(|receipt| receipt.publication_id == publication_id)
                .ok_or_else(|| review_error(Stage2ReviewErrorKind::StateConflict))?;
            if finish_stage2_common_publication(
                &mut transaction,
                &session,
                &review.pending,
                publishing,
                receipt,
            )? == Stage2CommonPublicationDisposition::IntegrityBlocked
            {
                transaction
                    .commit()
                    .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
                return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
            }
            transaction
                .commit()
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
            return Ok(review);
        }
        let claim = &publishing.claim;
        let pair = transaction
            .query_opt(
                "SELECT canonical_content_sha256, expected_source_revision,
                        data_digest, index_digest, ycr_document_revision,
                        catalog_revision
                 FROM yichen_resource.resource_index_publication_pairs
                 WHERE owner_id = $1 AND record_id = $2
                   AND publication_revision = $3 AND resource_id = $4
                   AND item_id = $5 AND stage_id = $6
                   AND schema_manifest_sha256 = $7 AND state = 'verified'",
                &[
                    &claim.owner_id,
                    &claim.record_id,
                    &to_i64(claim.publication_revision)?,
                    &to_i64(claim.resource_id)?,
                    &claim.item_id,
                    &claim.stage_id,
                    &claim.output_manifest_sha256,
                ],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StateConflict))?;
        let canonical_content_sha256: String = pair.get(0);
        let expected_source_revision = from_i64(pair.get(1))?;
        let data_digest: Option<String> = pair.get(2);
        let index_digest: Option<String> = pair.get(3);
        let ycr_document_revision: Option<i64> = pair.get(4);
        let catalog_revision: Option<i64> = pair.get(5);
        if canonical_content_sha256 != claim.canonical_content_sha256
            || expected_source_revision != claim.expected_source_revision
            || data_digest.as_deref() != Some(claim.data_digest.as_str())
            || index_digest.as_deref() != Some(claim.index_digest.as_str())
        {
            return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
        }
        let receipt = ResourceStage2InformationPublicationReceipt {
            pending_id: claim.pending_id.clone(),
            publication_id: publishing.publication_id.clone(),
            record_id: claim.record_id.clone(),
            publication_revision: claim.publication_revision,
            data_digest: claim.data_digest.clone(),
            index_digest: claim.index_digest.clone(),
            ycr_document_revision: from_i64(
                ycr_document_revision
                    .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?,
            )?,
            catalog_revision: from_i64(
                catalog_revision
                    .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?,
            )?,
            completed_at_unix_ms: now_unix_ms,
        };
        receipt
            .validate()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        if finish_stage2_common_publication(
            &mut transaction,
            &session,
            &review.pending,
            publishing,
            &receipt,
        )? == Stage2CommonPublicationDisposition::IntegrityBlocked
        {
            transaction
                .commit()
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
            return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
        }
        let payload = serde_json::to_value(&receipt)
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.resource_stage2_reviews
                 SET state = 'published', receipt_payload = $4, updated_at_unix_ms = $5
                 WHERE session_id = $1 AND owner_id = $2 AND state = 'publishing'
                   AND publishing_payload ->> 'publication_id' = $3
                   AND pending_payload ->> 'pending_id' = $6",
                &[
                    &to_i64(session_id)?,
                    &owner_id,
                    &publishing.publication_id,
                    &payload,
                    &to_i64(now_unix_ms)?,
                    &receipt.pending_id,
                ],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        if changed != 1 {
            return Err(review_error(Stage2ReviewErrorKind::StateConflict));
        }
        let result = load_review_in_transaction(&mut transaction, session_id)?
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        transaction
            .commit()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        Ok(result)
    }

    pub fn load_stage2_review(
        &self,
        owner_id: &str,
        session_id: u64,
    ) -> Result<Option<Stage2ReviewRecord>, Stage2ReviewError> {
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let row = client
            .query_opt(
                "SELECT review_id, session_id, owner_id, state, pending_payload,
                        pending_revision, draft_payload, draft_revision,
                        publishing_payload, receipt_payload, closure_payload
                 FROM yichen_resource.resource_stage2_reviews
                 WHERE session_id = $1 AND owner_id = $2",
                &[&to_i64(session_id)?, &owner_id],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        row.as_ref().map(parse_review_row).transpose()
    }

    /// Lightweight typed-only gate for the resource-manager information entry.
    pub fn count_actionable_stage2_reviews(
        &self,
        owner_id: &str,
    ) -> Result<u64, Stage2ReviewError> {
        if owner_id.trim().is_empty() {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let count = client
            .query_one(
                "SELECT COUNT(*)
                 FROM yichen_resource.resource_stage2_reviews
                 WHERE owner_id = $1 AND state IN ('pending', 'publishing')",
                &[&owner_id],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?
            .get::<_, i64>(0);
        from_nonnegative_i64(count)
    }

    pub fn list_stage2_review_sheet(
        &self,
        owner_id: &str,
        limit: u16,
    ) -> Result<Stage2ReviewSheetPage, Stage2ReviewError> {
        if owner_id.trim().is_empty() || limit == 0 || limit > 1_000 {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let fetch_limit = i64::from(limit) + 1;
        let mut rows = client
            .query(
                "SELECT review_id, session_id, owner_id, state, pending_payload,
                        pending_revision, draft_payload, draft_revision,
                        publishing_payload, receipt_payload, closure_payload
                 FROM yichen_resource.resource_stage2_reviews
                 WHERE owner_id = $1 AND state IN ('pending', 'publishing')
                 ORDER BY review_id LIMIT $2",
                &[&owner_id, &fetch_limit],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let truncated = rows.len() > usize::from(limit);
        rows.truncate(usize::from(limit));
        let session_ids = rows
            .iter()
            .map(|row| row.get::<_, i64>(1))
            .collect::<Vec<_>>();
        let session_rows = if session_ids.is_empty() {
            Vec::new()
        } else {
            client
                .query(
                    "SELECT resource_id, item_id, source_record_id,
                            source_publication_revision, source_data_revision,
                            source_index_revision, source_stage_id,
                            source_schema_manifest_sha256, classification_catalog_version,
                            classification_id, pipeline_id, pipeline_version,
                            output_schema_manifest_sha256, generation, revision, state, nodes,
                            stage1_fact_context, session_id
                     FROM yichen_resource.resource_stage2_sessions
                     WHERE owner_id = $1 AND session_id = ANY($2::bigint[])",
                    &[&owner_id, &session_ids],
                )
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?
        };
        let mut sessions = BTreeMap::new();
        for row in &session_rows {
            let session_id = from_i64(row.get(18))?;
            let resource_id = from_i64(row.get(0))?;
            let item_id = row.get::<_, String>(1);
            let parsed = parse_full_session(owner_id, session_id, row).ok();
            sessions.insert(session_id, (resource_id, item_id, parsed));
        }
        let mut source_requests = BTreeSet::new();
        for row in &rows {
            let session_id = from_i64(row.get(1))?;
            let Ok(review) = parse_review_row(row) else {
                continue;
            };
            for field in &review.pending.fields {
                for source_ref in &field.candidate_source_refs {
                    source_requests.insert((
                        session_id,
                        field.field_id.clone(),
                        source_ref.clone(),
                    ));
                }
            }
            if let Some(draft) = &review.draft {
                for decision in &draft.field_decisions {
                    for source_ref in &decision.replacement_source_refs {
                        source_requests.insert((
                            session_id,
                            decision.field_id.clone(),
                            source_ref.clone(),
                        ));
                    }
                }
            }
        }
        let artifact_ids = source_requests
            .iter()
            .filter_map(|(_, _, source_ref)| {
                source_ref
                    .parse::<u64>()
                    .ok()
                    .filter(|value| *value > 0 && value.to_string() == source_ref.as_str())
                    .and_then(|value| i64::try_from(value).ok())
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let artifact_rows = if artifact_ids.is_empty() {
            Vec::new()
        } else {
            client
                .query(
                    "SELECT artifact.session_id, artifact.artifact_id,
                            artifact.media_type, artifact.content
                     FROM yichen_resource.resource_stage2_pending_artifacts artifact
                     INNER JOIN yichen_resource.resource_stage2_sessions session
                        ON session.session_id = artifact.session_id
                     WHERE session.owner_id = $1
                       AND artifact.artifact_id = ANY($2::bigint[])",
                    &[&owner_id, &artifact_ids],
                )
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?
        };
        let mut artifacts = BTreeMap::new();
        for row in artifact_rows {
            let session_id = from_i64(row.get(0))?;
            let artifact_id = from_i64(row.get(1))?;
            artifacts.insert(
                (session_id, artifact_id.to_string()),
                (row.get::<_, String>(2), row.get::<_, Value>(3)),
            );
        }
        let mut sources_by_session: BTreeMap<u64, Vec<Stage2ReviewSheetSource>> = BTreeMap::new();
        for (session_id, field_id, source_ref) in source_requests {
            let resolved = artifacts.get(&(session_id, source_ref.clone()));
            let (url, title, error_code) = match resolved {
                Some((media_type, content))
                    if media_type == "application/vnd.yichen.source+json" =>
                {
                    let url = content.get("url").and_then(Value::as_str);
                    let title = content.get("title").and_then(Value::as_str);
                    if url.is_some_and(resource_stage2_review_source_url_is_valid) {
                        (url.map(str::to_owned), title.map(str::to_owned), None)
                    } else {
                        (
                            None,
                            None,
                            Some("resource.stage2.source_artifact_invalid".to_owned()),
                        )
                    }
                }
                Some(_) => (
                    None,
                    None,
                    Some("resource.stage2.source_artifact_invalid".to_owned()),
                ),
                None => (
                    None,
                    None,
                    Some("resource.stage2.source_artifact_missing".to_owned()),
                ),
            };
            sources_by_session
                .entry(session_id)
                .or_default()
                .push(Stage2ReviewSheetSource {
                    field_id,
                    source_ref,
                    url,
                    title,
                    error_code,
                });
        }
        let mut result = Vec::with_capacity(rows.len());
        for row in &rows {
            let session_id = from_i64(row.get(1))?;
            let review = parse_review_row(row).ok();
            let mut system_error_codes = Vec::new();
            if review.is_none() {
                system_error_codes.push("resource.stage2.review_integrity_failed".to_owned());
            }
            let (resource_id, item_id, session) = match sessions.remove(&session_id) {
                Some((resource_id, item_id, session)) => {
                    if session.is_none() {
                        system_error_codes
                            .push("resource.stage2.session_integrity_failed".to_owned());
                    }
                    (resource_id, item_id, session)
                }
                None => {
                    system_error_codes.push("resource.stage2.session_missing".to_owned());
                    (0, format!("missing-session-{session_id}"), None)
                }
            };
            result.push(Stage2ReviewSheetRecord {
                session_id,
                resource_id,
                item_id,
                review,
                session,
                sources: sources_by_session.remove(&session_id).unwrap_or_default(),
                system_error_codes,
            });
        }
        Ok(Stage2ReviewSheetPage {
            rows: result,
            truncated,
        })
    }

    pub fn list_stage2_reviews(
        &self,
        owner_id: &str,
        state: Option<Stage2ReviewStoredState>,
        limit: u16,
    ) -> Result<Vec<Stage2ReviewRecord>, Stage2ReviewError> {
        if owner_id.is_empty() || limit == 0 || limit > 200 {
            return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
        }
        let state = state.map(review_state).map(str::to_owned);
        let mut client = self
            .client()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        let rows = client
            .query(
                "SELECT review_id, session_id, owner_id, state, pending_payload,
                        pending_revision, draft_payload, draft_revision,
                        publishing_payload, receipt_payload, closure_payload
                 FROM yichen_resource.resource_stage2_reviews
                 WHERE owner_id = $1 AND ($2::text IS NULL OR state = $2)
                 ORDER BY review_id LIMIT $3",
                &[&owner_id, &state, &i64::from(limit)],
            )
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
        rows.iter().map(parse_review_row).collect()
    }
}

fn assert_live_stage2_execution_authority(
    transaction: &mut postgres::Transaction<'_>,
    authority: &Stage2ExecutionAuthority,
) -> Result<(), Stage2ReviewError> {
    let current = transaction
        .query_opt(
            ASSERT_LIVE_STAGE2_EXECUTION_AUTHORITY_SQL,
            &[
                &to_i64(authority.session_id)?,
                &authority.owner_id,
                &authority.worker_id,
                &authority.execution_token,
                &to_i64(authority.execution_epoch)?,
            ],
        )
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?
        .is_some();
    if !current {
        return Err(review_error(Stage2ReviewErrorKind::RevisionConflict));
    }
    Ok(())
}

const fn review_state(state: Stage2ReviewStoredState) -> &'static str {
    match state {
        Stage2ReviewStoredState::Pending => "pending",
        Stage2ReviewStoredState::Publishing => "publishing",
        Stage2ReviewStoredState::Published => "published",
        Stage2ReviewStoredState::Returned => "returned",
        Stage2ReviewStoredState::Rejected => "rejected",
        Stage2ReviewStoredState::Stale => "stale",
    }
}

fn same_frozen_session_identity(
    stored: &ResourceStage2Session,
    committed: &ResourceStage2Session,
) -> bool {
    stored.session_id == committed.session_id
        && stored.owner_id == committed.owner_id
        && stored.resource_id == committed.resource_id
        && stored.item_id == committed.item_id
        && stored.source == committed.source
        && stored.source_schema_manifest_sha256 == committed.source_schema_manifest_sha256
        && stored.stage1_fact_context == committed.stage1_fact_context
        && stored.classification_catalog_version == committed.classification_catalog_version
        && stored.classification_id == committed.classification_id
        && stored.pipeline_id == committed.pipeline_id
        && stored.pipeline_version == committed.pipeline_version
        && stored.output_schema_manifest_sha256 == committed.output_schema_manifest_sha256
        && stored.generation == committed.generation
}

fn load_session_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    session_id: u64,
    owner_id: &str,
) -> Result<Option<ResourceStage2Session>, Stage2ReviewError> {
    let row = transaction
        .query_opt(
            "SELECT resource_id, item_id, source_record_id,
                    source_publication_revision, source_data_revision,
                    source_index_revision, source_stage_id,
                    source_schema_manifest_sha256, classification_catalog_version,
                    classification_id, pipeline_id, pipeline_version,
                    output_schema_manifest_sha256, generation, revision, state, nodes,
                    stage1_fact_context
             FROM yichen_resource.resource_stage2_sessions
             WHERE session_id = $1 AND owner_id = $2",
            &[&to_i64(session_id)?, &owner_id],
        )
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
    row.as_ref()
        .map(|row| {
            parse_full_session(owner_id, session_id, row)
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))
        })
        .transpose()
}

fn load_session_for_update(
    transaction: &mut postgres::Transaction<'_>,
    session_id: u64,
    owner_id: &str,
) -> Result<Option<ResourceStage2Session>, Stage2ReviewError> {
    let row = transaction
        .query_opt(
            "SELECT resource_id, item_id, source_record_id,
                    source_publication_revision, source_data_revision,
                    source_index_revision, source_stage_id,
                    source_schema_manifest_sha256, classification_catalog_version,
                    classification_id, pipeline_id, pipeline_version,
                    output_schema_manifest_sha256, generation, revision, state, nodes,
                    stage1_fact_context
             FROM yichen_resource.resource_stage2_sessions
             WHERE session_id = $1 AND owner_id = $2 FOR UPDATE",
            &[&to_i64(session_id)?, &owner_id],
        )
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
    row.as_ref()
        .map(|row| {
            parse_full_session(owner_id, session_id, row)
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))
        })
        .transpose()
}

fn load_return_replacement_for_update(
    transaction: &mut postgres::Transaction<'_>,
    owner_id: &str,
    idempotency_key: &str,
) -> Result<Option<ResourceStage2Session>, Stage2ReviewError> {
    let row = transaction
        .query_opt(
            "SELECT session_id
             FROM yichen_resource.resource_stage2_sessions
             WHERE owner_id = $1 AND idempotency_key = $2 FOR UPDATE",
            &[&owner_id, &idempotency_key],
        )
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let session_id = from_i64(row.get(0))?;
    load_session_for_update(transaction, session_id, owner_id)
}

fn validate_existing_return_replacement(
    frozen_session: &ResourceStage2Session,
    replacement_session: &ResourceStage2Session,
    pipeline: &ResourceStage2PipelineVersion,
) -> Result<(), Stage2ReviewError> {
    if frozen_session.state != ResourceStage2SessionState::Frozen {
        return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
    }
    let resolved = resolved_pipeline_for_session(frozen_session, pipeline)?;
    let expected = crate::stage2::prepare_next_stage2_generation(
        &replacement_session.session_id,
        frozen_session,
        &resolved,
    )
    .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
    if expected != *replacement_session {
        return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
    }
    Ok(())
}

fn load_frozen_pipeline_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    owner_id: &str,
    session: &ResourceStage2Session,
) -> Result<ResourceStage2PipelineVersion, Stage2ReviewError> {
    let row = transaction
        .query_opt(
            "SELECT payload
             FROM yichen_resource.resource_stage2_aggregates
             WHERE owner_id = $1 AND aggregate_kind = 'pipeline_catalog'
             FOR SHARE",
            &[&owner_id],
        )
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?
        .ok_or_else(|| review_error(Stage2ReviewErrorKind::NotFound))?;
    let catalog: ResourceStage2PipelineCatalogAggregate = serde_json::from_value(row.get(0))
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
    catalog
        .validate()
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
    let pipeline = catalog
        .pipelines
        .iter()
        .find(|entry| entry.pipeline_id == session.pipeline_id)
        .and_then(|entry| {
            entry
                .versions
                .iter()
                .find(|version| version.version == session.pipeline_version)
        })
        .cloned()
        .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
    pipeline
        .validate()
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
    if pipeline.output_schema_manifest_sha256 == session.output_schema_manifest_sha256 {
        return Ok(pipeline);
    }
    let effective = crate::stage2::materialize_stage2_pipeline_for_stage1(
        &pipeline,
        &ResourceIndexClassificationDefinition {
            classification_id: session
                .stage1_fact_context
                .resolved_classification
                .classification_id
                .clone(),
            display_name: session
                .stage1_fact_context
                .resolved_classification
                .display_name
                .clone(),
            explanation: session
                .stage1_fact_context
                .resolved_classification
                .explanation
                .clone(),
        },
    )
    .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
    if effective.output_schema_manifest_sha256 != session.output_schema_manifest_sha256 {
        return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
    }
    Ok(effective)
}

fn load_pending_fields_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    session_id: u64,
) -> Result<Vec<ResourceStage2PendingField>, Stage2ReviewError> {
    let rows = transaction
        .query(
            "SELECT field_id, field_contract, candidate_status, candidate_values,
                    candidate_source_refs, candidate_writer_run_id,
                    verification_status, verification_note,
                    verification_writer_run_id, human_draft_values,
                    human_draft_reason, human_draft_revision, revision
             FROM yichen_resource.resource_stage2_pending_fields
             WHERE session_id = $1 ORDER BY field_id FOR UPDATE",
            &[&to_i64(session_id)?],
        )
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
    rows.iter()
        .map(|row| parse_pending_field(session_id, row))
        .collect()
}

fn parse_pending_field(
    session_id: u64,
    row: &postgres::Row,
) -> Result<ResourceStage2PendingField, Stage2ReviewError> {
    let candidate_values: Value = row.get(3);
    let human_values: Option<Value> = row.get(9);
    let field = ResourceStage2PendingField {
        session_id: session_id.to_string(),
        field_id: row.get(0),
        field_contract: serde_json::from_value(row.get(1))
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?,
        candidate_status: parse_db_enum(row.get(2))?,
        candidate_values: candidate_values
            .as_array()
            .cloned()
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?,
        candidate_source_refs: serde_json::from_value(row.get(4))
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?,
        candidate_writer_run_id: row.get(5),
        verification_status: parse_db_enum(row.get(6))?,
        verification_note: row.get(7),
        verification_writer_run_id: row.get(8),
        human_draft_values: human_values
            .map(|value| {
                value
                    .as_array()
                    .cloned()
                    .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))
            })
            .transpose()?,
        human_draft_reason: row.get(10),
        human_draft_revision: from_nonnegative_i64(row.get(11))?,
        revision: from_i64(row.get(12))?,
    };
    field
        .validate()
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
    Ok(field)
}

fn parse_db_enum<T: serde::de::DeserializeOwned>(value: String) -> Result<T, Stage2ReviewError> {
    serde_json::from_value(Value::String(value))
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))
}

fn load_review_for_update(
    transaction: &mut postgres::Transaction<'_>,
    session_id: u64,
    owner_id: &str,
) -> Result<Option<Stage2ReviewRecord>, Stage2ReviewError> {
    let row = transaction
        .query_opt(
            "SELECT review_id, session_id, owner_id, state, pending_payload,
                    pending_revision, draft_payload, draft_revision,
                    publishing_payload, receipt_payload, closure_payload
             FROM yichen_resource.resource_stage2_reviews
             WHERE session_id = $1 AND owner_id = $2 FOR UPDATE",
            &[&to_i64(session_id)?, &owner_id],
        )
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
    row.as_ref().map(parse_review_row).transpose()
}

fn load_review_in_transaction(
    transaction: &mut postgres::Transaction<'_>,
    session_id: u64,
) -> Result<Option<Stage2ReviewRecord>, Stage2ReviewError> {
    let row = transaction
        .query_opt(
            "SELECT review_id, session_id, owner_id, state, pending_payload,
                    pending_revision, draft_payload, draft_revision,
                    publishing_payload, receipt_payload, closure_payload
             FROM yichen_resource.resource_stage2_reviews WHERE session_id = $1",
            &[&to_i64(session_id)?],
        )
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageUnavailable))?;
    row.as_ref().map(parse_review_row).transpose()
}

fn parse_review_row(row: &postgres::Row) -> Result<Stage2ReviewRecord, Stage2ReviewError> {
    let record = Stage2ReviewRecord {
        review_id: from_i64(row.get(0))?,
        session_id: from_i64(row.get(1))?,
        owner_id: row.get(2),
        state: match row.get::<_, String>(3).as_str() {
            "pending" => Stage2ReviewStoredState::Pending,
            "publishing" => Stage2ReviewStoredState::Publishing,
            "published" => Stage2ReviewStoredState::Published,
            "returned" => Stage2ReviewStoredState::Returned,
            "rejected" => Stage2ReviewStoredState::Rejected,
            "stale" => Stage2ReviewStoredState::Stale,
            _ => return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity)),
        },
        pending: serde_json::from_value(row.get(4))
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?,
        pending_revision: from_i64(row.get(5))?,
        draft: parse_optional_json(row.get(6))?,
        draft_revision: from_nonnegative_i64(row.get(7))?,
        publishing: parse_optional_json(row.get(8))?,
        receipt: parse_optional_json(row.get(9))?,
        closure: parse_optional_json(row.get(10))?,
    };
    record
        .pending
        .validate()
        .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
    if record.pending.state != ResourceStage2InformationReviewState::Pending
        || record.pending.pending_revision != record.pending_revision
    {
        return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
    }
    if let Some(draft) = &record.draft {
        draft
            .validate()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
    }
    if let Some(publishing) = &record.publishing {
        publishing
            .validate()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        if publishing.claim.owner_id != record.owner_id
            || publishing.claim.session_id != record.pending.session_id
            || publishing.claim.pending_id != record.pending.pending_id
            || publishing.claim.pending_revision != record.pending_revision
            || publishing.claim.source != record.pending.source
            || publishing.claim.output_manifest_sha256 != record.pending.output_manifest_sha256
        {
            return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
        }
    }
    if let Some(receipt) = &record.receipt {
        receipt
            .validate()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        let publishing = record
            .publishing
            .as_ref()
            .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        if receipt.pending_id != publishing.claim.pending_id
            || receipt.publication_id != publishing.publication_id
            || receipt.record_id != publishing.claim.record_id
            || receipt.publication_revision != publishing.claim.publication_revision
            || receipt.data_digest != publishing.claim.data_digest
            || receipt.index_digest != publishing.claim.index_digest
        {
            return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
        }
    }
    if let Some(closure) = &record.closure {
        closure
            .validate()
            .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))?;
        let expected = match closure.kind {
            ResourceStage2ReviewClosureKind::Returned => Stage2ReviewStoredState::Returned,
            ResourceStage2ReviewClosureKind::Rejected => Stage2ReviewStoredState::Rejected,
        };
        if record.state != expected
            || closure.pending_id != record.pending.pending_id
            || closure.expected_pending_revision != record.pending_revision
        {
            return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
        }
    }
    if matches!(
        record.state,
        Stage2ReviewStoredState::Returned | Stage2ReviewStoredState::Rejected
    ) != record.closure.is_some()
    {
        return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
    }
    let payload_state_is_valid = stage2_review_payload_shape_is_valid(
        record.state,
        record.publishing.is_some(),
        record.receipt.is_some(),
        record.closure.is_some(),
    );
    if !payload_state_is_valid {
        return Err(review_error(Stage2ReviewErrorKind::StorageIntegrity));
    }
    Ok(record)
}

const fn stage2_review_payload_shape_is_valid(
    state: Stage2ReviewStoredState,
    has_publishing: bool,
    has_receipt: bool,
    has_closure: bool,
) -> bool {
    match state {
        Stage2ReviewStoredState::Pending => !has_publishing && !has_receipt && !has_closure,
        Stage2ReviewStoredState::Publishing => has_publishing && !has_receipt && !has_closure,
        Stage2ReviewStoredState::Published => has_publishing && has_receipt && !has_closure,
        Stage2ReviewStoredState::Returned | Stage2ReviewStoredState::Rejected => {
            !has_publishing && !has_receipt && has_closure
        }
        Stage2ReviewStoredState::Stale => !has_closure && (!has_receipt || has_publishing),
    }
}

fn parse_optional_json<T: serde::de::DeserializeOwned>(
    value: Option<Value>,
) -> Result<Option<T>, Stage2ReviewError> {
    value
        .map(|value| {
            serde_json::from_value(value)
                .map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))
        })
        .transpose()
}

fn to_i64(value: u64) -> Result<i64, Stage2ReviewError> {
    i64::try_from(value).map_err(|_| review_error(Stage2ReviewErrorKind::InvalidInput))
}

fn from_i64(value: i64) -> Result<u64, Stage2ReviewError> {
    u64::try_from(value)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| review_error(Stage2ReviewErrorKind::StorageIntegrity))
}

fn from_nonnegative_i64(value: i64) -> Result<u64, Stage2ReviewError> {
    u64::try_from(value).map_err(|_| review_error(Stage2ReviewErrorKind::StorageIntegrity))
}

fn stage2_return_idempotency_key(session_id: u64, closure_revision: u64) -> String {
    format!("stage2-return:{session_id}:{closure_revision}")
}

fn validate_legacy_review_close_kind(
    kind: ResourceStage2ReviewClosureKind,
) -> Result<(), Stage2ReviewError> {
    if kind != ResourceStage2ReviewClosureKind::Rejected {
        return Err(review_error(Stage2ReviewErrorKind::InvalidInput));
    }
    Ok(())
}

const fn review_error(kind: Stage2ReviewErrorKind) -> Stage2ReviewError {
    Stage2ReviewError { kind }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        ResourceStage2InformationReviewFieldDecision, ResourceStage2VerificationStatus,
    };

    fn pending_fixture() -> (
        ResourceStage2Session,
        ResourceStage2PipelineVersion,
        Vec<ResourceStage2PendingField>,
    ) {
        let (classifications, pipelines) =
            crate::stage2::seed_stage2_catalogs(1).expect("seed catalogs");
        let resolved = crate::stage2::resolve_stage2_pipeline(
            &classifications,
            &pipelines,
            crate::stage2::RESOURCE_STAGE2_SEED_DEFAULT_CLASSIFICATION_ID,
        )
        .expect("resolved pipeline");
        let session = crate::stage2::prepare_stage2_session(
            "1",
            "owner-1",
            1,
            "item-1",
            yichen_contracts::ResourceStage2Stage1SourceRef {
                record_id: "1".to_owned(),
                publication_revision: 1,
                data_revision: 1,
                index_revision: 1,
                stage_id: crate::stage2::RESOURCE_STAGE1_PUBLICATION_STAGE_ID.to_owned(),
                schema_manifest_sha256: "a".repeat(64),
            },
            crate::stage2::test_stage2_fact_context(&resolved),
            &resolved,
        )
        .expect("prepared session");
        let fields = resolved
            .pipeline
            .output_manifest
            .field_definitions
            .iter()
            .map(|contract| {
                let required = contract.minimum_values > 0;
                ResourceStage2PendingField {
                    session_id: session.session_id.clone(),
                    field_id: contract.field_id.clone(),
                    field_contract: contract.clone(),
                    candidate_status: if required {
                        ResourceStage2CandidateStatus::Present
                    } else {
                        ResourceStage2CandidateStatus::NotApplicable
                    },
                    candidate_values: if required {
                        vec![Value::String("fixture-tag".to_owned())]
                    } else {
                        Vec::new()
                    },
                    candidate_source_refs: Vec::new(),
                    candidate_writer_run_id: Some("run-1".to_owned()),
                    verification_status: ResourceStage2VerificationStatus::Pending,
                    verification_note: String::new(),
                    verification_writer_run_id: None,
                    human_draft_values: None,
                    human_draft_reason: None,
                    human_draft_revision: 0,
                    revision: 1,
                }
            })
            .collect();
        (session, resolved.pipeline, fields)
    }

    fn accept_all_draft(
        pending: &ResourceStage2InformationReviewPending,
    ) -> ResourceStage2InformationReviewDraft {
        ResourceStage2InformationReviewDraft {
            pending_id: pending.pending_id.clone(),
            expected_pending_revision: pending.pending_revision,
            draft_revision: 1,
            classification_id: pending.classification_id.clone(),
            classification_explanation: pending.classification_explanation.clone(),
            field_decisions: pending
                .fields
                .iter()
                .map(|field| ResourceStage2InformationReviewFieldDecision {
                    field_id: field.field_id.clone(),
                    decision: ResourceStage2ReviewDecisionKind::AcceptCandidate,
                    replacement_values: Vec::new(),
                    replacement_source_refs: Vec::new(),
                    reason: String::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn ready_transition_sql_requires_session_cas_and_allowed_state() {
        for required in [
            "nodes = $3",
            "revision = $6",
            "state IN ('running', 'paused')",
            "execution_worker_id = $7",
            "execution_token = $8",
            "execution_epoch = $9",
            "clock_timestamp()",
        ] {
            assert!(COMMIT_CLAIMED_STAGE2_READY_REVIEW_SQL.contains(required));
        }
        for required in [
            "execution_worker_id = $3",
            "execution_token = $4",
            "execution_epoch = $5",
            "clock_timestamp()",
        ] {
            assert!(ASSERT_LIVE_STAGE2_EXECUTION_AUTHORITY_SQL.contains(required));
        }
    }

    #[test]
    fn source_fence_batch_stage2_stale_preserves_published_receipt_shape() {
        assert_ne!(
            Stage2ReviewStoredState::Publishing,
            Stage2ReviewStoredState::Published
        );
        assert_eq!(review_state(Stage2ReviewStoredState::Stale), "stale");
        assert!(stage2_review_payload_shape_is_valid(
            Stage2ReviewStoredState::Stale,
            false,
            false,
            false,
        ));
        assert!(stage2_review_payload_shape_is_valid(
            Stage2ReviewStoredState::Stale,
            true,
            true,
            false,
        ));
        assert!(!stage2_review_payload_shape_is_valid(
            Stage2ReviewStoredState::Stale,
            false,
            true,
            false,
        ));
    }

    #[test]
    fn source_fence_batch_stage2_completion_uses_all_items_but_not_package() {
        let source = |record_id: &str| ResourceStage2Stage1SourceRef {
            record_id: record_id.to_owned(),
            publication_revision: 1,
            data_revision: 1,
            index_revision: 1,
            stage_id: crate::stage2::RESOURCE_STAGE1_PUBLICATION_STAGE_ID.to_owned(),
            schema_manifest_sha256: "a".repeat(64),
        };
        let package_source = source("package-head");
        let item_1_source = source("item-1-head");
        let item_2_source = source("item-2-head");
        let item_3_source = source("item-3-head");
        let roster = [
            (
                ResourceStage1PendingResourceTargetKind::Package,
                "package",
                &package_source,
            ),
            (
                ResourceStage1PendingResourceTargetKind::Item,
                "item-1",
                &item_1_source,
            ),
            (
                ResourceStage1PendingResourceTargetKind::Item,
                "item-2",
                &item_2_source,
            ),
        ];
        let first_only = vec![Stage2VerifiedSourcePublication {
            item_id: "item-1".to_owned(),
            source: item_1_source.clone(),
        }];
        assert!(!stage2_applicable_source_keys_are_fully_verified(
            roster,
            &first_only,
        ));
        let complete = vec![
            Stage2VerifiedSourcePublication {
                item_id: "item-1".to_owned(),
                source: item_1_source.clone(),
            },
            Stage2VerifiedSourcePublication {
                item_id: "item-2".to_owned(),
                source: item_2_source.clone(),
            },
        ];
        assert!(stage2_applicable_source_keys_are_fully_verified(
            roster, &complete,
        ));
        assert!(stage2_applicable_source_keys_are_fully_verified(
            [(
                ResourceStage1PendingResourceTargetKind::Package,
                "package",
                &package_source,
            )],
            &[],
        ));
        assert!(!stage2_applicable_source_keys_are_fully_verified(
            roster.into_iter().chain([(
                ResourceStage1PendingResourceTargetKind::Item,
                "item-3",
                &item_3_source,
            )]),
            &complete,
        ));

        let mut changed_source = item_2_source.clone();
        changed_source.data_revision += 1;
        assert!(!stage2_applicable_source_keys_are_fully_verified(
            [
                (
                    ResourceStage1PendingResourceTargetKind::Item,
                    "item-1",
                    &item_1_source,
                ),
                (
                    ResourceStage1PendingResourceTargetKind::Item,
                    "item-2",
                    &changed_source,
                ),
            ],
            &complete,
        ));
    }

    #[test]
    fn pending_is_derived_from_the_exact_frozen_manifest_field_set() {
        let (session, pipeline, mut fields) = pending_fixture();
        assert!(fields.iter().all(|field| {
            field.verification_status == ResourceStage2VerificationStatus::Pending
                && field.verification_writer_run_id.is_none()
        }));
        let pending =
            construct_stage2_information_pending("1".to_owned(), &session, &pipeline, &fields)
                .expect("v4 candidates do not require an independent verification pass");
        assert!(pending.fields.iter().all(|field| {
            field.verification_status == ResourceStage2VerificationStatus::Pending
        }));

        fields.pop();
        assert_eq!(
            construct_stage2_information_pending("1".to_owned(), &session, &pipeline, &fields)
                .expect_err("a caller-reported subset must fail")
                .kind(),
            Stage2ReviewErrorKind::InvalidInput,
        );
    }

    #[test]
    fn ready_pending_validates_values_under_the_frozen_contract() {
        let (session, pipeline, mut fields) = pending_fixture();
        fields[0].candidate_status = ResourceStage2CandidateStatus::Present;
        fields[0].candidate_values = vec![Value::Bool(true)];
        assert_eq!(
            construct_stage2_information_pending("1".to_owned(), &session, &pipeline, &fields)
                .expect_err("wrong value type must fail")
                .kind(),
            Stage2ReviewErrorKind::InvalidInput,
        );
    }

    #[test]
    fn pending_requires_sources_for_present_source_fields_without_requiring_verification() {
        let (session, pipeline, mut fields) = pending_fixture();
        let comment = fields
            .iter_mut()
            .find(|field| field.field_id == "comment")
            .expect("comment field");
        comment.candidate_status = ResourceStage2CandidateStatus::Present;
        comment.candidate_values = vec![serde_json::json!({
            "kind": "评论",
            "title": "完整评论",
            "url": "https://example.com/review",
            "full_text": "完整原文"
        })];
        assert_eq!(
            comment.verification_status,
            ResourceStage2VerificationStatus::Pending
        );
        assert_eq!(
            construct_stage2_information_pending(
                "pending-1".to_owned(),
                &session,
                &pipeline,
                &fields,
            )
            .expect_err("a present quoted source must include a bound source")
            .kind(),
            Stage2ReviewErrorKind::InvalidInput,
        );

        let comment = fields
            .iter_mut()
            .find(|field| field.field_id == "comment")
            .expect("comment field");
        comment.candidate_source_refs = vec!["1".to_owned()];
        assert!(
            construct_stage2_information_pending(
                "pending-1".to_owned(),
                &session,
                &pipeline,
                &fields,
            )
            .is_ok()
        );
    }

    #[test]
    fn required_tags_can_enter_review_empty_but_cannot_be_approved_empty() {
        let (session, pipeline, mut fields) = pending_fixture();
        let tags = fields
            .iter_mut()
            .find(|field| field.field_id == "tags")
            .expect("tags field");
        tags.candidate_status = ResourceStage2CandidateStatus::Unknown;
        tags.candidate_values.clear();
        let pending = construct_stage2_information_pending(
            "pending-1".to_owned(),
            &session,
            &pipeline,
            &fields,
        )
        .expect("empty required tags must remain visible for human review");
        let mut draft = accept_all_draft(&pending);
        assert_eq!(
            construct_stage2_accepted_review(&pending, &fields, &draft, 1)
                .expect_err("required tags cannot be accepted as unknown")
                .kind(),
            Stage2ReviewErrorKind::InvalidInput,
        );

        draft
            .field_decisions
            .iter_mut()
            .find(|decision| decision.field_id == "tags")
            .expect("tags decision")
            .decision = ResourceStage2ReviewDecisionKind::NotApplicable;
        assert_eq!(
            construct_stage2_accepted_review(&pending, &fields, &draft, 1)
                .expect_err("required tags cannot be approved as not applicable")
                .kind(),
            Stage2ReviewErrorKind::InvalidInput,
        );

        let decision = draft
            .field_decisions
            .iter_mut()
            .find(|decision| decision.field_id == "tags")
            .expect("tags decision");
        decision.decision = ResourceStage2ReviewDecisionKind::Replace;
        decision.replacement_values = vec![Value::String("人工标签".to_owned())];
        decision.reason = "人工补全必填标签".to_owned();
        assert!(construct_stage2_accepted_review(&pending, &fields, &draft, 1).is_ok());
    }

    #[test]
    fn legacy_verification_state_is_metadata_not_a_new_publication_gate() {
        let (session, pipeline, mut fields) = pending_fixture();
        let definition = fields
            .iter_mut()
            .find(|field| field.field_id == "resource_definition")
            .expect("resource definition");
        definition.verification_status = ResourceStage2VerificationStatus::NeedsModification;
        definition.verification_note = "legacy verification note".to_owned();
        definition.verification_writer_run_id = Some("legacy-verification-run".to_owned());
        let pending = construct_stage2_information_pending(
            "pending-1".to_owned(),
            &session,
            &pipeline,
            &fields,
        )
        .expect("legacy verification metadata remains readable");

        assert!(
            construct_stage2_accepted_review(&pending, &fields, &accept_all_draft(&pending), 1)
                .is_ok()
        );
    }

    #[test]
    fn publication_requires_an_explicit_decision_for_every_pending_field() {
        let (session, pipeline, fields) = pending_fixture();
        let pending = construct_stage2_information_pending(
            "pending-1".to_owned(),
            &session,
            &pipeline,
            &fields,
        )
        .expect("pending");
        let partial = ResourceStage2InformationReviewDraft {
            pending_id: pending.pending_id.clone(),
            expected_pending_revision: pending.pending_revision,
            draft_revision: 1,
            classification_id: pending.classification_id.clone(),
            classification_explanation: pending.classification_explanation.clone(),
            field_decisions: Vec::new(),
        };
        assert_eq!(
            construct_stage2_accepted_review(&pending, &fields, &partial, 1)
                .expect_err("a saved partial draft must not become an accepted publication")
                .kind(),
            Stage2ReviewErrorKind::InvalidInput,
        );

        let complete = ResourceStage2InformationReviewDraft {
            field_decisions: pending
                .fields
                .iter()
                .map(|field| ResourceStage2InformationReviewFieldDecision {
                    field_id: field.field_id.clone(),
                    decision: ResourceStage2ReviewDecisionKind::AcceptCandidate,
                    replacement_values: Vec::new(),
                    replacement_source_refs: Vec::new(),
                    reason: String::new(),
                })
                .collect(),
            ..partial
        };
        assert!(construct_stage2_accepted_review(&pending, &fields, &complete, 1).is_ok());
    }

    #[test]
    fn accept_candidate_retains_machine_evidence_and_writer_attribution() {
        let (session, pipeline, mut fields) = pending_fixture();
        let evidence_index = fields
            .iter()
            .position(|field| field.field_id == "encyclopedia")
            .expect("encyclopedia field");
        fields[evidence_index].candidate_status = ResourceStage2CandidateStatus::Present;
        fields[evidence_index].candidate_values =
            vec![serde_json::json!({"article": "evidence-backed"})];
        fields[evidence_index].candidate_source_refs =
            vec!["1".to_owned(), "stage1:evidence".to_owned()];
        fields[evidence_index].verification_status = ResourceStage2VerificationStatus::Passed;
        fields[evidence_index].verification_note = "legacy verified".to_owned();
        fields[evidence_index].verification_writer_run_id = Some("run-2".to_owned());
        let pending = construct_stage2_information_pending(
            "pending-1".to_owned(),
            &session,
            &pipeline,
            &fields,
        )
        .expect("pending");
        let draft = ResourceStage2InformationReviewDraft {
            pending_id: pending.pending_id.clone(),
            expected_pending_revision: pending.pending_revision,
            draft_revision: 1,
            classification_id: pending.classification_id.clone(),
            classification_explanation: pending.classification_explanation.clone(),
            field_decisions: pending
                .fields
                .iter()
                .map(|field| ResourceStage2InformationReviewFieldDecision {
                    field_id: field.field_id.clone(),
                    decision: ResourceStage2ReviewDecisionKind::AcceptCandidate,
                    replacement_values: Vec::new(),
                    replacement_source_refs: Vec::new(),
                    reason: String::new(),
                })
                .collect(),
        };
        let accepted = construct_stage2_accepted_review(&pending, &fields, &draft, 1)
            .expect("accepted review");
        let field = accepted
            .fields
            .iter()
            .find(|field| field.field_id == "encyclopedia")
            .expect("accepted field");
        assert_eq!(
            field.source_refs,
            vec![
                "stage1:evidence".to_owned(),
                "stage2_artifact_1_1".to_owned(),
            ]
        );
        assert_eq!(field.candidate_writer_run_id.as_deref(), Some("run-1"));
        assert_eq!(field.verification_writer_run_id.as_deref(), Some("run-2"));
        assert!(!field.human_modified);
    }

    #[test]
    fn human_replace_and_not_applicable_clear_machine_attribution() {
        let (session, pipeline, mut fields) = pending_fixture();
        let evidence_field = fields
            .iter_mut()
            .find(|field| field.field_id == "encyclopedia")
            .expect("encyclopedia field");
        evidence_field.candidate_source_refs = vec!["2".to_owned()];
        let pending = construct_stage2_information_pending(
            "pending-1".to_owned(),
            &session,
            &pipeline,
            &fields,
        )
        .expect("pending");
        let manual_na_field_id = pending
            .fields
            .iter()
            .find(|field| field.field_id != "encyclopedia")
            .expect("second field")
            .field_id
            .clone();
        let decisions = pending
            .fields
            .iter()
            .map(|field| ResourceStage2InformationReviewFieldDecision {
                field_id: field.field_id.clone(),
                decision: if field.field_id == "encyclopedia" {
                    ResourceStage2ReviewDecisionKind::Replace
                } else if field.field_id == manual_na_field_id {
                    ResourceStage2ReviewDecisionKind::NotApplicable
                } else {
                    ResourceStage2ReviewDecisionKind::AcceptCandidate
                },
                replacement_values: if field.field_id == "encyclopedia" {
                    vec![serde_json::json!({"article": "human replacement"})]
                } else {
                    Vec::new()
                },
                replacement_source_refs: if field.field_id == "encyclopedia" {
                    vec!["2".to_owned()]
                } else {
                    Vec::new()
                },
                reason: if field.field_id == "encyclopedia" || field.field_id == manual_na_field_id
                {
                    "reviewer decision".to_owned()
                } else {
                    String::new()
                },
            })
            .collect();
        let draft = ResourceStage2InformationReviewDraft {
            pending_id: pending.pending_id.clone(),
            expected_pending_revision: pending.pending_revision,
            draft_revision: 1,
            classification_id: pending.classification_id.clone(),
            classification_explanation: pending.classification_explanation.clone(),
            field_decisions: decisions,
        };
        let accepted = construct_stage2_accepted_review(&pending, &fields, &draft, 1)
            .expect("accepted review");
        for field in accepted.fields.iter().filter(|field| {
            field.field_id == "encyclopedia" || field.field_id == manual_na_field_id
        }) {
            assert!(field.candidate_writer_run_id.is_none());
            assert!(field.verification_writer_run_id.is_none());
            assert!(field.human_modified);
        }
        assert_eq!(
            accepted
                .fields
                .iter()
                .find(|field| field.field_id == "encyclopedia")
                .expect("replacement")
                .source_refs,
            vec!["stage2_artifact_1_2".to_owned()]
        );
        assert!(
            accepted
                .fields
                .iter()
                .find(|field| field.field_id == manual_na_field_id)
                .expect("not applicable")
                .source_refs
                .is_empty()
        );

        let mut forged = draft.clone();
        forged
            .field_decisions
            .iter_mut()
            .find(|decision| decision.field_id == "encyclopedia")
            .expect("replacement decision")
            .replacement_source_refs = vec!["invented:evidence".to_owned()];
        assert_eq!(
            construct_stage2_accepted_review(&pending, &fields, &forged, 1)
                .expect_err("a human replacement must not invent evidence references")
                .kind(),
            Stage2ReviewErrorKind::InvalidInput,
        );
    }

    #[test]
    fn returned_review_derives_a_frozen_old_session_and_clean_next_generation() {
        let (mut ready, pipeline, _) = pending_fixture();
        ready.state = ResourceStage2SessionState::ReadyForReview;
        ready.revision = 9;
        for (index, node) in ready.nodes.iter_mut().enumerate() {
            node.status = yichen_contracts::ResourceStage2NodeStatus::Succeeded;
            node.finalized = true;
            node.writer_run_id = Some(format!("run-{index}"));
            node.attempt_count = 1;
            node.error_code = None;
            node.revision = 2;
        }

        let transition = prepare_stage2_return_transition("2", &ready, &pipeline)
            .expect("derive returned generation");
        assert_eq!(transition.frozen_session.session_id, "1");
        assert_eq!(
            transition.frozen_session.state,
            ResourceStage2SessionState::Frozen
        );
        assert_eq!(transition.frozen_session.generation, ready.generation);
        assert_eq!(transition.frozen_session.revision, ready.revision + 1);
        assert_eq!(transition.replacement_session.session_id, "2");
        assert_eq!(
            transition.replacement_session.generation,
            ready.generation + 1
        );
        assert_eq!(transition.replacement_session.revision, 1);
        assert_eq!(
            transition.replacement_session.state,
            ResourceStage2SessionState::Prepared
        );
        assert_eq!(transition.replacement_session.source, ready.source);
        assert_eq!(
            transition.replacement_session.classification_id,
            ready.classification_id
        );
        assert_eq!(
            transition.replacement_session.pipeline_id,
            ready.pipeline_id
        );
        assert_eq!(
            transition.replacement_session.pipeline_version,
            ready.pipeline_version
        );
        assert!(transition.replacement_session.nodes.iter().all(|node| {
            node.status == yichen_contracts::ResourceStage2NodeStatus::Pending
                && !node.finalized
                && node.writer_run_id.is_none()
                && node.attempt_count == 0
                && node.error_code.is_none()
                && node.revision == 1
        }));
    }

    #[test]
    fn returned_review_requires_ready_for_review_and_the_old_close_rejects_it() {
        let (session, pipeline, _) = pending_fixture();
        assert_eq!(
            prepare_stage2_return_transition("2", &session, &pipeline)
                .expect_err("prepared session cannot be returned")
                .kind(),
            Stage2ReviewErrorKind::StateConflict
        );
        assert_eq!(
            validate_legacy_review_close_kind(ResourceStage2ReviewClosureKind::Returned)
                .expect_err("returned must use the transactional method")
                .kind(),
            Stage2ReviewErrorKind::InvalidInput
        );
        assert!(
            validate_legacy_review_close_kind(ResourceStage2ReviewClosureKind::Rejected).is_ok()
        );
    }

    #[test]
    fn returned_review_sql_keeps_the_three_writes_on_exact_states_and_revisions() {
        assert!(STAGE2_RETURN_CLOSE_REVIEW_SQL.contains("state = 'returned'"));
        assert!(STAGE2_RETURN_CLOSE_REVIEW_SQL.contains("state = 'pending'"));
        assert!(STAGE2_RETURN_CLOSE_REVIEW_SQL.contains("pending_revision = $3"));
        assert!(STAGE2_RETURN_CLOSE_REVIEW_SQL.contains("pending_id' = $6"));

        assert!(STAGE2_RETURN_FREEZE_SESSION_SQL.contains("state = 'frozen'"));
        assert!(STAGE2_RETURN_FREEZE_SESSION_SQL.contains("state = 'ready_for_review'"));
        assert!(STAGE2_RETURN_FREEZE_SESSION_SQL.contains("revision = $3"));

        assert!(STAGE2_RETURN_CREATE_SESSION_SQL.contains("generation + 1"));
        assert!(STAGE2_RETURN_CREATE_SESSION_SQL.contains("1, 'prepared'"));
        assert!(STAGE2_RETURN_CREATE_SESSION_SQL.contains("state = 'frozen'"));
        assert!(!STAGE2_RETURN_CREATE_SESSION_SQL.contains("pending_fields"));
        assert!(!STAGE2_RETURN_CREATE_SESSION_SQL.contains("pending_artifacts"));
        assert_eq!(stage2_return_idempotency_key(41, 3), "stage2-return:41:3");
    }
}
