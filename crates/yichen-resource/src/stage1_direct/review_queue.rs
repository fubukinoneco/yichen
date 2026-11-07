//! Direct Stage 1 review rows stored in the existing pending-review queue.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceIndexPublicationPair, ResourceIndexPublicationPairState, ResourceIndexSchemaManifest,
    ResourceStage1AcceptedField, ResourceStage1AcceptedFieldStatus,
    ResourceStage1AcceptedReviewPayload, ResourceStage1AcceptedReviewRecord,
    ResourceStage1BoundaryState, ResourceStage1CandidateValue,
    ResourceStage1ClassificationDecision, ResourceStage1FieldDecisionKind,
    ResourceStage1IdentityDecision, ResourceStage1OperatorDecision, ResourceStage1PendingFactField,
    ResourceStage1PendingFactTarget, ResourceStage1PendingResource,
    ResourceStage1PendingResourceTargetKind, ResourceStage1PendingResourceVersionState,
    ResourceStage1ReviewProjection, ResourceStage1ReviewUnitView, ResourceStage1Session,
    ResourceStage1StructureDecision, ResourceStage1VerificationState,
};

use super::errors::{Stage1DirectError, Stage1DirectErrorKind, error, error_at};
use super::policy::Stage1FrozenFieldCatalog;
use crate::pipeline_field_io::validate_stage1_field_value;

pub const RESOURCE_STAGE1_DIRECT_PENDING_REVIEW_SCHEMA_ID: &str =
    "yichen.resource.stage1_direct_pending_review";
