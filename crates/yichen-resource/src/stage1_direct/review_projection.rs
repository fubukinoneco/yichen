//! Read-only projection of complete direct Stage 1 pending rows for review.
//!
//! This module does not create a queue entry, save a human decision, publish a
//! record, or read mutable settings.  It only proves that the frozen A/B/C
//! rows form one coherent current-draft review view.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceStage1PendingFactField, ResourceStage1PendingFactTarget, ResourceStage1PendingResource,
    ResourceStage1PendingResourceTargetKind, ResourceStage1PendingResourceVersionState,
    ResourceStage1ResearchStatus, ResourceStage1ReviewFactView,
    ResourceStage1ReviewFrozenSchemaView, ResourceStage1ReviewKind, ResourceStage1ReviewProjection,
    ResourceStage1ReviewState, ResourceStage1ReviewUnitView, ResourceStage1Session,
    ResourceStage1SessionStage, ResourceStage1SessionStatus, ResourceStage1VerificationState,
    ResourceStage1VerificationStatus,
};

use super::errors::{Stage1DirectError, Stage1DirectErrorKind, error, error_at};
use super::orchestrator::all_targets_ready_for_review;
use super::policy::Stage1FrozenFieldCatalog;

/// Builds the Stage 1-specific review view from the authoritative pending
/// tables.  Only the session's current confirmed A draft is selected; old
/// drafts may be present in the supplied slices but never leak into review.
///
/// The function fails closed on any current-draft hole.  In particular, it
/// requires the exact frozen field catalog for each target, retains B and C
/// columns independently, and permits an identity exception only when C is
/// explicitly not applicable and has not written partial verification data.
pub fn project_stage1_direct_review(
    session: &ResourceStage1Session,
    candidates: &[ResourceStage1PendingResource],
    targets: &[ResourceStage1PendingFactTarget],
    fields: &[ResourceStage1PendingFactField],
) -> Result<ResourceStage1ReviewProjection, Stage1DirectError> {
    session
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    if session.stage != ResourceStage1SessionStage::Review || !session_is_review_readable(session) {
        return Err(error(Stage1DirectErrorKind::TargetNotReady));
    }
    let source_draft_revision = session.confirmed_draft_revision.ok_or_else(|| {
        error_at(
            Stage1DirectErrorKind::InvalidSession,
            "confirmed_draft_revision",
        )
    })?;

    let current_candidates = select_current_candidates(session, candidates, source_draft_revision)?;
    if current_candidates.is_empty() {
        return Err(error_at(
            Stage1DirectErrorKind::TargetNotReady,
            "candidates",
        ));
    }
    let current_targets = select_current_targets(session, targets, source_draft_revision)?;
    if current_targets.len() != current_candidates.len() {
        return Err(error_at(
            Stage1DirectErrorKind::TargetNotReady,
            "current_draft_target_coverage",
        ));
    }

    let frozen_field_catalog = Stage1FrozenFieldCatalog::from_session(session)?;
    let root_classification = frozen_field_catalog
        .root_classification_definition()
        .clone();
    let mut review_classifications = frozen_field_catalog
        .classification_definitions_for_target(ResourceStage1PendingResourceTargetKind::Item);
    match review_classifications
        .iter()
        .find(|definition| definition.classification_id == root_classification.classification_id)
    {
        Some(definition) if definition != &root_classification => {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidSession,
                "root_classification_definition",
            ));
        }
        Some(_) => {}
        None => review_classifications.push(root_classification),
    }
    review_classifications
        .sort_by(|left, right| left.classification_id.cmp(&right.classification_id));
    let mut units = Vec::with_capacity(current_candidates.len());
    let current_target_ids = current_targets
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();

    for (candidate_id, candidate) in current_candidates {
        let target = current_targets.get(candidate_id.as_str()).ok_or_else(|| {
            error_at(
                Stage1DirectErrorKind::TargetNotReady,
                format!("target.{candidate_id}"),
            )
        })?;
        if target.target_kind != candidate.target_kind {
            return Err(error_at(
                Stage1DirectErrorKind::TargetMismatch,
                format!("target.{candidate_id}.target_kind"),
            ));
        }
        match target.review_state {
            ResourceStage1ReviewState::Accepted | ResourceStage1ReviewState::Denied => continue,
            ResourceStage1ReviewState::Pending | ResourceStage1ReviewState::Saved => {}
            ResourceStage1ReviewState::NotReady | ResourceStage1ReviewState::Superseded => {
                return Err(error_at(
                    Stage1DirectErrorKind::TargetNotReady,
                    format!("target.{candidate_id}.review_state"),
                ));
            }
        }
        validate_reviewable_target(target, &frozen_field_catalog)?;
        let target_fields = fields_for_target(session, fields, &current_target_ids, target)?;
        validate_field_coverage(session, target, &target_fields)?;
        units.push(ResourceStage1ReviewUnitView {
            boundary: candidate.clone(),
            fact: ResourceStage1ReviewFactView {
                target: (*target).clone(),
                fields: target_fields.into_iter().cloned().collect(),
            },
            review_binding: None,
            saved_decision: None,
        });
    }

    let projection = ResourceStage1ReviewProjection::new(
        session.session_id.clone(),
        session.generation,
        source_draft_revision,
        session.review_atomicity,
        ResourceStage1ReviewFrozenSchemaView {
            scheme_revision: session.scheme_revision,
            classification_catalog_generation: session.classification_catalog_generation,
            field_catalog_sha256: session.field_catalog_sha256.clone(),
            classification_catalog_sha256: session.classification_catalog_sha256.clone(),
            field_contracts: session.field_catalog.clone(),
            classification_definitions: review_classifications,
        },
        units,
    );
    projection
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    Ok(projection)
}

