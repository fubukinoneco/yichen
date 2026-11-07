//! Resource-side A/B/C handoff projections.
//!
//! This module never submits or polls a Workbench task. It validates the
//! resource-local handoffs around a trusted binding: A rows become B/C pending
//! rows only after A is confirmed; B/C rows advance only after the matching
//! binding is confirmed; review opens only from complete, coherent pending
//! rows. Storage adapters persist each returned replacement atomically.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceIndexPipelineFieldContract, ResourceStage1BoundaryState,
    ResourceStage1ClassificationState, ResourceStage1FactCompleteness, ResourceStage1FactState,
    ResourceStage1IdentityState, ResourceStage1PendingFactField, ResourceStage1PendingFactTarget,
    ResourceStage1PendingResource, ResourceStage1PendingResourceTargetKind,
    ResourceStage1PendingResourceVersionState, ResourceStage1ResearchStatus,
    ResourceStage1ReviewKind, ResourceStage1ReviewState, ResourceStage1RunBinding,
    ResourceStage1RunBindingStage, ResourceStage1RunBindingState, ResourceStage1Session,
    ResourceStage1SessionStage, ResourceStage1SessionStatus, ResourceStage1VerificationState,
    ResourceStage1VerificationStatus,
};

use super::errors::{Stage1DirectError, Stage1DirectErrorKind, error, error_at};
use super::policy::Stage1FrozenFieldCatalog;

/// Deterministic B/C rows projected from one confirmed A draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage1ResearchTargetProjection {
    pub source_draft_revision: u64,
    pub targets: Vec<ResourceStage1PendingFactTarget>,
    pub fields: Vec<ResourceStage1PendingFactField>,
}

/// Converts the complete confirmed A draft into B/C pending rows.
///
/// The caller must pass every A candidate belonging to the session generation.
/// This transition is deliberately allowed only while the research session is
/// queued, so no B binding can begin before all of its target and field rows
/// exist durably. A terminal A result that arrived while the session was
/// paused may also create those durable rows; it remains paused and cannot
/// schedule B until resumed.
pub fn materialize_research_targets(
    session: &ResourceStage1Session,
    candidates: &[ResourceStage1PendingResource],
) -> Result<Stage1ResearchTargetProjection, Stage1DirectError> {
    session
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    let field_catalog = Stage1FrozenFieldCatalog::from_session(session)?;
    let can_materialize = session.stage == ResourceStage1SessionStage::Research
        && (session.status == ResourceStage1SessionStatus::Queued
            || (session.status == ResourceStage1SessionStatus::Paused
                && session.paused_from_status == Some(ResourceStage1SessionStatus::Queued)));
    if !can_materialize {
        return Err(error(Stage1DirectErrorKind::InvalidTransition));
    }
    let source_draft_revision = session.confirmed_draft_revision.ok_or_else(|| {
        error_at(
            Stage1DirectErrorKind::InvalidSession,
            "confirmed_draft_revision",
        )
    })?;
    let mut source_candidates = candidates
        .iter()
        .filter(|candidate| candidate.draft_revision == source_draft_revision)
        .cloned()
        .collect::<Vec<_>>();
    source_candidates.sort_by(|left, right| left.candidate_id.cmp(&right.candidate_id));
    if source_candidates.is_empty() {
        return Err(error_at(
            Stage1DirectErrorKind::InvalidTransition,
            "candidates",
        ));
    }
    let candidate_ids = source_candidates
        .iter()
        .map(|candidate| candidate.candidate_id.clone())
        .collect::<BTreeSet<_>>();
    if candidate_ids.len() != source_candidates.len() {
        return Err(error_at(
            Stage1DirectErrorKind::InvalidSession,
            "candidates",
        ));
    }

    let mut targets = Vec::with_capacity(source_candidates.len());
    let mut fields = Vec::new();
    for candidate in source_candidates {
        candidate
            .validate()
            .map_err(|_| error_at(Stage1DirectErrorKind::InvalidSession, "candidate"))?;
        if candidate.row_sha256 != pending_resource_hash(&candidate)? {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidSession,
                "candidate.row_sha256",
            ));
        }
        if candidate.session_id != session.session_id
            || candidate.generation != session.generation
            || candidate.source_fence_sha256 != session.source_fence_sha256
            || candidate.version_state != ResourceStage1PendingResourceVersionState::Confirmed
            || candidate.boundary_state != ResourceStage1BoundaryState::Ready
            || candidate
                .parent_candidate_id
                .as_deref()
                .is_some_and(|parent| !candidate_ids.contains(parent))
        {
            return Err(error_at(
                Stage1DirectErrorKind::InvalidSession,
                "confirmed_candidate",
            ));
        }
        // The package row is the host-owned structure/publication container.
        // Stage 1 facts belong to resource items only, so the package must not
        // acquire an LLM task, field rows, or a review unit.
        if candidate.target_kind == ResourceStage1PendingResourceTargetKind::Package {
            continue;
        }
        let target = pending_target_for_candidate(session, &candidate, source_draft_revision);
        target
            .validate()
            .map_err(|_| error_at(Stage1DirectErrorKind::InvalidSession, "target"))?;
        // Stage 1 uses one classification-independent fact sheet. Establish
        // those rows before the model starts so facts can be written first and
        // the dynamic classification can be selected last.
        for frozen in field_catalog.fields_for_target(&target)? {
            let field = pending_field_for_contract(session, &target, &frozen.field)?;
            field
                .validate()
                .map_err(|_| error_at(Stage1DirectErrorKind::InvalidSession, "field"))?;
            fields.push(field);
        }
        targets.push(target);
    }
    if targets.is_empty() {
        return Err(error_at(
            Stage1DirectErrorKind::InvalidTransition,
            "resource_items",
        ));
    }
    fields.sort_by(|left, right| {
        (left.target_id.as_str(), left.field_id.as_str())
            .cmp(&(right.target_id.as_str(), right.field_id.as_str()))
    });
    Ok(Stage1ResearchTargetProjection {
        source_draft_revision,
        targets,
        fields,
    })
}