pub const RESOURCE_STAGE1_DIRECT_PENDING_REVIEW_SCHEMA_VERSION: u16 = 1;
pub const RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID: &str = "resource.index.stage1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage1DirectReviewDisposition {
    Pending,
    Saved,
    Accepted,
    Denied,
    Transitioned,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stage1DirectReviewReference {
    pub session_id: String,
    pub generation: u64,
    pub target_id: String,
    pub source_draft_revision: u64,
    pub target_row_revision: u64,
    pub automatic_payload_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stage1DirectPendingReviewPayload {
    pub schema_id: String,
    pub schema_version: u16,
    pub reference: Stage1DirectReviewReference,
    pub disposition: Stage1DirectReviewDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_decision: Option<ResourceStage1OperatorDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted: Option<ResourceStage1AcceptedReviewPayload>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage1DirectReviewDecisionProjection {
    pub queue_payload: Stage1DirectPendingReviewPayload,
    pub schema_manifest: Option<ResourceIndexSchemaManifest>,
    pub publication_pair: Option<ResourceIndexPublicationPair>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage1DirectStructureDecisionProjection {
    pub queue_payload: Stage1DirectPendingReviewPayload,
    pub next_draft_revision: u64,
    pub candidates: Vec<ResourceStage1PendingResource>,
}

impl Stage1DirectPendingReviewPayload {
    pub fn pending(reference: Stage1DirectReviewReference) -> Result<Self, Stage1DirectError> {
        let payload = Self {
            schema_id: RESOURCE_STAGE1_DIRECT_PENDING_REVIEW_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_STAGE1_DIRECT_PENDING_REVIEW_SCHEMA_VERSION,
            reference,
            disposition: Stage1DirectReviewDisposition::Pending,
            operator_decision: None,
            accepted: None,
        };
        payload.validate()?;
        Ok(payload)
    }

    pub fn validate(&self) -> Result<(), Stage1DirectError> {
        if self.schema_id != RESOURCE_STAGE1_DIRECT_PENDING_REVIEW_SCHEMA_ID
            || self.schema_version != RESOURCE_STAGE1_DIRECT_PENDING_REVIEW_SCHEMA_VERSION
            || self.reference.generation == 0
            || self.reference.source_draft_revision == 0
            || self.reference.target_row_revision == 0
            || !valid_identifier(&self.reference.session_id)
            || !valid_identifier(&self.reference.target_id)
            || !valid_sha256(&self.reference.automatic_payload_sha256)
        {
            return Err(error(Stage1DirectErrorKind::InvalidSession));
        }
        if self
            .operator_decision
            .as_ref()
            .is_some_and(|decision| decision.validate().is_err())
            || self
                .accepted
                .as_ref()
                .is_some_and(|accepted| accepted.validate().is_err())
        {
            return Err(error(Stage1DirectErrorKind::InvalidTransition));
        }
        match self.disposition {
            Stage1DirectReviewDisposition::Pending => {
                if self.operator_decision.is_some() || self.accepted.is_some() {
                    return Err(error(Stage1DirectErrorKind::InvalidTransition));
                }
            }
            Stage1DirectReviewDisposition::Saved
            | Stage1DirectReviewDisposition::Denied
            | Stage1DirectReviewDisposition::Transitioned => {
                if self.operator_decision.is_none() || self.accepted.is_some() {
                    return Err(error(Stage1DirectErrorKind::InvalidTransition));
                }
            }
            Stage1DirectReviewDisposition::Accepted => {
                let Some(accepted) = &self.accepted else {
                    return Err(error(Stage1DirectErrorKind::InvalidTransition));
                };
                if self.operator_decision.as_ref() != Some(&accepted.operator_decision)
                    || accepted.record.session_id != self.reference.session_id
                    || accepted.record.generation != self.reference.generation
                    || accepted.record.item_id != self.reference.target_id
                    || accepted.record.source_draft_revision != self.reference.source_draft_revision
                    || accepted.record.automatic_payload_sha256
                        != self.reference.automatic_payload_sha256
                {
                    return Err(error(Stage1DirectErrorKind::InvalidTransition));
                }
            }
        }
        Ok(())
    }

    pub fn canonical_sha256(&self) -> Result<String, Stage1DirectError> {
        self.validate()?;
        sha256_json(self)
    }
}

pub fn stage1_direct_review_automatic_sha256(
    projection: &ResourceStage1ReviewProjection,
    unit: &ResourceStage1ReviewUnitView,
) -> Result<String, Stage1DirectError> {
    #[derive(Serialize)]
    struct Automatic<'a> {
        schema_id: &'a str,
        schema_version: u16,
        session_id: &'a str,
        generation: u64,
        source_draft_revision: u64,
        frozen_schema: &'a yichen_contracts::ResourceStage1ReviewFrozenSchemaView,
        boundary: &'a yichen_contracts::ResourceStage1PendingResource,
        fact: &'a yichen_contracts::ResourceStage1ReviewFactView,
    }
    projection
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    sha256_json(&Automatic {
        schema_id: &projection.schema_id,
        schema_version: projection.schema_version,
        session_id: &projection.session_id,
        generation: projection.generation,
        source_draft_revision: projection.source_draft_revision,
        frozen_schema: &projection.frozen_schema,
        boundary: &unit.boundary,
        fact: &unit.fact,
    })
}

pub fn stage1_direct_review_unit_id(session_id: &str, target_id: &str) -> String {
    let digest = sha256_bytes(format!("{session_id}\0{target_id}").as_bytes());
    format!("stage1_direct_{}", &digest[..48])
}

pub fn stage1_direct_structure_automatic_sha256(
    session: &ResourceStage1Session,
    source_draft_revision: u64,
    candidates: &[ResourceStage1PendingResource],
) -> Result<String, Stage1DirectError> {
    #[derive(Serialize)]
    struct Automatic<'a> {
        session_id: &'a str,
        generation: u64,
        source_draft_revision: u64,
        source_fence_sha256: &'a str,
        itemization_policy: &'a Value,
        candidates: &'a [ResourceStage1PendingResource],
    }
    session
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    if source_draft_revision == 0 || candidates.is_empty() {
        return Err(error(Stage1DirectErrorKind::TargetNotReady));
    }
    sha256_json(&Automatic {
        session_id: &session.session_id,
        generation: session.generation,
        source_draft_revision,
        source_fence_sha256: &session.source_fence_sha256,
        itemization_policy: &session.itemization_policy,
        candidates,
    })
}

pub fn save_stage1_direct_structure_draft(
    session: &ResourceStage1Session,
    source_candidates: &[ResourceStage1PendingResource],
    current: &Stage1DirectPendingReviewPayload,
    decision: &ResourceStage1OperatorDecision,
) -> Result<Stage1DirectPendingReviewPayload, Stage1DirectError> {
    validate_stage1_direct_structure_review_base(session, source_candidates, current, decision)?;
    let payload = Stage1DirectPendingReviewPayload {
        schema_id: current.schema_id.clone(),
        schema_version: current.schema_version,
        reference: current.reference.clone(),
        disposition: Stage1DirectReviewDisposition::Saved,
        operator_decision: Some(decision.clone()),
        accepted: None,
    };
    payload.validate()?;
    Ok(payload)
}

pub fn apply_stage1_direct_structure_decision(
    session: &ResourceStage1Session,
    source_candidates: &[ResourceStage1PendingResource],
    current: &Stage1DirectPendingReviewPayload,
    decision: &ResourceStage1OperatorDecision,
) -> Result<Stage1DirectStructureDecisionProjection, Stage1DirectError> {
    validate_stage1_direct_structure_review_base(session, source_candidates, current, decision)?;
    let ResourceStage1OperatorDecision::Structure {
        source_draft_revision,
        structure_decisions,
        operator_revision: _,
    } = decision
    else {
        return Err(error(Stage1DirectErrorKind::StageMismatch));
    };
    let mut source_by_id = source_candidates
        .iter()
        .map(|candidate| (candidate.candidate_id.as_str(), candidate))
        .collect::<BTreeMap<_, _>>();
    if source_by_id.len() != source_candidates.len() || source_candidates.is_empty() {
        return Err(error(Stage1DirectErrorKind::TargetMismatch));
    }
    let next_draft_revision = source_draft_revision
        .checked_add(1)
        .ok_or_else(|| error(Stage1DirectErrorKind::RevisionConflict))?;
    // The pending-resource FK binds every revision to the original trusted A
    // public run. Human provenance is retained by the queue decision instead
    // of inventing a non-existent run binding here.
    let writer_run_id = source_candidates[0].writer_run_id.clone();
    let writer_revision = source_candidates
        .iter()
        .map(|candidate| candidate.writer_revision)
        .max()
        .and_then(|revision| revision.checked_add(1))
        .ok_or_else(|| error(Stage1DirectErrorKind::RevisionConflict))?;
    let mut add_ids = BTreeMap::new();
    for action in structure_decisions {
        if let ResourceStage1StructureDecision::Add {
            decision_local_key, ..
        } = action
        {
            if add_ids
                .insert(
                    decision_local_key.as_str(),
                    stage1_direct_added_candidate_id(
                        &session.session_id,
                        next_draft_revision,
                        decision_local_key,
                    ),
                )
                .is_some()
            {
                return Err(error_at(
                    Stage1DirectErrorKind::TargetMismatch,
                    "structure_decisions.add",
                ));
            }
        }
    }
    let mut used_source = std::collections::BTreeSet::new();
    let mut next = Vec::new();
    for action in structure_decisions {
        match action {
            ResourceStage1StructureDecision::Keep { candidate_id } => {
                let source = source_by_id.remove(candidate_id.as_str()).ok_or_else(|| {
                    error_at(
                        Stage1DirectErrorKind::TargetMismatch,
                        "structure_decisions.keep",
                    )
                })?;
                if !used_source.insert(candidate_id.as_str()) {
                    return Err(error(Stage1DirectErrorKind::TargetMismatch));
                }
                next.push(candidate_from_value(
                    session,
                    candidate_id.clone(),
                    next_draft_revision,
                    source.candidate_value(),
                    &add_ids,
                    &writer_run_id,
                    writer_revision,
                )?);
            }
            ResourceStage1StructureDecision::Replace {
                candidate_id,
                candidate_value,
            } => {
                source_by_id.remove(candidate_id.as_str()).ok_or_else(|| {
                    error_at(
                        Stage1DirectErrorKind::TargetMismatch,
                        "structure_decisions.replace",
                    )
                })?;
                if !used_source.insert(candidate_id.as_str()) {
                    return Err(error(Stage1DirectErrorKind::TargetMismatch));
                }
                next.push(candidate_from_value(
                    session,
                    candidate_id.clone(),
                    next_draft_revision,
                    candidate_value.clone(),
                    &add_ids,
                    &writer_run_id,
                    writer_revision,
                )?);
            }
            ResourceStage1StructureDecision::Exclude { candidate_id } => {
                source_by_id.remove(candidate_id.as_str()).ok_or_else(|| {
                    error_at(
                        Stage1DirectErrorKind::TargetMismatch,
                        "structure_decisions.exclude",
                    )
                })?;
                if !used_source.insert(candidate_id.as_str()) {
                    return Err(error(Stage1DirectErrorKind::TargetMismatch));
                }
            }
            ResourceStage1StructureDecision::Add {
                decision_local_key,
                candidate_value,
            } => {
                let candidate_id = add_ids.get(decision_local_key.as_str()).ok_or_else(|| {
                    error_at(
                        Stage1DirectErrorKind::TargetMismatch,
                        "structure_decisions.add",
                    )
                })?;
                next.push(candidate_from_value(
                    session,
                    candidate_id.clone(),
                    next_draft_revision,
                    candidate_value.clone(),
                    &add_ids,
                    &writer_run_id,
                    writer_revision,
                )?);
            }
        }
    }
    if !source_by_id.is_empty() || next.is_empty() {
        return Err(error_at(
            Stage1DirectErrorKind::TargetMismatch,
            "structure_decisions.coverage",
        ));
    }
    validate_structure_candidates(&next)?;
    next.sort_by(|left, right| left.candidate_id.cmp(&right.candidate_id));
    let queue_payload = Stage1DirectPendingReviewPayload {
        schema_id: current.schema_id.clone(),
        schema_version: current.schema_version,
        reference: current.reference.clone(),
        disposition: Stage1DirectReviewDisposition::Transitioned,
        operator_decision: Some(decision.clone()),
        accepted: None,
    };
    queue_payload.validate()?;
    Ok(Stage1DirectStructureDecisionProjection {
        queue_payload,
        next_draft_revision,
        candidates: next,
    })
}

fn validate_stage1_direct_structure_review_base(
    session: &ResourceStage1Session,
    source_candidates: &[ResourceStage1PendingResource],
    current: &Stage1DirectPendingReviewPayload,
    decision: &ResourceStage1OperatorDecision,
) -> Result<(), Stage1DirectError> {
    current.validate()?;
    decision
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidTransition))?;
    let ResourceStage1OperatorDecision::Structure {
        source_draft_revision,
        structure_decisions,
        operator_revision,
    } = decision
    else {
        return Err(error(Stage1DirectErrorKind::StageMismatch));
    };
    if !matches!(
        current.disposition,
        Stage1DirectReviewDisposition::Pending | Stage1DirectReviewDisposition::Saved
    ) || current.reference.session_id != session.session_id
        || current.reference.generation != session.generation
        || current.reference.source_draft_revision != *source_draft_revision
        || current.reference.target_id != super::RESOURCE_STAGE1_DIRECT_BOUNDARY_TARGET_ID
        || *operator_revision == 0
    {
        return Err(error(Stage1DirectErrorKind::RevisionConflict));
    }
    if stage1_direct_structure_automatic_sha256(session, *source_draft_revision, source_candidates)?
        != current.reference.automatic_payload_sha256
    {
        return Err(error_at(
            Stage1DirectErrorKind::RevisionConflict,
            "automatic_payload_sha256",
        ));
    }
    let mut previous_candidate_id = None;
    let mut source_ids = BTreeSet::new();
    for candidate in source_candidates {
        candidate
            .validate()
            .map_err(|_| error_at(Stage1DirectErrorKind::InvalidSession, "candidate"))?;
        if candidate.session_id != session.session_id
            || candidate.generation != session.generation
            || candidate.draft_revision != *source_draft_revision
            || candidate.version_state != ResourceStage1PendingResourceVersionState::StructureReview
            || candidate.source_fence_sha256 != session.source_fence_sha256
            || candidate.schema_id != source_candidates[0].schema_id
            || candidate.schema_version != source_candidates[0].schema_version
            || candidate.writer_run_id != source_candidates[0].writer_run_id
            || candidate.row_sha256 != pending_resource_sha256(candidate)?
            || previous_candidate_id
                .is_some_and(|previous: &str| previous >= candidate.candidate_id.as_str())
            || !source_ids.insert(candidate.candidate_id.as_str())
        {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidSession,
                "source_candidates",
            ));
        }
        previous_candidate_id = Some(candidate.candidate_id.as_str());
    }
    if source_candidates.is_empty() {
        return Err(error(Stage1DirectErrorKind::TargetMismatch));
    }
    for action in structure_decisions {
        let candidate_id = match action {
            ResourceStage1StructureDecision::Keep { candidate_id }
            | ResourceStage1StructureDecision::Replace { candidate_id, .. }
            | ResourceStage1StructureDecision::Exclude { candidate_id } => Some(candidate_id),
            ResourceStage1StructureDecision::Add { .. } => None,
        };
        if candidate_id.is_some_and(|candidate_id| !source_ids.contains(candidate_id.as_str())) {
            return Err(error_at(
                Stage1DirectErrorKind::TargetMismatch,
                "structure_decisions.candidate_id",
            ));
        }
    }
    Ok(())
}

fn stage1_direct_added_candidate_id(
    session_id: &str,
    draft_revision: u64,
    decision_local_key: &str,
) -> String {
    let digest =
        sha256_bytes(format!("{session_id}\0{draft_revision}\0{decision_local_key}").as_bytes());
    format!("stage1_candidate_{}", &digest[..48])
}