/// Builds the reviewable subset retained when an indexing run is cancelled.
///
/// Cancellation never admits a partial B/C result.  Instead, each current
/// candidate is considered independently with the same frozen completeness
/// gate used by the normal scheduler.  The returned projection contains only
/// targets that already have a complete, confirmed B/C (or a complete
/// identity-exception) result; `None` means cancellation has nothing safe to
/// expose for review.
pub fn project_stage1_direct_cancellation_review(
    session: &ResourceStage1Session,
    candidates: &[ResourceStage1PendingResource],
    targets: &[ResourceStage1PendingFactTarget],
    fields: &[ResourceStage1PendingFactField],
) -> Result<Option<ResourceStage1ReviewProjection>, Stage1DirectError> {
    session
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    if !matches!(
        session.stage,
        ResourceStage1SessionStage::Research
            | ResourceStage1SessionStage::Verification
            | ResourceStage1SessionStage::Review
    ) {
        return Ok(None);
    }
    let Some(source_draft_revision) = session.confirmed_draft_revision else {
        return Ok(None);
    };

    let mut candidates_by_id = BTreeMap::new();
    for candidate in candidates {
        if candidate.session_id != session.session_id
            || candidate.generation != session.generation
            || candidate.draft_revision != source_draft_revision
        {
            continue;
        }
        candidate
            .validate()
            .map_err(|_| error_at(Stage1DirectErrorKind::InvalidSession, "candidate"))?;
        if candidate.version_state == ResourceStage1PendingResourceVersionState::Confirmed
            && candidate.boundary_state == yichen_contracts::ResourceStage1BoundaryState::Ready
            && candidate.source_fence_sha256 == session.source_fence_sha256
            && candidates_by_id
                .insert(candidate.candidate_id.as_str(), candidate)
                .is_some()
        {
            return Err(error_at(
                Stage1DirectErrorKind::TargetMismatch,
                "candidate_id",
            ));
        }
    }

    let mut targets_by_id = BTreeMap::new();
    for target in targets {
        if target.session_id != session.session_id
            || target.generation != session.generation
            || target.source_draft_revision != source_draft_revision
        {
            continue;
        }
        target
            .validate()
            .map_err(|_| error_at(Stage1DirectErrorKind::InvalidSession, "target"))?;
        if targets_by_id
            .insert(target.target_id.as_str(), target)
            .is_some()
        {
            return Err(error_at(Stage1DirectErrorKind::TargetMismatch, "target_id"));
        }
    }

    let mut retained_candidates = Vec::new();
    let mut retained_targets = Vec::new();
    let mut retained_fields = Vec::new();
    for (target_id, candidate) in candidates_by_id {
        let Some(target) = targets_by_id.get(target_id) else {
            continue;
        };
        let target_fields = fields
            .iter()
            .filter(|field| field.target_id == target_id)
            .cloned()
            .collect::<Vec<_>>();
        if all_targets_ready_for_review(session, std::slice::from_ref(*target), &target_fields) {
            retained_candidates.push((*candidate).clone());
            retained_targets.push((*target).clone());
            retained_fields.extend(target_fields);
        }
    }
    if retained_targets.is_empty() {
        return Ok(None);
    }

    // `project_stage1_direct_review` owns the complete immutable review
    // schema.  Give it the selected rows under the review-readable view that
    // the cancellation finalizer will persist atomically with the queue rows.
    let mut review_session = session.clone();
    review_session.stage = ResourceStage1SessionStage::Review;
    review_session.status = ResourceStage1SessionStatus::ReviewReady;
    review_session.paused_from_status = None;
    project_stage1_direct_review(
        &review_session,
        &retained_candidates,
        &retained_targets,
        &retained_fields,
    )
    .map(Some)
}