/// Marks one queued B target as running after its matching trusted binding has
/// reached Workbench submission. The adapter must make this transition in the
/// same transaction that makes the submitted binding visible.
pub fn begin_research_target(
    session: &ResourceStage1Session,
    binding: &ResourceStage1RunBinding,
    current: &ResourceStage1PendingFactTarget,
) -> Result<ResourceStage1PendingFactTarget, Stage1DirectError> {
    require_target_session(session, current)?;
    require_session_running(session, ResourceStage1SessionStage::Research)?;
    require_active_binding(
        binding,
        session,
        current,
        ResourceStage1RunBindingStage::Research,
    )?;
    if current.research_status != ResourceStage1ResearchStatus::Queued
        || current.verification_status != ResourceStage1VerificationStatus::NotStarted
        || current.review_kind != ResourceStage1ReviewKind::Normal
        || current.review_state != ResourceStage1ReviewState::NotReady
        || current.writer_research_run_id.is_some()
    {
        return Err(error(Stage1DirectErrorKind::InvalidTransition));
    }
    let mut next = current.clone();
    next.research_status = ResourceStage1ResearchStatus::Running;
    increment_target_revision(&mut next)?;
    next.validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    Ok(next)
}

/// Applies the resource-host confirmation after a successful B binding.
///
/// An already submitted B task may reach this durable checkpoint while the
/// session is paused. The function never starts C; pausing still prevents
/// new target execution from being scheduled.
pub fn confirm_research_target(
    session: &ResourceStage1Session,
    binding: &ResourceStage1RunBinding,
    current: &ResourceStage1PendingFactTarget,
) -> Result<ResourceStage1PendingFactTarget, Stage1DirectError> {
    require_target_session(session, current)?;
    require_session_active_or_paused(session, ResourceStage1SessionStage::Research)?;
    require_confirmed_binding(
        binding,
        session,
        current,
        ResourceStage1RunBindingStage::Research,
    )?;
    if current.writer_research_run_id.as_deref() != Some(binding.public_run_id.as_str()) {
        return Err(error(Stage1DirectErrorKind::TargetMismatch));
    }
    let mut next = current.clone();
    match current.research_status {
        ResourceStage1ResearchStatus::AgentFinalized => {
            next.research_status = ResourceStage1ResearchStatus::Confirmed;
            next.verification_status = ResourceStage1VerificationStatus::NotApplicable;
            next.review_state = ResourceStage1ReviewState::Pending;
        }
        ResourceStage1ResearchStatus::IdentityException => {
            next.review_kind = ResourceStage1ReviewKind::IdentityException;
            next.review_state = ResourceStage1ReviewState::Pending;
        }
        _ => return Err(error(Stage1DirectErrorKind::MissingWorkbenchSuccess)),
    }
    increment_target_revision(&mut next)?;
    next.validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    Ok(next)
}