fn candidate_from_value(
    session: &ResourceStage1Session,
    candidate_id: String,
    draft_revision: u64,
    value: ResourceStage1CandidateValue,
    add_ids: &BTreeMap<&str, String>,
    writer_run_id: &str,
    writer_revision: u64,
) -> Result<ResourceStage1PendingResource, Stage1DirectError> {
    value
        .validate()
        .map_err(|_| error_at(Stage1DirectErrorKind::InvalidTransition, "candidate_value"))?;
    let parent_candidate_id = value.parent_candidate_ref.as_ref().map(|parent| {
        add_ids
            .get(parent.as_str())
            .cloned()
            .unwrap_or_else(|| parent.clone())
    });
    let mut candidate = ResourceStage1PendingResource {
        session_id: session.session_id.clone(),
        generation: session.generation,
        candidate_id,
        draft_revision,
        version_state: ResourceStage1PendingResourceVersionState::Confirmed,
        target_kind: value.target_kind,
        parent_candidate_id,
        mechanical_label: value.mechanical_label,
        relation: value.relation,
        containing_group: value.containing_group,
        source_node_refs: value.source_node_refs,
        component_refs: value.component_refs,
        attachment_refs: value.attachment_refs,
        excluded_refs: value.excluded_refs,
        snapshot_selectors: value.snapshot_selectors,
        boundary_state: ResourceStage1BoundaryState::Ready,
        boundary_note: value.boundary_note,
        source_fence_sha256: session.source_fence_sha256.clone(),
        schema_id: "resource.stage1.pending".to_owned(),
        schema_version: 1,
        writer_run_id: writer_run_id.to_owned(),
        writer_revision,
        row_sha256: String::new(),
    };
    candidate.row_sha256 = pending_resource_sha256(&candidate)?;
    candidate
        .validate()
        .map_err(|_| error_at(Stage1DirectErrorKind::InvalidTransition, "candidate"))?;
    Ok(candidate)
}

fn validate_structure_candidates(
    candidates: &[ResourceStage1PendingResource],
) -> Result<(), Stage1DirectError> {
    let ids = candidates
        .iter()
        .map(|candidate| candidate.candidate_id.as_str())
        .collect::<BTreeSet<_>>();
    if ids.len() != candidates.len() {
        return Err(error_at(
            Stage1DirectErrorKind::TargetMismatch,
            "structure_decisions.candidate_id",
        ));
    }
    let packages = candidates
        .iter()
        .filter(|candidate| {
            candidate.target_kind == ResourceStage1PendingResourceTargetKind::Package
        })
        .collect::<Vec<_>>();
    if packages.len() != 1 || packages[0].parent_candidate_id.is_some() {
        return Err(error_at(
            Stage1DirectErrorKind::InvalidTransition,
            "structure_decisions.package_root",
        ));
    }
    let package_id = packages[0].candidate_id.as_str();
    for candidate in candidates {
        if candidate.version_state != ResourceStage1PendingResourceVersionState::Confirmed
            || candidate.boundary_state != ResourceStage1BoundaryState::Ready
            || (candidate.target_kind == ResourceStage1PendingResourceTargetKind::Item
                && candidate.parent_candidate_id.as_deref() != Some(package_id))
            || candidate
                .parent_candidate_id
                .as_deref()
                .is_some_and(|parent| parent == candidate.candidate_id || !ids.contains(parent))
        {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidTransition,
                "structure_decisions.parent_candidate_ref",
            ));
        }
    }
    Ok(())
}

fn pending_resource_sha256(
    candidate: &ResourceStage1PendingResource,
) -> Result<String, Stage1DirectError> {
    let mut hashable = candidate.clone();
    hashable.row_sha256.clear();
    sha256_json(&hashable)
}

pub fn apply_stage1_direct_review_decision(
    session: &ResourceStage1Session,
    unit: &ResourceStage1ReviewUnitView,
    current: &Stage1DirectPendingReviewPayload,
    decision: &ResourceStage1OperatorDecision,
    expected_source_revision: u64,
    reviewed_at_unix_ms: u64,
) -> Result<Stage1DirectReviewDecisionProjection, Stage1DirectError> {
    current.validate()?;
    session
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    if current.reference.session_id != session.session_id
        || current.reference.generation != session.generation
        || current.reference.target_id != unit.fact.target.target_id
        || current.reference.target_row_revision != unit.fact.target.row_revision
        || expected_source_revision == 0
        || reviewed_at_unix_ms == 0
    {
        return Err(error(Stage1DirectErrorKind::RevisionConflict));
    }
    let ResourceStage1OperatorDecision::Fact {
        confirmed_draft_revision,
        identity_decision,
        classification_decision,
        field_decisions,
        operator_revision,
        reviewed_record_sha256,
    } = decision
    else {
        return Err(error(Stage1DirectErrorKind::StageMismatch));
    };
    if *confirmed_draft_revision != current.reference.source_draft_revision
        || *operator_revision == 0
        || reviewed_record_sha256.is_some()
    {
        return Err(error(Stage1DirectErrorKind::RevisionConflict));
    }

    if decision_has_reject(identity_decision, classification_decision, field_decisions) {
        let queue_payload = Stage1DirectPendingReviewPayload {
            schema_id: current.schema_id.clone(),
            schema_version: current.schema_version,
            reference: current.reference.clone(),
            disposition: Stage1DirectReviewDisposition::Denied,
            operator_decision: Some(decision.clone()),
            accepted: None,
        };
        queue_payload.validate()?;
        return Ok(Stage1DirectReviewDecisionProjection {
            queue_payload,
            schema_manifest: None,
            publication_pair: None,
        });
    }

    let Some((identity, identity_provenance, identity_human_decision_ref)) =
        resolve_identity(&unit.fact.target, identity_decision)?
    else {
        return saved_projection(current, decision);
    };
    let Some((classification_id, classification_provenance, classification_human_decision_ref)) =
        resolve_classification(session, &unit.fact.target, classification_decision)?
    else {
        return saved_projection(current, decision);
    };
    let Some(fields) = resolve_fields(
        session,
        &unit.fact.target,
        &unit.fact.fields,
        field_decisions,
    )?
    else {
        return saved_projection(current, decision);
    };

    let schema_manifest = build_schema_manifest(
        session,
        &unit.fact.target,
        &unit.fact.fields,
        reviewed_at_unix_ms,
    )?;
    let canonical_content_sha256 = sha256_json(&(
        &identity,
        &identity_provenance,
        &identity_human_decision_ref,
        &classification_id,
        &classification_provenance,
        &classification_human_decision_ref,
        &fields,
        &unit.boundary,
        current.reference.source_draft_revision,
    ))?;
    let record_seed = sha256_json(&(
        &session.session_id,
        session.generation,
        &unit.fact.target.target_id,
        operator_revision,
        &canonical_content_sha256,
    ))?;
    let record_id = format!("stage1_record_{}", &record_seed[..48]);
    let record = ResourceStage1AcceptedReviewRecord {
        record_id: record_id.clone(),
        session_id: session.session_id.clone(),
        generation: session.generation,
        resource_id: session.resource_id,
        item_id: unit.fact.target.target_id.clone(),
        stage_id: RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned(),
        publication_revision: *operator_revision,
        source_draft_revision: current.reference.source_draft_revision,
        expected_source_revision,
        source_fence_sha256: session.source_fence_sha256.clone(),
        automatic_payload_sha256: current.reference.automatic_payload_sha256.clone(),
        schema_manifest_sha256: schema_manifest.schema_manifest_sha256.clone(),
        canonical_content_sha256: canonical_content_sha256.clone(),
        boundary: unit.boundary.clone(),
        identity,
        identity_provenance,
        identity_human_decision_ref,
        classification_id,
        classification_provenance,
        classification_human_decision_ref,
        fields,
        reviewed_at_unix_ms,
    };
    record
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidTransition))?;
    let reviewed_record_sha256 =
        ResourceStage1AcceptedReviewPayload::canonical_reviewed_record_sha256(&record, decision)
            .map_err(|_| error(Stage1DirectErrorKind::InvalidTransition))?;
    let mut stored_decision = decision.clone();
    let ResourceStage1OperatorDecision::Fact {
        reviewed_record_sha256: stored_digest,
        ..
    } = &mut stored_decision
    else {
        unreachable!();
    };
    *stored_digest = Some(reviewed_record_sha256.clone());
    let accepted = ResourceStage1AcceptedReviewPayload {
        reviewed_record_sha256,
        record,
        operator_decision: stored_decision.clone(),
    };
    accepted
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidTransition))?;
    let publication_pair = ResourceIndexPublicationPair {
        owner_id: session.owner_id.clone(),
        record_id,
        publication_revision: *operator_revision,
        resource_id: session.resource_id,
        item_id: unit.fact.target.target_id.clone(),
        stage_id: RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned(),
        schema_manifest_sha256: schema_manifest.schema_manifest_sha256.clone(),
        expected_source_revision,
        canonical_content_sha256,
        data_digest: None,
        index_digest: None,
        ycr_document_revision: None,
        ycr_document_digest: None,
        catalog_revision: None,
        state: ResourceIndexPublicationPairState::Prepared,
        idempotency_key: format!("stage1_publish_{}", &record_seed[..48]),
        attempt_count: 0,
        last_error_code: None,
        created_at_unix_ms: reviewed_at_unix_ms,
        updated_at_unix_ms: reviewed_at_unix_ms,
    };
    publication_pair
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidTransition))?;
    let queue_payload = Stage1DirectPendingReviewPayload {
        schema_id: current.schema_id.clone(),
        schema_version: current.schema_version,
        reference: current.reference.clone(),
        disposition: Stage1DirectReviewDisposition::Accepted,
        operator_decision: Some(stored_decision),
        accepted: Some(accepted),
    };
    queue_payload.validate()?;
    Ok(Stage1DirectReviewDecisionProjection {
        queue_payload,
        schema_manifest: Some(schema_manifest),
        publication_pair: Some(publication_pair),
    })
}