fn session_is_review_readable(session: &ResourceStage1Session) -> bool {
    matches!(
        (session.status, session.paused_from_status),
        (ResourceStage1SessionStatus::ReviewReady, None)
            | (
                ResourceStage1SessionStatus::Paused,
                Some(ResourceStage1SessionStatus::ReviewReady)
            )
    )
}

fn select_current_candidates<'a>(
    session: &ResourceStage1Session,
    candidates: &'a [ResourceStage1PendingResource],
    source_draft_revision: u64,
) -> Result<BTreeMap<String, &'a ResourceStage1PendingResource>, Stage1DirectError> {
    let mut selected = BTreeMap::new();
    for candidate in candidates {
        candidate
            .validate()
            .map_err(|_| error_at(Stage1DirectErrorKind::InvalidSession, "candidate"))?;
        if candidate.session_id != session.session_id {
            return Err(error(Stage1DirectErrorKind::SessionMismatch));
        }
        if candidate.generation != session.generation {
            return Err(error(Stage1DirectErrorKind::GenerationMismatch));
        }
        if candidate.draft_revision != source_draft_revision {
            continue;
        }
        // The package row is a structural parent only. Stage 1 reviews facts
        // for resource items, never a fabricated package-summary unit.
        if candidate.target_kind == ResourceStage1PendingResourceTargetKind::Package {
            continue;
        }
        if candidate.version_state != ResourceStage1PendingResourceVersionState::Confirmed
            || candidate.boundary_state != yichen_contracts::ResourceStage1BoundaryState::Ready
        {
            return Err(error_at(
                Stage1DirectErrorKind::TargetNotReady,
                format!("candidate.{}", candidate.candidate_id),
            ));
        }
        if candidate.source_fence_sha256 != session.source_fence_sha256 {
            return Err(error_at(
                Stage1DirectErrorKind::SourceFenceMismatch,
                format!("candidate.{}.source_fence_sha256", candidate.candidate_id),
            ));
        }
        if candidate.row_sha256 != pending_resource_hash(candidate)? {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidSession,
                format!("candidate.{}.row_sha256", candidate.candidate_id),
            ));
        }
        if selected
            .insert(candidate.candidate_id.clone(), candidate)
            .is_some()
        {
            return Err(error_at(
                Stage1DirectErrorKind::TargetMismatch,
                "candidate_id",
            ));
        }
    }
    Ok(selected)
}

fn select_current_targets<'a>(
    session: &ResourceStage1Session,
    targets: &'a [ResourceStage1PendingFactTarget],
    source_draft_revision: u64,
) -> Result<BTreeMap<String, &'a ResourceStage1PendingFactTarget>, Stage1DirectError> {
    let mut selected = BTreeMap::new();
    for target in targets {
        target
            .validate()
            .map_err(|_| error_at(Stage1DirectErrorKind::InvalidSession, "target"))?;
        if target.session_id != session.session_id {
            return Err(error(Stage1DirectErrorKind::SessionMismatch));
        }
        if target.generation != session.generation {
            return Err(error(Stage1DirectErrorKind::GenerationMismatch));
        }
        if target.source_draft_revision != source_draft_revision {
            continue;
        }
        if selected.insert(target.target_id.clone(), target).is_some() {
            return Err(error_at(Stage1DirectErrorKind::TargetMismatch, "target_id"));
        }
    }
    Ok(selected)
}