/// Marks one B-confirmed target as running after its matching C binding has
/// reached Workbench submission. It cannot run while the session is paused.
pub fn begin_verification_target(
    session: &ResourceStage1Session,
    binding: &ResourceStage1RunBinding,
    current: &ResourceStage1PendingFactTarget,
) -> Result<ResourceStage1PendingFactTarget, Stage1DirectError> {
    require_target_session(session, current)?;
    require_session_running_any(session)?;
    require_active_binding(
        binding,
        session,
        current,
        ResourceStage1RunBindingStage::Verification,
    )?;
    if current.research_status != ResourceStage1ResearchStatus::Confirmed
        || current.verification_status != ResourceStage1VerificationStatus::NotStarted
        || current.review_kind != ResourceStage1ReviewKind::Normal
        || current.review_state != ResourceStage1ReviewState::NotReady
        || current.writer_verification_run_id.is_some()
    {
        return Err(error(Stage1DirectErrorKind::InvalidTransition));
    }
    let mut next = current.clone();
    next.verification_status = ResourceStage1VerificationStatus::Running;
    increment_target_revision(&mut next)?;
    next.validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    Ok(next)
}

/// Applies the resource-host confirmation after a successful C binding. The
/// verifier's verdict remains pending for human review; it is never converted
/// to an official publication decision here.
pub fn confirm_verification_target(
    session: &ResourceStage1Session,
    binding: &ResourceStage1RunBinding,
    current: &ResourceStage1PendingFactTarget,
) -> Result<ResourceStage1PendingFactTarget, Stage1DirectError> {
    require_target_session(session, current)?;
    require_session_active_or_paused_any(session)?;
    require_confirmed_binding(
        binding,
        session,
        current,
        ResourceStage1RunBindingStage::Verification,
    )?;
    if current.writer_verification_run_id.as_deref() != Some(binding.public_run_id.as_str()) {
        return Err(error(Stage1DirectErrorKind::TargetMismatch));
    }
    if current.research_status != ResourceStage1ResearchStatus::Confirmed
        || current.verification_status != ResourceStage1VerificationStatus::AgentFinalized
    {
        return Err(error(Stage1DirectErrorKind::MissingWorkbenchSuccess));
    }
    let mut next = current.clone();
    next.verification_status = ResourceStage1VerificationStatus::Confirmed;
    next.review_state = ResourceStage1ReviewState::Pending;
    increment_target_revision(&mut next)?;
    next.validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    Ok(next)
}

/// Returns true only when every expected target and field row is present,
/// structurally valid, and durably reviewable. Incomplete B/C rows, stale
/// fields, and mismatched frozen field contracts remain outside review.
#[must_use]
pub fn all_targets_ready_for_review(
    session: &ResourceStage1Session,
    targets: &[ResourceStage1PendingFactTarget],
    fields: &[ResourceStage1PendingFactField],
) -> bool {
    if session.validate().is_err() || targets.is_empty() {
        return false;
    }
    let Some(source_draft_revision) = session.confirmed_draft_revision else {
        return false;
    };
    let mut target_ids = BTreeSet::new();
    for target in targets {
        if target.validate().is_err()
            || target.session_id != session.session_id
            || target.generation != session.generation
            || target.source_draft_revision != source_draft_revision
            || !target_ids.insert(target.target_id.as_str())
            || target.review_state != ResourceStage1ReviewState::Pending
        {
            return false;
        }
        let is_reviewable = match target.research_status {
            ResourceStage1ResearchStatus::IdentityException => {
                target.verification_status == ResourceStage1VerificationStatus::NotApplicable
                    && target.review_kind == ResourceStage1ReviewKind::IdentityException
            }
            ResourceStage1ResearchStatus::Confirmed => {
                matches!(
                    target.verification_status,
                    ResourceStage1VerificationStatus::NotApplicable
                        | ResourceStage1VerificationStatus::Confirmed
                ) && target.review_kind == ResourceStage1ReviewKind::Normal
            }
            _ => false,
        };
        let requires_historical_verification =
            target.verification_status == ResourceStage1VerificationStatus::Confirmed;
        if !is_reviewable
            || !fields_ready_for_target(session, target, fields, requires_historical_verification)
        {
            return false;
        }
    }
    fields
        .iter()
        .all(|field| target_ids.contains(field.target_id.as_str()))
}