fn saved_projection(
    current: &Stage1DirectPendingReviewPayload,
    decision: &ResourceStage1OperatorDecision,
) -> Result<Stage1DirectReviewDecisionProjection, Stage1DirectError> {
    let queue_payload = Stage1DirectPendingReviewPayload {
        schema_id: current.schema_id.clone(),
        schema_version: current.schema_version,
        reference: current.reference.clone(),
        disposition: Stage1DirectReviewDisposition::Saved,
        operator_decision: Some(decision.clone()),
        accepted: None,
    };
    queue_payload.validate()?;
    Ok(Stage1DirectReviewDecisionProjection {
        queue_payload,
        schema_manifest: None,
        publication_pair: None,
    })
}

fn decision_has_reject(
    identity: &ResourceStage1IdentityDecision,
    classification: &ResourceStage1ClassificationDecision,
    fields: &[yichen_contracts::ResourceStage1FieldDecision],
) -> bool {
    matches!(identity, ResourceStage1IdentityDecision::Reject)
        || matches!(classification, ResourceStage1ClassificationDecision::Reject)
        || fields
            .iter()
            .any(|field| matches!(field.decision, ResourceStage1FieldDecisionKind::Reject))
}

#[allow(clippy::type_complexity)]
fn resolve_identity(
    target: &ResourceStage1PendingFactTarget,
    decision: &ResourceStage1IdentityDecision,
) -> Result<
    Option<(
        Value,
        Vec<yichen_contracts::ResourceStage1FactSource>,
        Option<String>,
    )>,
    Stage1DirectError,
> {
    match decision {
        ResourceStage1IdentityDecision::UseResearch => Ok(target
            .identity_candidate
            .clone()
            .map(|value| (value, Vec::new(), None))),
        ResourceStage1IdentityDecision::Replace { value } => {
            let provenance = if target.identity_verification_candidate.as_ref() == Some(value) {
                target.identity_verification_sources.clone()
            } else {
                Vec::new()
            };
            Ok(Some((
                value.clone(),
                provenance,
                Some(stage1_direct_review_unit_id(
                    &target.session_id,
                    &target.target_id,
                )),
            )))
        }
        ResourceStage1IdentityDecision::Unresolved => Ok(None),
        ResourceStage1IdentityDecision::Exception => {
            if target.identity_candidate.is_some() {
                return Err(error_at(
                    Stage1DirectErrorKind::InvalidTransition,
                    "identity.exception.must_not_have_candidate",
                ));
            }
            Ok(Some((
                Value::Object(Default::default()),
                Vec::new(),
                Some(stage1_direct_review_unit_id(
                    &target.session_id,
                    &target.target_id,
                )),
            )))
        }
        ResourceStage1IdentityDecision::Reject => unreachable!(),
    }
}

#[allow(clippy::type_complexity)]
fn resolve_classification(
    session: &ResourceStage1Session,
    target: &ResourceStage1PendingFactTarget,
    decision: &ResourceStage1ClassificationDecision,
) -> Result<
    Option<(
        String,
        Vec<yichen_contracts::ResourceStage1FactSource>,
        Option<String>,
    )>,
    Stage1DirectError,
> {
    let catalog = Stage1FrozenFieldCatalog::from_session(session)?;
    let value = match decision {
        ResourceStage1ClassificationDecision::UseResearch => target.classification_id.clone(),
        ResourceStage1ClassificationDecision::Replace { classification_id } => {
            Some(classification_id.clone())
        }
        ResourceStage1ClassificationDecision::Unresolved => None,
        ResourceStage1ClassificationDecision::Reject => unreachable!(),
    };
    if value.as_ref().is_some_and(|classification_id| {
        !catalog.classification_is_allowed(target.target_kind, classification_id)
    }) {
        return Err(error_at(
            Stage1DirectErrorKind::TargetMismatch,
            "classification_id",
        ));
    }
    if let ResourceStage1ClassificationDecision::Replace { classification_id } = decision {
        let current_id = target.classification_id.as_deref().ok_or_else(|| {
            error_at(
                Stage1DirectErrorKind::InvalidTransition,
                "classification_id.missing_candidate",
            )
        })?;
        if current_id != classification_id {
            let current_fields = catalog
                .fields_for_classification(target.target_kind, current_id)?
                .into_iter()
                .map(|field| field.field.field_id.as_str())
                .collect::<BTreeSet<_>>();
            let replacement_fields = catalog
                .fields_for_classification(target.target_kind, classification_id)?
                .into_iter()
                .map(|field| field.field.field_id.as_str())
                .collect::<BTreeSet<_>>();
            if current_fields != replacement_fields {
                return Err(error_at(
                    Stage1DirectErrorKind::InvalidTransition,
                    "classification_id.requires_fact_rerun",
                ));
            }
        }
    }
    Ok(value.map(|value| {
        let replaced = matches!(
            decision,
            ResourceStage1ClassificationDecision::Replace { .. }
        );
        let provenance = Vec::new();
        let human_ref =
            replaced.then(|| stage1_direct_review_unit_id(&target.session_id, &target.target_id));
        (value, provenance, human_ref)
    }))
}

fn resolve_fields(
    session: &ResourceStage1Session,
    target: &ResourceStage1PendingFactTarget,
    fields: &[ResourceStage1PendingFactField],
    decisions: &[yichen_contracts::ResourceStage1FieldDecision],
) -> Result<Option<Vec<ResourceStage1AcceptedField>>, Stage1DirectError> {
    let by_id = decisions
        .iter()
        .map(|decision| (decision.field_id.as_str(), &decision.decision))
        .collect::<BTreeMap<_, _>>();
    if by_id.len() != decisions.len() || by_id.len() != fields.len() {
        return Err(error_at(
            Stage1DirectErrorKind::TargetMismatch,
            "field_decisions",
        ));
    }
    let catalog = Stage1FrozenFieldCatalog::from_session(session)?;
    let contracts = catalog
        .fields_for_target(target)?
        .into_iter()
        .map(|frozen| (frozen.field.field_id.as_str(), &frozen.field))
        .collect::<BTreeMap<_, _>>();
    let mut resolved = Vec::with_capacity(fields.len());
    for field in fields {
        let decision = by_id.get(field.field_id.as_str()).ok_or_else(|| {
            error_at(
                Stage1DirectErrorKind::TargetMismatch,
                format!("field.{}", field.field_id),
            )
        })?;
        let contract = contracts.get(field.field_id.as_str()).ok_or_else(|| {
            error_at(
                Stage1DirectErrorKind::TargetMismatch,
                format!("field_contract.{}", field.field_id),
            )
        })?;
        let (status, value, provenance, human_decision_ref) = match decision {
            ResourceStage1FieldDecisionKind::UseResearch => {
                if field.candidate_value.is_none() {
                    return Ok(None);
                }
                (
                    ResourceStage1AcceptedFieldStatus::Value,
                    field.candidate_value.clone(),
                    Vec::new(),
                    None,
                )
            }
            ResourceStage1FieldDecisionKind::UseVerification => {
                if field.verification_state != ResourceStage1VerificationState::Confirmed {
                    return Ok(None);
                }
                (
                    ResourceStage1AcceptedFieldStatus::Value,
                    field.verified_value.clone(),
                    field.verification_sources.clone(),
                    None,
                )
            }
            ResourceStage1FieldDecisionKind::Replace { value } => (
                ResourceStage1AcceptedFieldStatus::Value,
                Some(value.clone()),
                Vec::new(),
                Some(stage1_direct_review_unit_id(
                    &session.session_id,
                    &field.target_id,
                )),
            ),
            ResourceStage1FieldDecisionKind::NotAvailable
            | ResourceStage1FieldDecisionKind::Exception => (
                ResourceStage1AcceptedFieldStatus::NotAvailable,
                None,
                Vec::new(),
                Some(stage1_direct_review_unit_id(
                    &session.session_id,
                    &field.target_id,
                )),
            ),
            ResourceStage1FieldDecisionKind::Unresolved => (
                ResourceStage1AcceptedFieldStatus::Unresolved,
                None,
                Vec::new(),
                Some(stage1_direct_review_unit_id(
                    &session.session_id,
                    &field.target_id,
                )),
            ),
            ResourceStage1FieldDecisionKind::Reject => unreachable!(),
        };
        if matches!(status, ResourceStage1AcceptedFieldStatus::Value) && value.is_none() {
            return Ok(None);
        }
        if let Some(value) = value.as_ref() {
            if validate_stage1_field_value(value, contract).is_err() {
                return Err(error_at(
                    Stage1DirectErrorKind::InvalidTransition,
                    format!("field.{}.value", field.field_id),
                ));
            }
        }
        resolved.push(ResourceStage1AcceptedField {
            field_id: field.field_id.clone(),
            status,
            value,
            provenance,
            human_decision_ref,
        });
    }
    resolved.sort_by(|left, right| left.field_id.cmp(&right.field_id));
    Ok(Some(resolved))
}