fn validate_reviewable_target(
    target: &ResourceStage1PendingFactTarget,
    frozen_field_catalog: &Stage1FrozenFieldCatalog,
) -> Result<(), Stage1DirectError> {
    if !matches!(
        target.review_state,
        ResourceStage1ReviewState::Pending | ResourceStage1ReviewState::Saved
    ) {
        return Err(error_at(
            Stage1DirectErrorKind::TargetNotReady,
            format!("target.{}.review_state", target.target_id),
        ));
    }
    let direct_normal = target.research_status == ResourceStage1ResearchStatus::Confirmed
        && target.verification_status == ResourceStage1VerificationStatus::NotApplicable
        && verification_columns_are_empty(target);
    let historical_normal = target.research_status == ResourceStage1ResearchStatus::Confirmed
        && target.verification_status == ResourceStage1VerificationStatus::Confirmed;
    let normal = target.review_kind == ResourceStage1ReviewKind::Normal
        && (direct_normal || historical_normal);
    let identity_exception = target.research_status
        == ResourceStage1ResearchStatus::IdentityException
        && target.verification_status == ResourceStage1VerificationStatus::NotApplicable
        && target.review_kind == ResourceStage1ReviewKind::IdentityException;
    if !normal && !identity_exception {
        return Err(error_at(
            Stage1DirectErrorKind::TargetNotReady,
            format!("target.{}.stage_status", target.target_id),
        ));
    }
    if !target
        .classification_id
        .as_deref()
        .is_some_and(|id| frozen_field_catalog.classification_is_allowed(target.target_kind, id))
    {
        return Err(error_at(
            Stage1DirectErrorKind::TargetNotReady,
            format!("target.{}.classification_id", target.target_id),
        ));
    }
    if target
        .classification_verification_id
        .as_deref()
        .is_some_and(|id| !frozen_field_catalog.classification_is_allowed(target.target_kind, id))
    {
        return Err(error_at(
            Stage1DirectErrorKind::TargetNotReady,
            format!("target.{}.classification_verification_id", target.target_id),
        ));
    }
    if identity_exception && !verification_columns_are_empty(target) {
        return Err(error_at(
            Stage1DirectErrorKind::TargetNotReady,
            format!("target.{}.verification", target.target_id),
        ));
    }
    Ok(())
}

fn verification_columns_are_empty(target: &ResourceStage1PendingFactTarget) -> bool {
    target.identity_verification.is_none()
        && target.identity_verification_candidate.is_none()
        && target.identity_verification_sources.is_empty()
        && target.identity_verification_note.is_none()
        && target.classification_verification.is_none()
        && target.classification_verification_id.is_none()
        && target.classification_verification_sources.is_empty()
        && target.classification_verification_note.is_none()
        && target.verification_verdict.is_none()
        && target.verification_revision_sha256.is_none()
        && target.writer_verification_run_id.is_none()
}

fn fields_for_target<'a>(
    session: &ResourceStage1Session,
    fields: &'a [ResourceStage1PendingFactField],
    current_target_ids: &BTreeSet<&str>,
    target: &ResourceStage1PendingFactTarget,
) -> Result<Vec<&'a ResourceStage1PendingFactField>, Stage1DirectError> {
    let catalog = Stage1FrozenFieldCatalog::from_session(session)?;
    let expected_ids = catalog
        .fields_for_target(target)?
        .into_iter()
        .map(|field| field.field.field_id.as_str())
        .collect::<BTreeSet<_>>();
    let mut target_fields = Vec::new();
    for field in fields {
        if field.session_id != session.session_id {
            return Err(error(Stage1DirectErrorKind::SessionMismatch));
        }
        if field.generation != session.generation {
            return Err(error(Stage1DirectErrorKind::GenerationMismatch));
        }
        if !current_target_ids.contains(field.target_id.as_str()) {
            continue;
        }
        field
            .validate()
            .map_err(|_| error_at(Stage1DirectErrorKind::InvalidSession, "field"))?;
        if field.target_id == target.target_id {
            if expected_ids.contains(field.field_id.as_str()) {
                target_fields.push(field);
            } else if target.research_status != ResourceStage1ResearchStatus::IdentityException {
                return Err(error_at(
                    Stage1DirectErrorKind::TargetNotReady,
                    format!(
                        "target.{}.unexpected_field.{}",
                        target.target_id, field.field_id
                    ),
                ));
            }
        }
    }
    target_fields.sort_by(|left, right| left.field_id.cmp(&right.field_id));
    Ok(target_fields)
}