fn pending_target_for_candidate(
    session: &ResourceStage1Session,
    candidate: &ResourceStage1PendingResource,
    source_draft_revision: u64,
) -> ResourceStage1PendingFactTarget {
    ResourceStage1PendingFactTarget {
        session_id: session.session_id.clone(),
        generation: session.generation,
        target_id: candidate.candidate_id.clone(),
        source_draft_revision,
        target_kind: candidate.target_kind,
        identity_state: ResourceStage1IdentityState::Unresolved,
        identity_candidate: None,
        identity_research_revision_sha256: None,
        classification_state: ResourceStage1ClassificationState::Unresolved,
        classification_id: None,
        classification_research_revision_sha256: None,
        research_revision_sha256: None,
        research_status: ResourceStage1ResearchStatus::Queued,
        identity_verification: None,
        identity_verification_candidate: None,
        identity_verification_sources: Vec::new(),
        identity_verification_note: None,
        classification_verification: None,
        classification_verification_id: None,
        classification_verification_sources: Vec::new(),
        classification_verification_note: None,
        verification_verdict: None,
        verification_revision_sha256: None,
        verification_status: ResourceStage1VerificationStatus::NotStarted,
        review_kind: ResourceStage1ReviewKind::Normal,
        review_state: ResourceStage1ReviewState::NotReady,
        operator_decision_ref: None,
        reviewed_record_sha256: None,
        writer_research_run_id: None,
        writer_verification_run_id: None,
        row_revision: 1,
    }
}

pub(crate) fn pending_field_for_contract(
    session: &ResourceStage1Session,
    target: &ResourceStage1PendingFactTarget,
    field_contract: &ResourceIndexPipelineFieldContract,
) -> Result<ResourceStage1PendingFactField, Stage1DirectError> {
    Ok(ResourceStage1PendingFactField {
        session_id: session.session_id.clone(),
        generation: session.generation,
        target_id: target.target_id.clone(),
        field_id: field_contract.field_id.clone(),
        field_contract_sha256: digest(field_contract)?,
        research_state: ResourceStage1FactState::Unresolved,
        candidate_value: None,
        candidate_sources: Vec::new(),
        completeness: ResourceStage1FactCompleteness::Unknown,
        research_note: None,
        research_revision_sha256: None,
        verification_state: ResourceStage1VerificationState::Pending,
        verified_value: None,
        verification_sources: Vec::new(),
        verification_issues: Vec::new(),
        verification_note: None,
        verification_revision_sha256: None,
        row_revision: 1,
    })
}

fn fields_ready_for_target(
    session: &ResourceStage1Session,
    target: &ResourceStage1PendingFactTarget,
    fields: &[ResourceStage1PendingFactField],
    requires_verification: bool,
) -> bool {
    let Ok(catalog) = Stage1FrozenFieldCatalog::from_session(session) else {
        return false;
    };
    let mut expected = BTreeMap::new();
    let Ok(applicable) = catalog.fields_for_target(target) else {
        return false;
    };
    for frozen in applicable {
        let Ok(contract_hash) = digest(&frozen.field) else {
            return false;
        };
        expected.insert(frozen.field.field_id.as_str(), contract_hash);
    }
    if target.research_status != ResourceStage1ResearchStatus::IdentityException
        && fields.iter().any(|field| {
            field.target_id == target.target_id && !expected.contains_key(field.field_id.as_str())
        })
    {
        return false;
    }
    let target_fields = fields
        .iter()
        .filter(|field| {
            field.target_id == target.target_id && expected.contains_key(field.field_id.as_str())
        })
        .collect::<Vec<_>>();
    if target_fields.len() != expected.len() {
        return false;
    }
    let mut actual_ids = BTreeSet::new();
    for field in target_fields {
        let Some(expected_hash) = expected.get(field.field_id.as_str()) else {
            return false;
        };
        if field.validate().is_err()
            || field.session_id != session.session_id
            || field.generation != session.generation
            || field.field_contract_sha256 != *expected_hash
            || field.research_revision_sha256.is_none()
            || !actual_ids.insert(field.field_id.as_str())
        {
            return false;
        }
        if requires_verification {
            if field.verification_revision_sha256.is_none()
                || field.verification_state == ResourceStage1VerificationState::Pending
            {
                return false;
            }
        } else if field.verification_revision_sha256.is_some()
            || field.verification_state != ResourceStage1VerificationState::Pending
        {
            return false;
        }
    }
    actual_ids.len() == expected.len()
}