fn build_schema_manifest(
    session: &ResourceStage1Session,
    target: &ResourceStage1PendingFactTarget,
    fields: &[ResourceStage1PendingFactField],
    created_at_unix_ms: u64,
) -> Result<ResourceIndexSchemaManifest, Stage1DirectError> {
    #[derive(Serialize)]
    struct ManifestDigest<'a> {
        stage_id: &'static str,
        schema_id: &'static str,
        schema_version: u64,
        field_definitions: &'a [yichen_contracts::ResourceIndexPipelineFieldContract],
        classification_definitions: &'a [yichen_contracts::ResourceIndexClassificationDefinition],
    }
    let catalog = Stage1FrozenFieldCatalog::from_session(session)?;
    let applicable = catalog.fields_for_target(target)?;
    let actual_ids = fields
        .iter()
        .map(|field| field.field_id.as_str())
        .collect::<BTreeSet<_>>();
    if actual_ids.len() != fields.len()
        || applicable.len() != actual_ids.len()
        || applicable
            .iter()
            .any(|frozen| !actual_ids.contains(frozen.field.field_id.as_str()))
    {
        return Err(error_at(
            Stage1DirectErrorKind::TargetMismatch,
            "schema_manifest.field_definitions",
        ));
    }
    let field_definitions = applicable
        .into_iter()
        .map(|frozen| frozen.field.clone())
        .collect::<Vec<_>>();
    let classification_definitions =
        catalog.classification_definitions_for_target(target.target_kind);
    let schema_manifest_sha256 = sha256_json(&ManifestDigest {
        stage_id: RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID,
        schema_id: yichen_contracts::RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID,
        schema_version: u64::from(
            yichen_contracts::RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION,
        ),
        field_definitions: &field_definitions,
        classification_definitions: &classification_definitions,
    })?;
    let manifest = ResourceIndexSchemaManifest {
        schema_manifest_sha256,
        stage_id: RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned(),
        schema_id: yichen_contracts::RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_ID.to_owned(),
        schema_version: u64::from(
            yichen_contracts::RESOURCE_STAGE1_REVIEW_PROJECTION_SCHEMA_VERSION,
        ),
        field_definitions,
        classification_definitions,
        created_at_unix_ms,
    };
    manifest
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    Ok(manifest)
}

fn sha256_json(value: &impl Serialize) -> Result<String, Stage1DirectError> {
    let encoded =
        serde_json::to_vec(value).map_err(|_| error(Stage1DirectErrorKind::InvalidTransition))?;
    Ok(sha256_bytes(&encoded))
}