fn validate_field_coverage(
    session: &ResourceStage1Session,
    target: &ResourceStage1PendingFactTarget,
    fields: &[&ResourceStage1PendingFactField],
) -> Result<(), Stage1DirectError> {
    let expected = expected_field_contracts(session, target)?;
    if fields.len() != expected.len() {
        return Err(error_at(
            Stage1DirectErrorKind::TargetNotReady,
            format!("target.{}.field_coverage", target.target_id),
        ));
    }
    let mut actual_ids = BTreeSet::new();
    for field in fields {
        let Some(contract_sha256) = expected.get(field.field_id.as_str()) else {
            return Err(error_at(
                Stage1DirectErrorKind::TargetNotReady,
                format!("target.{}.field.{}", target.target_id, field.field_id),
            ));
        };
        if !actual_ids.insert(field.field_id.as_str())
            || field.field_contract_sha256 != *contract_sha256
            || field.research_revision_sha256.is_none()
        {
            return Err(error_at(
                Stage1DirectErrorKind::TargetNotReady,
                format!("target.{}.field.{}", target.target_id, field.field_id),
            ));
        }
        let verification_shape_is_valid = match target.verification_status {
            ResourceStage1VerificationStatus::NotApplicable => field_verification_is_empty(field),
            ResourceStage1VerificationStatus::Confirmed => {
                field.verification_revision_sha256.is_some()
            }
            _ => false,
        };
        if !verification_shape_is_valid {
            return Err(error_at(
                Stage1DirectErrorKind::TargetNotReady,
                format!(
                    "target.{}.field.{}.verification",
                    target.target_id, field.field_id
                ),
            ));
        }
    }
    Ok(())
}

fn field_verification_is_empty(field: &ResourceStage1PendingFactField) -> bool {
    field.verification_state == ResourceStage1VerificationState::Pending
        && field.verified_value.is_none()
        && field.verification_sources.is_empty()
        && field.verification_issues.is_empty()
        && field.verification_note.is_none()
        && field.verification_revision_sha256.is_none()
}

fn expected_field_contracts(
    session: &ResourceStage1Session,
    target: &ResourceStage1PendingFactTarget,
) -> Result<BTreeMap<String, String>, Stage1DirectError> {
    let catalog = Stage1FrozenFieldCatalog::from_session(session)?;
    let mut expected = BTreeMap::new();
    for frozen in catalog.fields_for_target(target)? {
        let contract = &frozen.field;
        let digest = digest(contract)?;
        if expected.insert(contract.field_id.clone(), digest).is_some() {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidSession,
                "field_catalog",
            ));
        }
    }
    Ok(expected)
}

fn pending_resource_hash(row: &ResourceStage1PendingResource) -> Result<String, Stage1DirectError> {
    let mut hashable = row.clone();
    hashable.row_sha256.clear();
    digest(&hashable)
}