fn require_target_session(
    session: &ResourceStage1Session,
    target: &ResourceStage1PendingFactTarget,
) -> Result<(), Stage1DirectError> {
    session
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    target
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidSession))?;
    if target.session_id != session.session_id {
        return Err(error(Stage1DirectErrorKind::SessionMismatch));
    }
    if target.generation != session.generation {
        return Err(error(Stage1DirectErrorKind::GenerationMismatch));
    }
    if session.confirmed_draft_revision != Some(target.source_draft_revision) {
        return Err(error(Stage1DirectErrorKind::TargetMismatch));
    }
    Ok(())
}

fn require_session_running(
    session: &ResourceStage1Session,
    expected_stage: ResourceStage1SessionStage,
) -> Result<(), Stage1DirectError> {
    if session.stage != expected_stage {
        return Err(error(Stage1DirectErrorKind::StageMismatch));
    }
    match session.status {
        ResourceStage1SessionStatus::Running => Ok(()),
        ResourceStage1SessionStatus::Paused => Err(error(Stage1DirectErrorKind::Paused)),
        _ => Err(error(Stage1DirectErrorKind::InvalidTransition)),
    }
}

fn require_session_running_any(session: &ResourceStage1Session) -> Result<(), Stage1DirectError> {
    if !matches!(
        session.stage,
        ResourceStage1SessionStage::Research | ResourceStage1SessionStage::Verification
    ) {
        return Err(error(Stage1DirectErrorKind::StageMismatch));
    }
    match session.status {
        ResourceStage1SessionStatus::Running => Ok(()),
        ResourceStage1SessionStatus::Paused => Err(error(Stage1DirectErrorKind::Paused)),
        _ => Err(error(Stage1DirectErrorKind::InvalidTransition)),
    }
}

fn require_session_active_or_paused(
    session: &ResourceStage1Session,
    expected_stage: ResourceStage1SessionStage,
) -> Result<(), Stage1DirectError> {
    if session.stage != expected_stage {
        return Err(error(Stage1DirectErrorKind::StageMismatch));
    }
    require_running_or_paused_from_running(session)
}

fn require_session_active_or_paused_any(
    session: &ResourceStage1Session,
) -> Result<(), Stage1DirectError> {
    if !matches!(
        session.stage,
        ResourceStage1SessionStage::Research | ResourceStage1SessionStage::Verification
    ) {
        return Err(error(Stage1DirectErrorKind::StageMismatch));
    }
    require_running_or_paused_from_running(session)
}

fn require_running_or_paused_from_running(
    session: &ResourceStage1Session,
) -> Result<(), Stage1DirectError> {
    match (session.status, session.paused_from_status) {
        (ResourceStage1SessionStatus::Running, None)
        | (ResourceStage1SessionStatus::Paused, Some(ResourceStage1SessionStatus::Running)) => {
            Ok(())
        }
        (ResourceStage1SessionStatus::Paused, _) => Err(error(Stage1DirectErrorKind::Paused)),
        _ => Err(error(Stage1DirectErrorKind::InvalidTransition)),
    }
}

fn require_active_binding(
    binding: &ResourceStage1RunBinding,
    session: &ResourceStage1Session,
    target: &ResourceStage1PendingFactTarget,
    expected_stage: ResourceStage1RunBindingStage,
) -> Result<(), Stage1DirectError> {
    require_binding_for_target(binding, session, target, expected_stage)?;
    if !matches!(
        binding.state,
        ResourceStage1RunBindingState::Submitted | ResourceStage1RunBindingState::Running
    ) {
        return Err(error(Stage1DirectErrorKind::InvalidTransition));
    }
    Ok(())
}

fn require_confirmed_binding(
    binding: &ResourceStage1RunBinding,
    session: &ResourceStage1Session,
    target: &ResourceStage1PendingFactTarget,
    expected_stage: ResourceStage1RunBindingStage,
) -> Result<(), Stage1DirectError> {
    require_binding_for_target(binding, session, target, expected_stage)?;
    if binding.state != ResourceStage1RunBindingState::Confirmed
        || binding.workbench_terminal_state.as_deref() != Some("succeeded")
        || binding.agent_finalize_sha256.is_none()
    {
        return Err(error(Stage1DirectErrorKind::MissingWorkbenchSuccess));
    }
    Ok(())
}