fn sha256_bytes(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    format!("{:x}", digest.finalize())
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.contains('\0')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b':'))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yichen_contracts::{
        RESOURCE_INDEX_DOCUMENT_SCHEMA_ID, RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
        ResourceBoundaryEntryKind, ResourceBoundaryKind, ResourceIndexCompatibility,
        ResourceIndexDocument, ResourceIndexDocumentProvenance,
        ResourceIndexPipelineFieldCardinality, ResourceIndexPipelineFieldValueType,
        ResourceIndexPublishedSection, ResourceIndexReadRequest, ResourceIndexSchemaManifest,
        ResourceIndexSourceLocator, ResourceIndexSourceSnapshot, ResourceIndexViewMode,
        ResourceManagerFactCompleteness, ResourceManagerPackageLlmSemantics,
        ResourceManagerPackageScriptFacts, ResourceStage1ClassificationState,
        ResourceStage1FactCompleteness, ResourceStage1FactSource, ResourceStage1FactSourceKind,
        ResourceStage1FactState, ResourceStage1FieldDecision,
        ResourceStage1PendingResourceRelation, ResourceStage1ResearchStatus,
        ResourceStage1ReviewFactView, ResourceStage1ReviewState, ResourceStage1SessionStage,
        ResourceStage1SessionStatus, ResourceStage1VerificationState,
        ResourceStage1VerificationStatus, ResourceStage1VerificationVerdict,
        resource_index_schema_manifest_sha256,
    };

    use super::*;
    use crate::stage1_direct::{RESOURCE_STAGE1_DIRECT_BOUNDARY_TARGET_ID, test_fixtures};

    fn source(locator: &str) -> ResourceStage1FactSource {
        ResourceStage1FactSource {
            kind: ResourceStage1FactSourceKind::Official,
            locator: locator.to_owned(),
            title: "Official source".to_owned(),
            support_summary: "Supports the reviewed value".to_owned(),
        }
    }

    fn candidate_value(
        target_kind: ResourceStage1PendingResourceTargetKind,
        parent_candidate_ref: Option<&str>,
        label: &str,
    ) -> ResourceStage1CandidateValue {
        ResourceStage1CandidateValue {
            target_kind,
            parent_candidate_ref: parent_candidate_ref.map(str::to_owned),
            mechanical_label: label.to_owned(),
            relation: if target_kind == ResourceStage1PendingResourceTargetKind::Package {
                ResourceStage1PendingResourceRelation::Standalone
            } else {
                ResourceStage1PendingResourceRelation::Primary
            },
            containing_group: None,
            source_node_refs: vec![format!("node:{label}")],
            component_refs: Vec::new(),
            attachment_refs: Vec::new(),
            excluded_refs: Vec::new(),
            snapshot_selectors: Vec::new(),
            boundary_state: ResourceStage1BoundaryState::Ready,
            boundary_note: None,
        }
    }

    fn pending_candidate(
        session: &ResourceStage1Session,
        candidate_id: &str,
        target_kind: ResourceStage1PendingResourceTargetKind,
        parent_candidate_id: Option<&str>,
        version_state: ResourceStage1PendingResourceVersionState,
        boundary_state: ResourceStage1BoundaryState,
        label: &str,
    ) -> ResourceStage1PendingResource {
        let value = candidate_value(target_kind, parent_candidate_id, label);
        let boundary_note = (boundary_state == ResourceStage1BoundaryState::NeedsReview)
            .then(|| "Fixture boundary requires an operator decision.".to_owned());
        let mut candidate = ResourceStage1PendingResource {
            session_id: session.session_id.clone(),
            generation: session.generation,
            candidate_id: candidate_id.to_owned(),
            draft_revision: 1,
            version_state,
            target_kind: value.target_kind,
            parent_candidate_id: value.parent_candidate_ref,
            mechanical_label: value.mechanical_label,
            relation: value.relation,
            containing_group: value.containing_group,
            source_node_refs: value.source_node_refs,
            component_refs: value.component_refs,
            attachment_refs: value.attachment_refs,
            excluded_refs: value.excluded_refs,
            snapshot_selectors: value.snapshot_selectors,
            boundary_state,
            boundary_note,
            source_fence_sha256: session.source_fence_sha256.clone(),
            schema_id: "resource.stage1.pending".to_owned(),
            schema_version: 1,
            writer_run_id: "run_boundary".to_owned(),
            writer_revision: 1,
            row_sha256: String::new(),
        };
        candidate.row_sha256 = pending_resource_sha256(&candidate).expect("candidate hashes");
        candidate.validate().expect("candidate fixture is valid");
        candidate
    }

    fn fact_fixture() -> (
        ResourceStage1Session,
        ResourceStage1ReviewUnitView,
        Stage1DirectPendingReviewPayload,
        ResourceStage1OperatorDecision,
    ) {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Review);
        session.status = ResourceStage1SessionStatus::ReviewReady;

        let boundary = pending_candidate(
            &session,
            "target_1",
            ResourceStage1PendingResourceTargetKind::Package,
            None,
            ResourceStage1PendingResourceVersionState::Confirmed,
            ResourceStage1BoundaryState::Ready,
            "Example package",
        );
        let mut target = test_fixtures::target(
            ResourceStage1ResearchStatus::Confirmed,
            ResourceStage1VerificationStatus::Confirmed,
        );
        target.identity_research_revision_sha256 = Some(test_fixtures::digest('1'));
        target.classification_research_revision_sha256 = Some(test_fixtures::digest('2'));
        target.identity_verification = Some(ResourceStage1VerificationState::Confirmed);
        target.classification_verification = Some(ResourceStage1VerificationState::Confirmed);
        target.verification_verdict = Some(ResourceStage1VerificationVerdict::Confirmed);
        target.verification_revision_sha256 = Some(test_fixtures::digest('3'));
        target.review_state = ResourceStage1ReviewState::Pending;

        let mut field = test_fixtures::field();
        field.research_state = ResourceStage1FactState::Known;
        field.candidate_value = Some(json!("Research title"));
        field.candidate_sources = vec![source("https://example.test/title")];
        field.completeness = ResourceStage1FactCompleteness::Complete;
        field.research_revision_sha256 = Some(test_fixtures::digest('4'));

        let unit = ResourceStage1ReviewUnitView {
            boundary,
            fact: ResourceStage1ReviewFactView {
                target,
                fields: vec![field],
            },
            review_binding: None,
            saved_decision: None,
        };
        let current = Stage1DirectPendingReviewPayload::pending(Stage1DirectReviewReference {
            session_id: session.session_id.clone(),
            generation: session.generation,
            target_id: unit.fact.target.target_id.clone(),
            source_draft_revision: 1,
            target_row_revision: unit.fact.target.row_revision,
            automatic_payload_sha256: test_fixtures::digest('9'),
        })
        .expect("pending review payload is valid");
        let decision = ResourceStage1OperatorDecision::Fact {
            confirmed_draft_revision: 1,
            identity_decision: ResourceStage1IdentityDecision::UseResearch,
            classification_decision: ResourceStage1ClassificationDecision::UseResearch,
            field_decisions: vec![ResourceStage1FieldDecision {
                field_id: "title".to_owned(),
                decision: ResourceStage1FieldDecisionKind::Replace {
                    value: json!("Reviewed title"),
                },
            }],
            operator_revision: 1,
            reviewed_record_sha256: None,
        };
        (session, unit, current, decision)
    }

    fn accepted_projection_fixture() -> Stage1DirectReviewDecisionProjection {
        let (session, mut unit, current, decision) = fact_fixture();
        unit.fact.target.identity_verification_sources =
            vec![source("https://example.test/identity")];
        unit.fact.target.classification_verification_sources =
            vec![source("https://example.test/classification")];
        apply_stage1_direct_review_decision(&session, &unit, &current, &decision, 41, 100)
            .expect("complete review is accepted")
    }

    fn document_with_sections(sections: Vec<serde_json::Value>) -> ResourceIndexDocument {
        ResourceIndexDocument {
            schema_id: RESOURCE_INDEX_DOCUMENT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_DOCUMENT_SCHEMA_VERSION,
            document_revision: 1,
            source_snapshot: ResourceIndexSourceSnapshot {
                package_name: "Fixture".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: Some(10),
                total_size_bytes: Some(512),
                captured_at_unix_ms: 20,
            },
            package_script_facts: ResourceManagerPackageScriptFacts {
                boundary_kind: ResourceBoundaryKind::Directory,
                primary_entry_ref: ".".to_owned(),
                folder_modified_at_unix_ms: Some(10),
                indexed_folder_modified_at_unix_ms: None,
                total_size_bytes: Some(512),
                observed_at_unix_ms: 20,
                extractor_id: "fixture.extractor".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            package_semantics: ResourceManagerPackageLlmSemantics::default(),
            items: Vec::new(),
            artifact_refs: Vec::new(),
            orphaned_artifacts: Vec::new(),
            published_sections: sections,
            index_stage: Default::default(),
            provenance: ResourceIndexDocumentProvenance {
                run_id: "resource-index-run-fixture".to_owned(),
                pipeline_id: "fixture.pipeline".to_owned(),
                pipeline_version: 1,
                script_producers: vec!["fixture.extractor".to_owned()],
                semantic_producers: Vec::new(),
                committed_at_unix_ms: 30,
            },
        }
    }

    #[test]
    fn legal_research_candidates_do_not_require_a_second_provenance_gate() {
        let (session, mut unit, current, decision) = fact_fixture();

        let accepted =
            apply_stage1_direct_review_decision(&session, &unit, &current, &decision, 41, 100)
                .expect("legal yellow or blue values are publishable after human approval");
        assert_eq!(
            accepted.queue_payload.disposition,
            Stage1DirectReviewDisposition::Accepted
        );

        unit.fact.target.identity_verification_sources =
            vec![source("https://example.test/identity")];
        let still_accepted =
            apply_stage1_direct_review_decision(&session, &unit, &current, &decision, 41, 100)
                .expect("temporary provenance never becomes another publication gate");
        assert_eq!(
            still_accepted.queue_payload.disposition,
            Stage1DirectReviewDisposition::Accepted
        );

        unit.fact.target.classification_verification_sources =
            vec![source("https://example.test/classification")];
        let accepted =
            apply_stage1_direct_review_decision(&session, &unit, &current, &decision, 41, 100)
                .expect("temporary provenance remains irrelevant to approval");
        assert_eq!(
            accepted.queue_payload.disposition,
            Stage1DirectReviewDisposition::Accepted
        );

        unit.fact.target.classification_state = ResourceStage1ClassificationState::Conflict;
        unit.fact.target.classification_id = Some("resource.package".to_owned());
        let accepted =
            apply_stage1_direct_review_decision(&session, &unit, &current, &decision, 41, 100)
                .expect("an uncertain legal classification candidate is publishable");
        let record = &accepted
            .queue_payload
            .accepted
            .as_ref()
            .expect("accepted candidate payload")
            .record;
        assert_eq!(record.classification_id, "resource.package");
        assert!(record.classification_provenance.is_empty());
    }

    #[test]
    fn identity_exception_accepts_an_empty_identity_and_is_not_bounced_to_unresolved() {
        let (session, mut unit, current, mut decision) = fact_fixture();
        unit.fact.target.identity_state = yichen_contracts::ResourceStage1IdentityState::Unresolved;
        unit.fact.target.identity_candidate = None;
        let ResourceStage1OperatorDecision::Fact {
            identity_decision,
            field_decisions,
            ..
        } = &mut decision
        else {
            unreachable!();
        };
        *identity_decision = ResourceStage1IdentityDecision::Exception;
        field_decisions[0].decision = ResourceStage1FieldDecisionKind::Exception;
        let accepted =
            apply_stage1_direct_review_decision(&session, &unit, &current, &decision, 41, 100)
                .expect("identity exception accepts an empty identity");
        assert_eq!(
            accepted.queue_payload.disposition,
            Stage1DirectReviewDisposition::Accepted
        );
        let accepted_payload = accepted
            .queue_payload
            .accepted
            .as_ref()
            .expect("accepted payload exists");
        assert!(accepted_payload.record.identity.is_object());
        assert!(
            accepted_payload
                .record
                .identity
                .as_object()
                .is_none_or(|map| map.is_empty())
        );
        assert_eq!(
            accepted_payload.record.fields[0].status,
            yichen_contracts::ResourceStage1AcceptedFieldStatus::NotAvailable
        );
        assert_eq!(
            accepted_payload.record.fields[0].value, None,
            "an exception field decision keeps the resource credential empty"
        );
        let ResourceStage1OperatorDecision::Fact {
            identity_decision, ..
        } = accepted
            .queue_payload
            .operator_decision
            .as_ref()
            .expect("stored decision")
        else {
            unreachable!();
        };
        assert_eq!(
            *identity_decision,
            ResourceStage1IdentityDecision::Exception
        );
    }

    #[test]
    fn accepted_record_freezes_explicit_revision_boundary_and_provenance() {
        let (session, mut unit, current, mut decision) = fact_fixture();
        let identity_source = source("https://example.test/identity");
        let classification_source = source("https://example.test/classification");
        unit.fact.target.identity_verification_sources = vec![identity_source.clone()];
        unit.fact.target.classification_verification_sources = vec![classification_source.clone()];
        let ResourceStage1OperatorDecision::Fact {
            field_decisions, ..
        } = &mut decision
        else {
            unreachable!();
        };
        field_decisions[0].decision = ResourceStage1FieldDecisionKind::UseResearch;
        let frozen_boundary = unit.boundary.clone();

        let projection =
            apply_stage1_direct_review_decision(&session, &unit, &current, &decision, 41, 100)
                .expect("complete review is accepted");
        let accepted = projection
            .queue_payload
            .accepted
            .as_ref()
            .expect("accepted payload exists");
        assert_eq!(accepted.record.expected_source_revision, 41);
        assert_eq!(accepted.record.boundary, frozen_boundary);
        assert!(accepted.record.identity_provenance.is_empty());
        assert!(accepted.record.classification_provenance.is_empty());
        assert!(accepted.record.fields[0].provenance.is_empty());
        let manifest = projection
            .schema_manifest
            .as_ref()
            .expect("record manifest");
        assert_eq!(
            manifest
                .field_definitions
                .iter()
                .map(|field| field.field_id.as_str())
                .collect::<Vec<_>>(),
            vec!["title"]
        );
        assert_eq!(manifest.classification_definitions.len(), 1);
        assert_eq!(
            manifest.classification_definitions[0].classification_id,
            "resource.package"
        );
        assert_eq!(
            projection
                .publication_pair
                .as_ref()
                .expect("prepared publication pair exists")
                .expected_source_revision,
            41
        );
    }

    #[test]
    fn rejects_wrong_field_type_and_multiple_value_overflow() {
        let (session, mut unit, current, mut decision) = fact_fixture();
        unit.fact.target.identity_verification_sources =
            vec![source("https://example.test/identity")];
        unit.fact.target.classification_verification_sources =
            vec![source("https://example.test/classification")];
        let ResourceStage1OperatorDecision::Fact {
            field_decisions, ..
        } = &mut decision
        else {
            unreachable!();
        };
        field_decisions[0].decision = ResourceStage1FieldDecisionKind::Replace { value: json!(7) };
        assert_eq!(
            apply_stage1_direct_review_decision(&session, &unit, &current, &decision, 41, 100,)
                .expect_err("a number cannot satisfy a text field")
                .kind(),
            Stage1DirectErrorKind::InvalidTransition
        );

        let mut multiple_session = session;
        multiple_session.field_catalog[0].cardinality =
            ResourceIndexPipelineFieldCardinality::Multiple;
        multiple_session.field_catalog_sha256 =
            sha256_json(&multiple_session.field_catalog).expect("catalog hash");
        unit.fact.fields[0].field_contract_sha256 =
            sha256_json(&multiple_session.field_catalog[0]).expect("field hash");
        let ResourceStage1OperatorDecision::Fact {
            field_decisions, ..
        } = &mut decision
        else {
            unreachable!();
        };
        field_decisions[0].decision = ResourceStage1FieldDecisionKind::Replace {
            value: json!(["one", "two"]),
        };
        assert_eq!(
            apply_stage1_direct_review_decision(
                &multiple_session,
                &unit,
                &current,
                &decision,
                41,
                100,
            )
            .expect_err("a multiple value cannot exceed the frozen maximum")
            .kind(),
            Stage1DirectErrorKind::InvalidTransition
        );
    }

    #[test]
    fn accepted_payload_detects_record_and_stored_decision_tampering() {
        let (session, mut unit, current, decision) = fact_fixture();
        unit.fact.target.identity_verification_sources =
            vec![source("https://example.test/identity")];
        unit.fact.target.classification_verification_sources =
            vec![source("https://example.test/classification")];
        let projection =
            apply_stage1_direct_review_decision(&session, &unit, &current, &decision, 41, 100)
                .expect("complete review is accepted");
        let accepted = projection
            .queue_payload
            .accepted
            .expect("accepted payload exists");
        accepted.validate().expect("untampered payload is valid");

        let mut tampered_record = accepted.clone();
        tampered_record.record.identity = json!({"canonical_name": "Tampered"});
        assert!(tampered_record.validate().is_err());

        let mut tampered_decision = accepted;
        let ResourceStage1OperatorDecision::Fact {
            field_decisions, ..
        } = &mut tampered_decision.operator_decision
        else {
            unreachable!();
        };
        field_decisions[0].decision = ResourceStage1FieldDecisionKind::Replace {
            value: json!("Tampered"),
        };
        assert!(tampered_decision.validate().is_err());
    }

    #[test]
    fn direct_section_round_trips_and_reads_through_the_unified_port() {
        let projection = accepted_projection_fixture();
        let accepted = projection
            .queue_payload
            .accepted
            .as_ref()
            .expect("accepted payload");
        let manifest = projection.schema_manifest.as_ref().expect("frozen schema");
        assert!(
            crate::build_stage1_direct_published_section_with_sources(accepted, manifest, &[])
                .is_err(),
            "new direct publication must not omit its host-resolved source"
        );
        let section = crate::build_stage1_direct_published_section_with_sources(
            accepted,
            manifest,
            &[ResourceIndexSourceLocator {
                relative_ref: "OST/01_Elden_Ring.mp3".to_owned(),
                kind: ResourceBoundaryEntryKind::File,
                size_bytes: Some(1_024),
                modified_at_unix_ms: Some(10),
            }],
        )
        .expect("formal section");
        let document =
            document_with_sections(vec![serde_json::to_value(&section).expect("section JSON")]);
        document
            .validate()
            .expect("document accepts formal section");

        let bytes = crate::encode_resource_index_document(&document).expect("encode document");
        let decoded = crate::decode_resource_index_document(&bytes).expect("decode document");
        let request = ResourceIndexReadRequest {
            resource_id: section.data.key.resource_id,
            item_id: Some(section.data.key.item_id.clone()),
            stage_filter: Some(section.data.key.stage_id.clone()),
            view_mode: ResourceIndexViewMode::CurrentProjection,
        };
        let view = crate::ResourceIndexReadService::read(
            section.data.key.resource_id,
            &decoded,
            &request,
            std::slice::from_ref(manifest),
        )
        .expect("unified view");

        assert_eq!(view.sections.len(), 1);
        assert_eq!(view.sections[0].record_id, section.data.key.record_id);
        assert_eq!(
            view.sections[0].compatibility,
            ResourceIndexCompatibility::Current
        );
        assert_eq!(
            view.sections[0].source_locators,
            section.data.source_locators
        );

        let old_section = crate::build_stage1_direct_published_section(accepted, manifest)
            .expect("pre-locator formal section remains readable");
        let old_document = document_with_sections(vec![
            serde_json::to_value(old_section).expect("old section JSON"),
        ]);
        let old_view = crate::ResourceIndexReadService::read(
            section.data.key.resource_id,
            &old_document,
            &request,
            std::slice::from_ref(manifest),
        )
        .expect("old direct view");
        assert_eq!(
            old_view.sections[0].compatibility,
            ResourceIndexCompatibility::LegacyReadable
        );
        assert!(old_view.sections[0].source_locators.is_empty());
    }

    #[test]
    fn current_projection_preserves_legacy_fields_and_detects_stage1_contract_changes() {
        let projection = accepted_projection_fixture();
        let accepted = projection
            .queue_payload
            .accepted
            .as_ref()
            .expect("accepted payload");
        let frozen_manifest = projection.schema_manifest.as_ref().expect("frozen schema");
        let section = crate::build_stage1_direct_published_section_with_sources(
            accepted,
            frozen_manifest,
            &[ResourceIndexSourceLocator {
                relative_ref: "fixture.txt".to_owned(),
                kind: ResourceBoundaryEntryKind::File,
                size_bytes: Some(12),
                modified_at_unix_ms: Some(10),
            }],
        )
        .expect("formal section");
        let document =
            document_with_sections(vec![serde_json::to_value(section).expect("section JSON")]);
        let request = ResourceIndexReadRequest {
            resource_id: 1,
            item_id: None,
            stage_filter: Some(RESOURCE_STAGE1_DIRECT_PUBLICATION_STAGE_ID.to_owned()),
            view_mode: ResourceIndexViewMode::CurrentProjection,
        };
        let read = |manifest: &ResourceIndexSchemaManifest| {
            crate::ResourceIndexReadService::read(
                1,
                &document,
                &request,
                std::slice::from_ref(manifest),
            )
            .expect("current projection")
        };

        let mut changed = frozen_manifest.clone();
        changed.field_definitions[0].value_type = ResourceIndexPipelineFieldValueType::LongText;
        changed.schema_manifest_sha256 =
            resource_index_schema_manifest_sha256(&changed).expect("changed manifest hash");
        let changed_view = read(&changed);
        assert!(crate::stage1_field_contract_update_detected(&changed_view));
        assert_eq!(
            changed_view.sections[0].fields[0].compatibility,
            ResourceIndexCompatibility::DefinitionChanged
        );

        let mut removed = frozen_manifest.clone();
        removed.field_definitions.clear();
        removed.schema_manifest_sha256 =
            resource_index_schema_manifest_sha256(&removed).expect("removed manifest hash");
        let removed_view = read(&removed);
        let legacy = &removed_view.sections[0].fields[0];
        assert!(crate::stage1_field_contract_update_detected(&removed_view));
        assert_eq!(
            legacy.compatibility,
            ResourceIndexCompatibility::RemovedLegacy
        );
        assert!(legacy.read_only);
        assert_eq!(legacy.values, vec![json!("Reviewed title")]);
        assert!(legacy.current_definition.is_none());

        let mut added = frozen_manifest.clone();
        let mut added_field = added.field_definitions[0].clone();
        added_field.field_id = "alternate_title".to_owned();
        added_field.display_name = "Alternate title".to_owned();
        added.field_definitions.push(added_field);
        added
            .field_definitions
            .sort_by(|left, right| left.field_id.cmp(&right.field_id));
        added.schema_manifest_sha256 =
            resource_index_schema_manifest_sha256(&added).expect("added manifest hash");
        let added_view = read(&added);
        assert!(crate::stage1_field_contract_update_detected(&added_view));
        assert!(added_view.sections[0].fields.iter().any(|field| {
            field.compatibility == ResourceIndexCompatibility::DefinitionChanged
                && field.values.is_empty()
                && field
                    .current_definition
                    .as_ref()
                    .and_then(|definition| definition.get("field_id"))
                    .and_then(serde_json::Value::as_str)
                    == Some("alternate_title")
        }));
    }

    #[test]
    fn imported_document_rebinds_typed_pair_and_preserves_unknown_section() {
        let projection = accepted_projection_fixture();
        let accepted = projection
            .queue_payload
            .accepted
            .as_ref()
            .expect("accepted payload");
        let manifest = projection.schema_manifest.as_ref().expect("frozen schema");
        let original = crate::build_stage1_direct_published_section(accepted, manifest)
            .expect("formal section");
        let unknown = json!({
            "schema_id": "future.portable.section",
            "schema_version": 7,
            "payload": {"note": "preserve exactly"}
        });
        let document = document_with_sections(vec![
            serde_json::to_value(&original).expect("section JSON"),
            unknown.clone(),
        ]);
        document.validate().expect("source document");

        let rebound = crate::index_document::rebind_resource_index_document_source(
            &document, "Imported", 99, 2,
        )
        .expect("rebind imported YCR");
        let rebound_section = serde_json::from_value::<ResourceIndexPublishedSection>(
            rebound.published_sections[0].clone(),
        )
        .expect("typed rebound section");

        rebound.validate().expect("rebound document");
        rebound_section.validate().expect("rebound formal pair");
        assert_eq!(rebound_section.data.key.resource_id, 99);
        assert_eq!(rebound_section.data.accepted.resource_id, 99);
        assert_eq!(rebound_section.index.key.resource_id, 99);
        assert_eq!(
            rebound_section.data.data_digest,
            rebound_section.index.data_digest
        );
        assert_ne!(rebound_section.data.data_digest, original.data.data_digest);
        assert_ne!(
            rebound_section.index.index_digest,
            original.index.index_digest
        );
        assert_eq!(rebound.published_sections[1], unknown);
    }

    #[test]
    fn structure_draft_round_trips_before_complete_coverage_and_maps_added_parent_keys() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::StructureReview);
        session.status = ResourceStage1SessionStatus::Waiting;
        let candidates = vec![
            pending_candidate(
                &session,
                "a_package",
                ResourceStage1PendingResourceTargetKind::Package,
                None,
                ResourceStage1PendingResourceVersionState::StructureReview,
                ResourceStage1BoundaryState::NeedsReview,
                "Package",
            ),
            pending_candidate(
                &session,
                "b_replace",
                ResourceStage1PendingResourceTargetKind::Item,
                Some("a_package"),
                ResourceStage1PendingResourceVersionState::StructureReview,
                ResourceStage1BoundaryState::NeedsReview,
                "Replace me",
            ),
            pending_candidate(
                &session,
                "c_exclude",
                ResourceStage1PendingResourceTargetKind::Item,
                Some("a_package"),
                ResourceStage1PendingResourceVersionState::StructureReview,
                ResourceStage1BoundaryState::NeedsReview,
                "Exclude me",
            ),
        ];
        let current = Stage1DirectPendingReviewPayload::pending(Stage1DirectReviewReference {
            session_id: session.session_id.clone(),
            generation: session.generation,
            target_id: RESOURCE_STAGE1_DIRECT_BOUNDARY_TARGET_ID.to_owned(),
            source_draft_revision: 1,
            target_row_revision: 1,
            automatic_payload_sha256: stage1_direct_structure_automatic_sha256(
                &session,
                1,
                &candidates,
            )
            .expect("structure digest is stable"),
        })
        .expect("pending structure review is valid");

        let partial = ResourceStage1OperatorDecision::Structure {
            source_draft_revision: 1,
            structure_decisions: vec![ResourceStage1StructureDecision::Keep {
                candidate_id: "a_package".to_owned(),
            }],
            operator_revision: 1,
        };
        let saved = save_stage1_direct_structure_draft(&session, &candidates, &current, &partial)
            .expect("partial structure choices remain unpublished");
        assert_eq!(saved.disposition, Stage1DirectReviewDisposition::Saved);
        assert_eq!(saved.operator_decision.as_ref(), Some(&partial));
        saved.validate().expect("saved structure draft reloads");
        assert_eq!(
            apply_stage1_direct_structure_decision(&session, &candidates, &saved, &partial)
                .expect_err("every old candidate must be decided")
                .kind(),
            Stage1DirectErrorKind::TargetMismatch
        );

        let complete = ResourceStage1OperatorDecision::Structure {
            source_draft_revision: 1,
            structure_decisions: vec![
                ResourceStage1StructureDecision::Keep {
                    candidate_id: "a_package".to_owned(),
                },
                ResourceStage1StructureDecision::Replace {
                    candidate_id: "b_replace".to_owned(),
                    candidate_value: candidate_value(
                        ResourceStage1PendingResourceTargetKind::Item,
                        Some("a_package"),
                        "Replaced",
                    ),
                },
                ResourceStage1StructureDecision::Exclude {
                    candidate_id: "c_exclude".to_owned(),
                },
                ResourceStage1StructureDecision::Add {
                    decision_local_key: "extra_item".to_owned(),
                    candidate_value: candidate_value(
                        ResourceStage1PendingResourceTargetKind::Item,
                        Some("a_package"),
                        "Added",
                    ),
                },
            ],
            operator_revision: 2,
        };
        let next = apply_stage1_direct_structure_decision(&session, &candidates, &saved, &complete)
            .expect("a closed keep/replace/exclude/add set advances");
        assert_eq!(next.next_draft_revision, 2);
        assert_eq!(next.candidates.len(), 3);
        assert!(next.candidates.iter().all(|candidate| {
            candidate.draft_revision == 2
                && candidate.version_state == ResourceStage1PendingResourceVersionState::Confirmed
        }));
        assert!(
            next.candidates
                .iter()
                .any(|candidate| candidate.mechanical_label == "Replaced")
        );
        assert!(
            next.candidates
                .iter()
                .any(|candidate| candidate.mechanical_label == "Added")
        );

        let remap = ResourceStage1OperatorDecision::Structure {
            source_draft_revision: 1,
            structure_decisions: vec![
                ResourceStage1StructureDecision::Exclude {
                    candidate_id: "a_package".to_owned(),
                },
                ResourceStage1StructureDecision::Exclude {
                    candidate_id: "b_replace".to_owned(),
                },
                ResourceStage1StructureDecision::Exclude {
                    candidate_id: "c_exclude".to_owned(),
                },
                ResourceStage1StructureDecision::Add {
                    decision_local_key: "replacement_package".to_owned(),
                    candidate_value: candidate_value(
                        ResourceStage1PendingResourceTargetKind::Package,
                        None,
                        "Replacement package",
                    ),
                },
                ResourceStage1StructureDecision::Add {
                    decision_local_key: "replacement_item".to_owned(),
                    candidate_value: candidate_value(
                        ResourceStage1PendingResourceTargetKind::Item,
                        Some("replacement_package"),
                        "Replacement item",
                    ),
                },
            ],
            operator_revision: 2,
        };
        let remapped =
            apply_stage1_direct_structure_decision(&session, &candidates, &current, &remap)
                .expect("an added child may reference an added package local key");
        let package = remapped
            .candidates
            .iter()
            .find(|candidate| {
                candidate.target_kind == ResourceStage1PendingResourceTargetKind::Package
            })
            .expect("one package remains");
        let item = remapped
            .candidates
            .iter()
            .find(|candidate| {
                candidate.target_kind == ResourceStage1PendingResourceTargetKind::Item
            })
            .expect("one item remains");
        assert_eq!(
            item.parent_candidate_id.as_deref(),
            Some(package.candidate_id.as_str())
        );
        assert_ne!(
            item.parent_candidate_id.as_deref(),
            Some("replacement_package")
        );

        let mut stale_session = session.clone();
        stale_session.source_fence_sha256 = test_fixtures::digest('8');
        assert_eq!(
            save_stage1_direct_structure_draft(&stale_session, &candidates, &saved, &partial,)
                .expect_err("a source-fence change invalidates the saved base")
                .kind(),
            Stage1DirectErrorKind::RevisionConflict
        );

        let mut stale_current = saved;
        stale_current.reference.automatic_payload_sha256 = test_fixtures::digest('7');
        assert_eq!(
            save_stage1_direct_structure_draft(&session, &candidates, &stale_current, &partial,)
                .expect_err("an automatic payload replacement invalidates the draft")
                .kind(),
            Stage1DirectErrorKind::RevisionConflict
        );
    }
}