fn digest<T: Serialize>(value: &T) -> Result<String, Stage1DirectError> {
    let encoded =
        serde_json::to_vec(value).map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    Ok(format!("{:x}", Sha256::digest(encoded)))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yichen_contracts::{
        ResourceStage1BoundaryState, ResourceStage1ClassificationState,
        ResourceStage1FactCompleteness, ResourceStage1FactState, ResourceStage1IdentityState,
        ResourceStage1PendingResourceRelation, ResourceStage1PendingResourceTargetKind,
        ResourceStage1ResearchStatus, ResourceStage1ReviewKind, ResourceStage1ReviewState,
        ResourceStage1SessionStage, ResourceStage1SessionStatus, ResourceStage1VerificationState,
        ResourceStage1VerificationStatus, ResourceStage1VerificationVerdict,
    };

    use super::*;
    use crate::stage1_direct::{materialize_research_targets, test_fixtures};

    fn confirmed_candidate() -> ResourceStage1PendingResource {
        let mut candidate = ResourceStage1PendingResource {
            session_id: "session_1".to_owned(),
            generation: 1,
            candidate_id: "target_1".to_owned(),
            draft_revision: 1,
            version_state: ResourceStage1PendingResourceVersionState::Confirmed,
            target_kind: ResourceStage1PendingResourceTargetKind::Item,
            parent_candidate_id: None,
            mechanical_label: "Elden Ring soundtrack".to_owned(),
            relation: ResourceStage1PendingResourceRelation::Standalone,
            containing_group: None,
            source_node_refs: vec!["node_1".to_owned()],
            component_refs: Vec::new(),
            attachment_refs: Vec::new(),
            excluded_refs: Vec::new(),
            snapshot_selectors: Vec::new(),
            boundary_state: ResourceStage1BoundaryState::Ready,
            boundary_note: None,
            source_fence_sha256: "b".repeat(64),
            schema_id: "resource.stage1.pending".to_owned(),
            schema_version: 1,
            writer_run_id: "run_boundary".to_owned(),
            writer_revision: 2,
            row_sha256: String::new(),
        };
        candidate.row_sha256 = pending_resource_hash(&candidate).expect("candidate hash");
        candidate
    }

    fn ready_normal() -> (
        ResourceStage1Session,
        Vec<ResourceStage1PendingResource>,
        Vec<ResourceStage1PendingFactTarget>,
        Vec<ResourceStage1PendingFactField>,
    ) {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.status = ResourceStage1SessionStatus::Queued;
        let candidate = confirmed_candidate();
        let materialized = materialize_research_targets(&session, std::slice::from_ref(&candidate))
            .expect("confirmed boundary materializes B/C rows");
        session.stage = ResourceStage1SessionStage::Review;
        session.status = ResourceStage1SessionStatus::ReviewReady;

        let mut target = materialized.targets.into_iter().next().expect("one target");
        target.identity_state = ResourceStage1IdentityState::Confirmed;
        target.identity_candidate = Some(json!({"canonical_name": "Elden Ring"}));
        target.identity_research_revision_sha256 = Some(test_fixtures::digest('c'));
        target.classification_state = ResourceStage1ClassificationState::Known;
        target.classification_id = Some("resource.document".to_owned());
        target.classification_research_revision_sha256 = Some(test_fixtures::digest('d'));
        target.research_revision_sha256 = Some(test_fixtures::digest('e'));
        target.research_status = ResourceStage1ResearchStatus::Confirmed;
        target.writer_research_run_id = Some("run_research".to_owned());
        target.identity_verification = Some(ResourceStage1VerificationState::NeedsReview);
        target.identity_verification_candidate =
            Some(json!({"canonical_name": "Elden Ring (verified)"}));
        target.classification_verification = Some(ResourceStage1VerificationState::Confirmed);
        target.verification_verdict = Some(ResourceStage1VerificationVerdict::NeedsReview);
        target.verification_revision_sha256 = Some(test_fixtures::digest('f'));
        target.verification_status = ResourceStage1VerificationStatus::Confirmed;
        target.review_kind = ResourceStage1ReviewKind::Normal;
        target.review_state = ResourceStage1ReviewState::Pending;
        target.writer_verification_run_id = Some("run_verification".to_owned());
        target.row_revision = 3;

        let mut field = materialized.fields.into_iter().next().expect("one field");
        field.research_state = ResourceStage1FactState::Known;
        field.candidate_value = Some(json!("Elden Ring (Main Theme)"));
        field.completeness = ResourceStage1FactCompleteness::Complete;
        field.research_revision_sha256 = Some(test_fixtures::digest('1'));
        field.verification_state = ResourceStage1VerificationState::NeedsReview;
        field.verified_value = Some(json!("Elden Ring Main Theme"));
        field.verification_revision_sha256 = Some(test_fixtures::digest('2'));
        field.row_revision = 3;

        (session, vec![candidate], vec![target], vec![field])
    }

    fn ready_normal_with_two_targets() -> (
        ResourceStage1Session,
        Vec<ResourceStage1PendingResource>,
        Vec<ResourceStage1PendingFactTarget>,
        Vec<ResourceStage1PendingFactField>,
    ) {
        let (session, mut candidates, mut targets, mut fields) = ready_normal();
        let mut second_candidate = candidates[0].clone();
        second_candidate.candidate_id = "target_2".to_owned();
        second_candidate.mechanical_label = "Elden Ring artbook".to_owned();
        second_candidate.row_sha256 =
            pending_resource_hash(&second_candidate).expect("second candidate hash");
        candidates.push(second_candidate);

        let mut second_target = targets[0].clone();
        second_target.target_id = "target_2".to_owned();
        targets.push(second_target);

        let mut second_field = fields[0].clone();
        second_field.target_id = "target_2".to_owned();
        fields.push(second_field);
        (session, candidates, targets, fields)
    }

    #[test]
    fn projects_complete_normal_rows_without_merging_b_and_c_values() {
        let (session, candidates, targets, fields) = ready_normal();

        let projection = project_stage1_direct_review(&session, &candidates, &targets, &fields)
            .expect("complete A/B/C rows project into review");

        projection
            .validate()
            .expect("projection contract stays valid");
        assert_eq!(projection.units.len(), 1);
        assert_eq!(
            projection.units[0].fact.target.identity_candidate,
            Some(json!({"canonical_name": "Elden Ring"}))
        );
        assert_eq!(
            projection.units[0]
                .fact
                .target
                .identity_verification_candidate,
            Some(json!({"canonical_name": "Elden Ring (verified)"}))
        );
        assert_eq!(
            projection.units[0].fact.fields[0].candidate_value,
            Some(json!("Elden Ring (Main Theme)"))
        );
        assert_eq!(
            projection.units[0].fact.fields[0].verified_value,
            Some(json!("Elden Ring Main Theme"))
        );
        assert!(
            projection
                .frozen_schema
                .classification_definitions
                .iter()
                .any(|definition| definition.classification_id == "resource.package")
        );
        assert!(session.classification_definitions.iter().all(|expected| {
            projection
                .frozen_schema
                .classification_definitions
                .contains(expected)
        }));
    }

    #[test]
    fn cancellation_retains_only_independently_complete_targets() {
        let (mut session, mut candidates, mut targets, mut fields) = ready_normal();
        session.stage = ResourceStage1SessionStage::Research;
        session.status = ResourceStage1SessionStatus::Cancelling;

        let mut incomplete_candidate = candidates[0].clone();
        incomplete_candidate.candidate_id = "target_2".to_owned();
        incomplete_candidate.mechanical_label = "Incomplete target".to_owned();
        incomplete_candidate.row_sha256 =
            pending_resource_hash(&incomplete_candidate).expect("candidate hash remains current");
        candidates.push(incomplete_candidate);

        let mut incomplete_target = targets[0].clone();
        incomplete_target.target_id = "target_2".to_owned();
        incomplete_target.verification_status = ResourceStage1VerificationStatus::Running;
        incomplete_target.review_state = ResourceStage1ReviewState::NotReady;
        targets.push(incomplete_target);

        let mut incomplete_field = fields[0].clone();
        incomplete_field.target_id = "target_2".to_owned();
        fields.push(incomplete_field);

        let projection =
            project_stage1_direct_cancellation_review(&session, &candidates, &targets, &fields)
                .expect("partial cancellation projection stays valid")
                .expect("the complete target is retained");

        assert_eq!(projection.units.len(), 1);
        assert_eq!(projection.units[0].fact.target.target_id, "target_1");

        targets[0].review_state = ResourceStage1ReviewState::NotReady;
        assert!(
            project_stage1_direct_cancellation_review(&session, &candidates, &targets, &fields,)
                .expect("incomplete targets are discarded")
                .is_none()
        );
    }

    #[test]
    fn projects_identity_exception_only_when_c_is_explicitly_not_applicable() {
        let (session, candidates, mut targets, mut fields) = ready_normal();
        let target = &mut targets[0];
        target.identity_state = ResourceStage1IdentityState::Unresolved;
        target.identity_candidate = None;
        target.classification_state = ResourceStage1ClassificationState::Unresolved;
        // Classification is always one current legal candidate; uncertainty
        // is carried by its dirty state, not by deleting the value.
        target.classification_id = Some("resource.document".to_owned());
        target.research_status = ResourceStage1ResearchStatus::IdentityException;
        target.verification_status = ResourceStage1VerificationStatus::NotApplicable;
        target.review_kind = ResourceStage1ReviewKind::IdentityException;
        target.identity_verification = None;
        target.identity_verification_candidate = None;
        target.classification_verification = None;
        target.verification_verdict = None;
        target.verification_revision_sha256 = None;
        target.writer_verification_run_id = None;
        let field = &mut fields[0];
        field.research_state = ResourceStage1FactState::Unresolved;
        field.candidate_value = None;
        field.completeness = ResourceStage1FactCompleteness::Unknown;
        field.research_revision_sha256 = None;
        field.verification_state = ResourceStage1VerificationState::Pending;
        field.verified_value = None;
        field.verification_revision_sha256 = None;

        let projection = project_stage1_direct_review(&session, &candidates, &targets, &fields)
            .expect("identity exception remains reviewable without fake C evidence");
        assert_eq!(
            projection.units[0].fact.target.review_kind,
            ResourceStage1ReviewKind::IdentityException
        );
        assert_eq!(
            projection.units[0].fact.target.verification_status,
            ResourceStage1VerificationStatus::NotApplicable
        );
    }

    #[test]
    fn rejects_missing_or_partial_current_draft_rows() {
        let (session, candidates, targets, fields) = ready_normal();
        assert_eq!(
            project_stage1_direct_review(&session, &candidates, &targets, &[])
                .expect_err("missing frozen field must not enter review")
                .kind(),
            Stage1DirectErrorKind::TargetNotReady
        );

        let mut incomplete_fields = fields;
        incomplete_fields[0].verification_revision_sha256 = None;
        assert_eq!(
            project_stage1_direct_review(&session, &candidates, &targets, &incomplete_fields)
                .expect_err("partial C row must not enter review")
                .kind(),
            Stage1DirectErrorKind::TargetNotReady
        );
    }

    #[test]
    fn rejects_a_classification_outside_the_frozen_catalog() {
        let (session, candidates, mut targets, fields) = ready_normal();
        targets[0].classification_id = Some("resource.not_in_this_session".to_owned());

        assert_eq!(
            project_stage1_direct_review(&session, &candidates, &targets, &fields)
                .expect_err("classification must be selected from the frozen catalog")
                .kind(),
            Stage1DirectErrorKind::TargetNotReady
        );
    }

    #[test]
    fn keeps_a_saved_review_readable_while_the_session_is_paused() {
        let (mut session, candidates, mut targets, fields) = ready_normal();
        targets[0].review_state = ResourceStage1ReviewState::Saved;
        session.status = ResourceStage1SessionStatus::Paused;
        session.paused_from_status = Some(ResourceStage1SessionStatus::ReviewReady);

        let projection = project_stage1_direct_review(&session, &candidates, &targets, &fields)
            .expect("a paused review-ready session retains its saved review input");
        assert_eq!(
            projection.units[0].fact.target.review_state,
            ResourceStage1ReviewState::Saved
        );
    }

    #[test]
    fn skips_an_accepted_target_while_retaining_the_remaining_review_unit() {
        let (session, candidates, mut targets, fields) = ready_normal_with_two_targets();
        targets[0].review_state = ResourceStage1ReviewState::Accepted;

        let projection = project_stage1_direct_review(&session, &candidates, &targets, &fields)
            .expect("an accepted sibling must not poison the remaining review unit");

        assert_eq!(projection.units.len(), 1);
        assert_eq!(projection.units[0].fact.target.target_id, "target_2");
    }

    #[test]
    fn skips_a_denied_target_while_retaining_the_remaining_review_unit() {
        let (session, candidates, mut targets, fields) = ready_normal_with_two_targets();
        targets[0].review_state = ResourceStage1ReviewState::Denied;

        let projection = project_stage1_direct_review(&session, &candidates, &targets, &fields)
            .expect("a denied sibling must not poison the remaining review unit");

        assert_eq!(projection.units.len(), 1);
        assert_eq!(projection.units[0].fact.target.target_id, "target_2");
    }
}