fn require_binding_for_target(
    binding: &ResourceStage1RunBinding,
    session: &ResourceStage1Session,
    target: &ResourceStage1PendingFactTarget,
    expected_stage: ResourceStage1RunBindingStage,
) -> Result<(), Stage1DirectError> {
    binding
        .validate()
        .map_err(|_| error(Stage1DirectErrorKind::InvalidBinding))?;
    if binding.session_id != session.session_id {
        return Err(error(Stage1DirectErrorKind::SessionMismatch));
    }
    if binding.target_id != target.target_id {
        return Err(error(Stage1DirectErrorKind::TargetMismatch));
    }
    if binding.stage != expected_stage {
        return Err(error(Stage1DirectErrorKind::StageMismatch));
    }
    Ok(())
}

fn increment_target_revision(
    target: &mut ResourceStage1PendingFactTarget,
) -> Result<(), Stage1DirectError> {
    target.row_revision = target
        .row_revision
        .checked_add(1)
        .ok_or_else(|| error(Stage1DirectErrorKind::InvalidSession))?;
    Ok(())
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
    use yichen_contracts::{ResourceStage1BoundaryState, ResourceStage1PendingResourceRelation};

    use super::*;
    use crate::stage1_direct::test_fixtures;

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

    fn active_binding(
        stage: ResourceStage1RunBindingStage,
        target_id: &str,
    ) -> ResourceStage1RunBinding {
        test_fixtures::binding(stage, target_id)
    }

    fn confirmed_binding(
        stage: ResourceStage1RunBindingStage,
        target_id: &str,
    ) -> ResourceStage1RunBinding {
        let mut binding = active_binding(stage, target_id);
        binding.state = ResourceStage1RunBindingState::Confirmed;
        binding.agent_finalize_sha256 = Some(test_fixtures::digest('9'));
        binding.workbench_terminal_state = Some("succeeded".to_owned());
        binding
    }

    fn finalized_research_target(
        session: &ResourceStage1Session,
        binding: &ResourceStage1RunBinding,
    ) -> ResourceStage1PendingFactTarget {
        let mut target = materialize_research_targets(session, &[confirmed_candidate()])
            .expect("target")
            .targets
            .pop()
            .expect("one target");
        target.research_status = ResourceStage1ResearchStatus::AgentFinalized;
        target.identity_state = ResourceStage1IdentityState::Confirmed;
        target.identity_candidate = Some(json!({"canonical_name": "Elden Ring"}));
        target.identity_research_revision_sha256 = Some(test_fixtures::digest('c'));
        target.classification_state = ResourceStage1ClassificationState::Known;
        target.classification_id = Some("resource.document".to_owned());
        target.classification_research_revision_sha256 = Some(test_fixtures::digest('d'));
        target.research_revision_sha256 = Some(test_fixtures::digest('e'));
        target.writer_research_run_id = Some(binding.public_run_id.clone());
        target
    }

    #[test]
    fn confirmed_boundary_materializes_complete_target_scoped_rows() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.status = ResourceStage1SessionStatus::Queued;
        session.confirmed_draft_revision = Some(1);
        let projection = materialize_research_targets(&session, &[confirmed_candidate()])
            .expect("confirmed A draft materializes B/C targets");

        assert_eq!(projection.targets.len(), 1);
        assert_eq!(projection.targets[0].target_id, "target_1");
        assert_eq!(
            projection.targets[0].research_status,
            ResourceStage1ResearchStatus::Queued
        );
        assert_eq!(projection.fields.len(), 1);
        assert_eq!(projection.fields[0].target_id, "target_1");
        assert_eq!(
            projection.fields[0].field_contract_sha256,
            digest(&session.field_catalog[0]).expect("field hash")
        );
    }

    #[test]
    fn paused_confirmed_boundary_materializes_rows_without_opening_research() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.status = ResourceStage1SessionStatus::Paused;
        session.paused_from_status = Some(ResourceStage1SessionStatus::Queued);
        session.confirmed_draft_revision = Some(1);

        let projection = materialize_research_targets(&session, &[confirmed_candidate()])
            .expect("A terminal handoff persists B/C rows while paused");

        assert_eq!(projection.targets.len(), 1);
        assert_eq!(
            projection.targets[0].research_status,
            ResourceStage1ResearchStatus::Queued
        );
        assert_eq!(session.status, ResourceStage1SessionStatus::Paused);
    }

    #[test]
    fn materialization_rejects_a_tampered_confirmed_candidate() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.status = ResourceStage1SessionStatus::Queued;
        let mut candidate = confirmed_candidate();
        candidate.mechanical_label = "tampered".to_owned();

        assert_eq!(
            materialize_research_targets(&session, &[candidate])
                .expect_err("stored A row hash must match")
                .kind(),
            Stage1DirectErrorKind::InvalidSession
        );
    }

    #[test]
    fn research_to_review_requires_one_confirmed_handoff_and_complete_fields() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.status = ResourceStage1SessionStatus::Queued;
        let projection = materialize_research_targets(&session, &[confirmed_candidate()])
            .expect("target projection");
        session.status = ResourceStage1SessionStatus::Running;
        let research_binding = active_binding(ResourceStage1RunBindingStage::Research, "target_1");
        let mut target = begin_research_target(&session, &research_binding, &projection.targets[0])
            .expect("B starts from its submitted binding");

        target.identity_state = ResourceStage1IdentityState::Confirmed;
        target.identity_candidate = Some(json!({"canonical_name": "Elden Ring"}));
        target.identity_research_revision_sha256 = Some(test_fixtures::digest('c'));
        target.classification_state = ResourceStage1ClassificationState::Known;
        target.classification_id = Some("resource.document".to_owned());
        target.classification_research_revision_sha256 = Some(test_fixtures::digest('d'));
        target.research_revision_sha256 = Some(test_fixtures::digest('e'));
        target.research_status = ResourceStage1ResearchStatus::AgentFinalized;
        target.writer_research_run_id = Some(research_binding.public_run_id.clone());

        assert_eq!(
            confirm_research_target(&session, &research_binding, &target)
                .expect_err("B agent finalization is not terminal success")
                .kind(),
            Stage1DirectErrorKind::MissingWorkbenchSuccess
        );
        let confirmed_research =
            confirmed_binding(ResourceStage1RunBindingStage::Research, "target_1");
        target = confirm_research_target(&session, &confirmed_research, &target)
            .expect("confirmed B result");
        assert_eq!(
            target.research_status,
            ResourceStage1ResearchStatus::Confirmed
        );
        assert_eq!(
            target.verification_status,
            ResourceStage1VerificationStatus::NotApplicable
        );
        assert_eq!(target.review_state, ResourceStage1ReviewState::Pending);

        let mut field = projection.fields[0].clone();
        field.research_state = ResourceStage1FactState::Known;
        field.candidate_value = Some(json!("Elden Ring (Main Theme)"));
        field.completeness = ResourceStage1FactCompleteness::Complete;
        field.research_revision_sha256 = Some(test_fixtures::digest('a'));
        field.row_revision = 2;

        assert!(session.validate().is_ok());
        assert!(target.validate().is_ok());
        assert!(field.validate().is_ok());
        assert!(fields_ready_for_target(
            &session,
            &target,
            &[field.clone()],
            false
        ));
        assert!(all_targets_ready_for_review(
            &session,
            &[target.clone()],
            &[field.clone()]
        ));
        field.research_revision_sha256 = None;
        assert!(!all_targets_ready_for_review(&session, &[target], &[field]));
    }

    #[test]
    fn pause_allows_an_existing_b_checkpoint_but_not_a_new_c_start() {
        let mut session = test_fixtures::session(ResourceStage1SessionStage::Research);
        session.status = ResourceStage1SessionStatus::Queued;
        let research_binding =
            confirmed_binding(ResourceStage1RunBindingStage::Research, "target_1");
        let target = finalized_research_target(&session, &research_binding);
        session.status = ResourceStage1SessionStatus::Paused;
        session.paused_from_status = Some(ResourceStage1SessionStatus::Running);

        let target = confirm_research_target(&session, &research_binding, &target)
            .expect("submitted B work reaches its deterministic checkpoint");
        let verification_binding =
            active_binding(ResourceStage1RunBindingStage::Verification, "target_1");
        assert_eq!(
            begin_verification_target(&session, &verification_binding, &target)
                .expect_err("pause blocks a new C start")
                .kind(),
            Stage1DirectErrorKind::Paused
        );
    }
}
