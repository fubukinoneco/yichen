use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use yichen_contracts::{
    ResourceBoundaryKind, ResourceIndexFactKey, ResourceIndexHumanFactOverride,
    ResourceIndexReviewBoundaryDecision, ResourceIndexReviewDecision,
    ResourceIndexReviewFactDecision, ResourceIndexReviewFactDraft,
    ResourceIndexReviewFactSchemaView, ResourceIndexReviewFactStructureAction,
    ResourceIndexReviewLoadResult, ResourceIndexReviewUnitSaveDecision,
    ResourceIndexReviewUnitView,
};

use crate::fact_review_queue::{
    ResourceIndexAcceptedFactReviewPayload, ResourceIndexPendingBoundaryReviewPayload,
    ResourceIndexPendingFactReviewPayload, ResourceIndexPendingReviewBody,
    build_accepted_fact_review_payload_with_items,
    resource_index_pending_boundary_automatic_sha256,
};
use crate::staged_execution_envelope::{
    ResourceStagedExecutionEnvelope, ResourceStagedExecutionPhase,
};
use crate::storage::{
    ResourceIndexPendingReviewRecord, ResourceIndexPendingReviewStatus,
    ResourceIndexPendingReviewUnitKind,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceIndexReviewConversionErrorKind {
    InvalidRecord,
    PayloadDigestMismatch,
    BindingConflict,
    WrongUnitKind,
    RecordNotPending,
    PatchTargetUnavailable,
    ScriptFactImmutable,
    InvalidReviewTime,
    IncompleteReview,
    IncompleteDraft,
    StructureTransitionRequired,
    Overflow,
    ConversionFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceIndexReviewConversionError {
    kind: ResourceIndexReviewConversionErrorKind,
}

impl ResourceIndexReviewConversionError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexReviewConversionErrorKind {
        self.kind
    }
}

impl fmt::Display for ResourceIndexReviewConversionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "resource review conversion error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ResourceIndexReviewConversionError {}

/// Backend-only transition input for a complete boundary decision. It retains
/// the private projection needed by the executor but is intentionally not an
/// IPC contract and is never a published Stage 1 fact payload.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceIndexValidatedBoundaryReviewTransition {
    pub owner_id: String,
    pub entry_id: String,
    pub unit_id: String,
    pub batch_id: String,
    pub parent_run_id: String,
    pub runtime_session_id: String,
    pub pending_payload_sha256: String,
    pub expected_queue_revision: u64,
    pub boundary: ResourceIndexPendingBoundaryReviewPayload,
    pub parent_envelope: ResourceStagedExecutionEnvelope,
    pub decision: ResourceIndexReviewBoundaryDecision,
}

/// Backend-only request to atomically replace one complete Fact review unit
/// after a human structural decision. It is never a publishable payload.
#[derive(Debug, Clone, PartialEq)]
pub struct ResourceIndexValidatedFactStructureTransition {
    pub owner_id: String,
    pub entry_id: String,
    pub unit_id: String,
    pub batch_id: String,
    pub parent_run_id: String,
    pub runtime_session_id: String,
    pub pending_payload_sha256: String,
    pub expected_queue_revision: u64,
    pub fact: ResourceIndexPendingFactReviewPayload,
    pub parent_envelope: ResourceStagedExecutionEnvelope,
    pub action: ResourceIndexReviewFactStructureAction,
}

/// Converts validated PostgreSQL queue records into the only shape exposed to
/// the review UI. In particular, a boundary's internal projection and parent
/// execution envelope remain backend-only.
pub fn resource_index_review_load_result_from_records(
    records: &[ResourceIndexPendingReviewRecord],
    frozen_fact_schemas: &BTreeMap<String, ResourceIndexReviewFactSchemaView>,
) -> Result<ResourceIndexReviewLoadResult, ResourceIndexReviewConversionError> {
    let mut units = records
        .iter()
        .map(resource_index_review_unit_view_from_record)
        .collect::<Result<Vec<_>, _>>()?;
    for unit in &mut units {
        if let ResourceIndexReviewUnitView::Fact {
            unit_id,
            frozen_schema,
            ..
        } = unit
        {
            *frozen_schema = Some(
                frozen_fact_schemas
                    .get(unit_id)
                    .cloned()
                    .ok_or_else(|| error(ResourceIndexReviewConversionErrorKind::InvalidRecord))?,
            );
        }
    }
    units.sort_by(|left, right| {
        (left.completed_at_unix_ms(), left.entry_id(), left.unit_id()).cmp(&(
            right.completed_at_unix_ms(),
            right.entry_id(),
            right.unit_id(),
        ))
    });
    let result = ResourceIndexReviewLoadResult {
        review_required: !units.is_empty(),
        units,
        stage1_direct_reviews: Vec::new(),
        stage1_direct_structure_reviews: Vec::new(),
        invalid_entries: Vec::new(),
    };
    result
        .validate()
        .map_err(|_| error(ResourceIndexReviewConversionErrorKind::InvalidRecord))?;
    Ok(result)
}

pub fn resource_index_review_unit_view_from_record(
    record: &ResourceIndexPendingReviewRecord,
) -> Result<ResourceIndexReviewUnitView, ResourceIndexReviewConversionError> {
    record
        .payload
        .validate()
        .map_err(|_| error(ResourceIndexReviewConversionErrorKind::InvalidRecord))?;
    let payload_sha256 = record
        .payload
        .canonical_sha256()
        .map_err(|_| error(ResourceIndexReviewConversionErrorKind::InvalidRecord))?;
    if record.payload_sha256 != payload_sha256 {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::PayloadDigestMismatch,
        ));
    }

    let view = match &record.payload.body {
        ResourceIndexPendingReviewBody::Fact(fact) => {
            let expected_kind = if fact.review_unit.containing_group.is_some() {
                ResourceIndexPendingReviewUnitKind::ContainingGroupFact
            } else {
                ResourceIndexPendingReviewUnitKind::StandaloneFact
            };
            if record.unit_kind != expected_kind
                || record.unit_id != fact.review_unit.unit_id
                || record.group_machine_key != fact.review_unit.internal_group_key
                || record.item_ids != fact.review_unit.item_ids
                || record.source_fingerprint_sha256 != fact.review_unit.source_fingerprint_sha256
            {
                return Err(error(
                    ResourceIndexReviewConversionErrorKind::BindingConflict,
                ));
            }
            ResourceIndexReviewUnitView::Fact {
                entry_id: record.entry_id.clone(),
                unit_id: record.unit_id.clone(),
                payload_sha256,
                automatic_payload_sha256:
                    crate::fact_review_queue::resource_index_pending_fact_automatic_sha256(
                        &record.payload,
                    )
                    .map_err(|_| error(ResourceIndexReviewConversionErrorKind::InvalidRecord))?,
                package_name: fact.source_snapshot.package_name.clone(),
                completed_at_unix_ms: fact.review_unit.completed_at_unix_ms,
                review_unit: fact.review_unit.clone(),
                items: fact.items.clone(),
                fact_snapshot: fact.fact_snapshot.clone(),
                search_diagnostics: fact.search_diagnostics.clone(),
                frozen_schema: None,
                review_draft: fact.review_draft.clone(),
            }
        }
        ResourceIndexPendingReviewBody::Boundary(boundary) => {
            let expected_unit_id = format!("boundary-review-{}", boundary.boundary_fence_sha256);
            let expected_group_key = format!("boundary-group-{}", boundary.boundary_fence_sha256);
            if record.unit_kind != ResourceIndexPendingReviewUnitKind::Boundary
                || record.unit_id != expected_unit_id
                || record.group_machine_key != expected_group_key
                || !record.item_ids.is_empty()
                || record.source_fingerprint_sha256 != boundary.projection.source_fingerprint_sha256
            {
                return Err(error(
                    ResourceIndexReviewConversionErrorKind::BindingConflict,
                ));
            }
            ResourceIndexReviewUnitView::Boundary {
                entry_id: record.entry_id.clone(),
                unit_id: record.unit_id.clone(),
                payload_sha256,
                automatic_payload_sha256: resource_index_pending_boundary_automatic_sha256(
                    &record.payload,
                )
                .map_err(|_| error(ResourceIndexReviewConversionErrorKind::InvalidRecord))?,
                package_name: boundary.source_snapshot.package_name.clone(),
                completed_at_unix_ms: boundary.completed_at_unix_ms,
                review_entries: boundary.review_entries.clone(),
                review_draft: boundary.review_draft.clone(),
            }
        }
    };
    view.validate()
        .map_err(|_| error(ResourceIndexReviewConversionErrorKind::InvalidRecord))?;
    Ok(view)
}

/// Applies one exact queue-bound fact decision without touching PostgreSQL or
/// the YCR. The caller may publish the returned accepted payload only after its
/// own storage claim succeeds.
pub fn resource_index_accepted_fact_from_save_decision(
    record: &ResourceIndexPendingReviewRecord,
    decision: &ResourceIndexReviewUnitSaveDecision,
    reviewed_at_unix_ms: u64,
) -> Result<ResourceIndexAcceptedFactReviewPayload, ResourceIndexReviewConversionError> {
    let view = resource_index_review_unit_view_from_record(record)?;
    decision
        .validate()
        .map_err(|_| error(ResourceIndexReviewConversionErrorKind::ConversionFailed))?;
    if decision.entry_id != view.entry_id()
        || decision.unit_id != view.unit_id()
        || decision.payload_sha256 != view.payload_sha256()
    {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::BindingConflict,
        ));
    }
    if !matches!(
        (&decision.decision, &view),
        (
            ResourceIndexReviewDecision::Fact(_),
            ResourceIndexReviewUnitView::Fact { .. }
        ) | (
            ResourceIndexReviewDecision::Boundary(_),
            ResourceIndexReviewUnitView::Boundary { .. }
        )
    ) {
        return Err(error(ResourceIndexReviewConversionErrorKind::WrongUnitKind));
    }
    if record.status != ResourceIndexPendingReviewStatus::Pending {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::RecordNotPending,
        ));
    }
    let (
        ResourceIndexReviewDecision::Fact(fact_decision),
        ResourceIndexPendingReviewBody::Fact(fact),
    ) = (&decision.decision, &record.payload.body)
    else {
        return Err(error(ResourceIndexReviewConversionErrorKind::WrongUnitKind));
    };
    if fact_decision.structure_action.is_some() {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::StructureTransitionRequired,
        ));
    }
    if reviewed_at_unix_ms == 0 || reviewed_at_unix_ms < fact.review_unit.completed_at_unix_ms {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::InvalidReviewTime,
        ));
    }
    if fact_decision.field_overrides.iter().any(|patch| {
        patch.provenance.recorded_at_unix_ms < fact.review_unit.completed_at_unix_ms
            || patch.provenance.recorded_at_unix_ms > reviewed_at_unix_ms
    }) || fact_decision.classification_overrides.iter().any(|patch| {
        patch.provenance.recorded_at_unix_ms < fact.review_unit.completed_at_unix_ms
            || patch.provenance.recorded_at_unix_ms > reviewed_at_unix_ms
    }) {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::InvalidReviewTime,
        ));
    }
    let effective_decision =
        merge_review_draft_with_save_decision(fact.review_draft.as_ref(), fact_decision)?;

    let mut reviewed_items = fact.items.clone();
    for patch in &effective_decision.item_instruction_updates {
        let index = reviewed_items
            .binary_search_by(|item| item.item_id.cmp(&patch.item_id))
            .map_err(|_| error(ResourceIndexReviewConversionErrorKind::PatchTargetUnavailable))?;
        reviewed_items[index].indexing_note = patch.indexing_note.clone();
    }
    for item in &reviewed_items {
        item.validate()
            .map_err(|_| error(ResourceIndexReviewConversionErrorKind::ConversionFailed))?;
    }

    let mut reviewed_snapshot = fact.fact_snapshot.clone();
    let generated_keys = reviewed_snapshot
        .generated_values
        .iter()
        .map(|fact| ResourceIndexFactKey {
            item_id: fact.item_id.clone(),
            field_id: fact.value.field_id.clone(),
        })
        .collect::<BTreeSet<_>>();
    let script_keys = reviewed_snapshot
        .script_values
        .iter()
        .map(|fact| ResourceIndexFactKey {
            item_id: fact.item_id.clone(),
            field_id: fact.value.field_id.clone(),
        })
        .collect::<BTreeSet<_>>();
    let mut human = reviewed_snapshot
        .human_overrides
        .iter()
        .cloned()
        .map(|fact| {
            (
                ResourceIndexFactKey {
                    item_id: fact.item_id.clone(),
                    field_id: fact.value.field_id.clone(),
                },
                fact,
            )
        })
        .collect::<BTreeMap<_, _>>();
    for patch in &effective_decision.field_overrides {
        let key = ResourceIndexFactKey {
            item_id: patch.item_id.clone(),
            field_id: patch.field_id.clone(),
        };
        if script_keys.contains(&key) {
            return Err(error(
                ResourceIndexReviewConversionErrorKind::ScriptFactImmutable,
            ));
        }
        if !generated_keys.contains(&key) {
            return Err(error(
                ResourceIndexReviewConversionErrorKind::PatchTargetUnavailable,
            ));
        }
        if let Some(replacement) = &patch.replacement {
            human.insert(
                key,
                ResourceIndexHumanFactOverride {
                    item_id: patch.item_id.clone(),
                    value: replacement.clone(),
                    provenance: patch.provenance.clone(),
                },
            );
        } else {
            human.remove(&key);
        }
    }
    reviewed_snapshot.human_overrides = human.into_values().collect();

    for patch in &effective_decision.classification_overrides {
        let index = reviewed_snapshot
            .classifications
            .binary_search_by(|classification| classification.item_id.cmp(&patch.item_id))
            .map_err(|_| error(ResourceIndexReviewConversionErrorKind::PatchTargetUnavailable))?;
        reviewed_snapshot.classifications[index].human_override = patch.replacement.clone();
    }
    reviewed_snapshot.revision = reviewed_snapshot
        .revision
        .checked_add(1)
        .ok_or_else(|| error(ResourceIndexReviewConversionErrorKind::Overflow))?;
    reviewed_snapshot.captured_at_unix_ms = reviewed_snapshot
        .captured_at_unix_ms
        .max(reviewed_at_unix_ms);
    reviewed_snapshot.requires_review = false;
    reviewed_snapshot
        .validate()
        .map_err(|_| error(ResourceIndexReviewConversionErrorKind::ConversionFailed))?;
    if !reviewed_snapshot.is_review_complete() {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::IncompleteReview,
        ));
    }

    build_accepted_fact_review_payload_with_items(
        &record.payload,
        reviewed_items,
        reviewed_snapshot,
    )
    .map_err(|_| error(ResourceIndexReviewConversionErrorKind::ConversionFailed))
}

fn merge_review_draft_with_save_decision(
    draft: Option<&ResourceIndexReviewFactDraft>,
    decision: &ResourceIndexReviewFactDecision,
) -> Result<ResourceIndexReviewFactDecision, ResourceIndexReviewConversionError> {
    let mut field_overrides = draft
        .into_iter()
        .flat_map(|draft| draft.decision.field_overrides.iter().cloned())
        .map(|patch| ((patch.item_id.clone(), patch.field_id.clone()), patch))
        .collect::<BTreeMap<_, _>>();
    let mut classification_overrides = draft
        .into_iter()
        .flat_map(|draft| draft.decision.classification_overrides.iter().cloned())
        .map(|patch| (patch.item_id.clone(), patch))
        .collect::<BTreeMap<_, _>>();
    let mut item_instruction_updates = draft
        .into_iter()
        .flat_map(|draft| draft.decision.item_instruction_updates.iter().cloned())
        .map(|patch| (patch.item_id.clone(), patch))
        .collect::<BTreeMap<_, _>>();
    for patch in &decision.field_overrides {
        field_overrides.insert(
            (patch.item_id.clone(), patch.field_id.clone()),
            patch.clone(),
        );
    }
    for patch in &decision.classification_overrides {
        classification_overrides.insert(patch.item_id.clone(), patch.clone());
    }
    for patch in &decision.item_instruction_updates {
        item_instruction_updates.insert(patch.item_id.clone(), patch.clone());
    }

    if draft.is_some_and(|draft| {
        draft.cleared_field_keys.iter().any(|key| {
            !field_overrides
                .get(&(key.item_id.clone(), key.field_id.clone()))
                .is_some_and(|patch| {
                    patch
                        .replacement
                        .as_ref()
                        .is_some_and(|value| value.status.passes_review())
                })
        }) || draft.cleared_classification_item_ids.iter().any(|item_id| {
            !classification_overrides
                .get(item_id)
                .and_then(|patch| patch.replacement.as_ref())
                .is_some_and(|value| value.status.passes_review())
        })
    }) {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::IncompleteDraft,
        ));
    }

    let merged = ResourceIndexReviewFactDecision {
        structure_action: None,
        field_overrides: field_overrides.into_values().collect(),
        classification_overrides: classification_overrides.into_values().collect(),
        item_instruction_updates: item_instruction_updates.into_values().collect(),
        review_acknowledgements: None,
    };
    merged
        .validate()
        .map_err(|_| error(ResourceIndexReviewConversionErrorKind::ConversionFailed))?;
    Ok(merged)
}

/// Validates a queue-bound Fact structural choice without publishing or
/// rescanning. The caller must re-verify the frozen source fence, materialize
/// the new boundary, and replace the entire old queue unit atomically.
pub fn resource_index_fact_structure_transition_from_save_decision(
    record: &ResourceIndexPendingReviewRecord,
    decision: &ResourceIndexReviewUnitSaveDecision,
) -> Result<ResourceIndexValidatedFactStructureTransition, ResourceIndexReviewConversionError> {
    let view = resource_index_review_unit_view_from_record(record)?;
    decision
        .validate()
        .map_err(|_| error(ResourceIndexReviewConversionErrorKind::ConversionFailed))?;
    if decision.entry_id != view.entry_id()
        || decision.unit_id != view.unit_id()
        || decision.payload_sha256 != view.payload_sha256()
    {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::BindingConflict,
        ));
    }
    if record.status != ResourceIndexPendingReviewStatus::Pending {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::RecordNotPending,
        ));
    }
    if record.revision == 0
        || record.publish_token.is_some()
        || record.created_at_unix_ms == 0
        || record.updated_at_unix_ms < record.created_at_unix_ms
        || !valid_internal_identifier(&record.owner_id)
        || !valid_internal_identifier(&record.batch_id)
        || !valid_internal_identifier(&record.parent_run_id)
        || !valid_internal_identifier(&record.runtime_session_id)
    {
        return Err(error(ResourceIndexReviewConversionErrorKind::InvalidRecord));
    }
    let (
        ResourceIndexReviewDecision::Fact(fact_decision),
        ResourceIndexPendingReviewBody::Fact(fact),
    ) = (&decision.decision, &record.payload.body)
    else {
        return Err(error(ResourceIndexReviewConversionErrorKind::WrongUnitKind));
    };
    let action = fact_decision.structure_action.as_ref().ok_or_else(|| {
        error(ResourceIndexReviewConversionErrorKind::StructureTransitionRequired)
    })?;
    match action {
        ResourceIndexReviewFactStructureAction::DiscardPendingUnit => {
            return Err(error(
                ResourceIndexReviewConversionErrorKind::StructureTransitionRequired,
            ));
        }
        ResourceIndexReviewFactStructureAction::ExpandItemsOneLevel { item_ids } => {
            for item_id in item_ids {
                let item = fact
                    .items
                    .binary_search_by(|item| item.item_id.cmp(item_id))
                    .ok()
                    .and_then(|index| fact.items.get(index))
                    .ok_or_else(|| {
                        error(ResourceIndexReviewConversionErrorKind::PatchTargetUnavailable)
                    })?;
                if item.boundary_kind != Some(ResourceBoundaryKind::Directory) {
                    return Err(error(
                        ResourceIndexReviewConversionErrorKind::PatchTargetUnavailable,
                    ));
                }
            }
        }
        ResourceIndexReviewFactStructureAction::CollapseContainingGroup => {
            if fact.review_unit.containing_group.is_none()
                || fact.review_scope.containing_group.is_none()
            {
                return Err(error(
                    ResourceIndexReviewConversionErrorKind::PatchTargetUnavailable,
                ));
            }
        }
    }

    let parent_envelope =
        serde_json::from_value::<ResourceStagedExecutionEnvelope>(record.parent_envelope.clone())
            .map_err(|_| error(ResourceIndexReviewConversionErrorKind::InvalidRecord))?;
    parent_envelope
        .validate()
        .map_err(|_| error(ResourceIndexReviewConversionErrorKind::InvalidRecord))?;
    let ResourceStagedExecutionPhase::ReviewReady {
        boundary,
        plan,
        completed_unit_ids,
    } = &parent_envelope.phase
    else {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::BindingConflict,
        ));
    };
    let plan_entry = plan
        .entries
        .iter()
        .find(|entry| entry.unit_id == record.unit_id)
        .ok_or_else(|| error(ResourceIndexReviewConversionErrorKind::BindingConflict))?;
    if parent_envelope.binding.entry_id != record.entry_id
        || parent_envelope.binding.run_id != record.parent_run_id
        || parent_envelope.binding.root.package_name != fact.source_snapshot.package_name
        || parent_envelope.binding.credential.credential_revision
            != fact.source_snapshot.credential_revision
        || boundary.projection.requires_review
        || !boundary.review.is_empty()
        || boundary.projection.source_fingerprint_sha256
            != fact.review_unit.source_fingerprint_sha256
        || completed_unit_ids.len() != plan.entries.len()
        || completed_unit_ids
            .iter()
            .zip(&plan.entries)
            .any(|(completed, entry)| completed != &entry.unit_id)
        || plan_entry.unit_run_id != fact.review_unit.origin_run_id
        || plan_entry.item_ids != fact.review_unit.item_ids
        || plan_entry.containing_group != fact.review_unit.containing_group
        || plan_entry.internal_group_key != fact.review_unit.internal_group_key
    {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::BindingConflict,
        ));
    }
    Ok(ResourceIndexValidatedFactStructureTransition {
        owner_id: record.owner_id.clone(),
        entry_id: record.entry_id.clone(),
        unit_id: record.unit_id.clone(),
        batch_id: record.batch_id.clone(),
        parent_run_id: record.parent_run_id.clone(),
        runtime_session_id: record.runtime_session_id.clone(),
        pending_payload_sha256: record.payload_sha256.clone(),
        expected_queue_revision: record.revision,
        fact: fact.clone(),
        parent_envelope,
        action: action.clone(),
    })
}

pub fn resource_index_boundary_transition_from_save_decision(
    record: &ResourceIndexPendingReviewRecord,
    decision: &ResourceIndexReviewUnitSaveDecision,
) -> Result<ResourceIndexValidatedBoundaryReviewTransition, ResourceIndexReviewConversionError> {
    let view = resource_index_review_unit_view_from_record(record)?;
    decision
        .validate()
        .map_err(|_| error(ResourceIndexReviewConversionErrorKind::ConversionFailed))?;
    if decision.entry_id != view.entry_id()
        || decision.unit_id != view.unit_id()
        || decision.payload_sha256 != view.payload_sha256()
    {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::BindingConflict,
        ));
    }
    if record.status != ResourceIndexPendingReviewStatus::Pending {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::RecordNotPending,
        ));
    }
    if record.revision == 0
        || record.publish_token.is_some()
        || record.created_at_unix_ms == 0
        || record.updated_at_unix_ms < record.created_at_unix_ms
        || !valid_internal_identifier(&record.owner_id)
        || !valid_internal_identifier(&record.batch_id)
        || !valid_internal_identifier(&record.parent_run_id)
        || !valid_internal_identifier(&record.runtime_session_id)
    {
        return Err(error(ResourceIndexReviewConversionErrorKind::InvalidRecord));
    }
    let (
        ResourceIndexReviewDecision::Boundary(boundary_decision),
        ResourceIndexPendingReviewBody::Boundary(boundary),
        ResourceIndexReviewUnitView::Boundary { review_entries, .. },
    ) = (&decision.decision, &record.payload.body, &view)
    else {
        return Err(error(ResourceIndexReviewConversionErrorKind::WrongUnitKind));
    };
    boundary_decision
        .validate_against_entries(review_entries)
        .map_err(|_| error(ResourceIndexReviewConversionErrorKind::IncompleteReview))?;
    let parent_envelope =
        serde_json::from_value::<ResourceStagedExecutionEnvelope>(record.parent_envelope.clone())
            .map_err(|_| error(ResourceIndexReviewConversionErrorKind::InvalidRecord))?;
    parent_envelope
        .validate()
        .map_err(|_| error(ResourceIndexReviewConversionErrorKind::InvalidRecord))?;
    let ResourceStagedExecutionPhase::BoundaryReviewReady {
        boundary: parent_boundary,
    } = &parent_envelope.phase
    else {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::BindingConflict,
        ));
    };
    if parent_envelope.binding.entry_id != record.entry_id
        || parent_envelope.binding.run_id != record.parent_run_id
        || parent_envelope.binding.run_id != boundary.origin_run_id
        || parent_envelope.binding.root.package_name != boundary.source_snapshot.package_name
        || parent_envelope.binding.credential.credential_revision
            != boundary.source_snapshot.credential_revision
        || parent_boundary.projection != boundary.projection
        || parent_boundary.review != boundary.review_entries
    {
        return Err(error(
            ResourceIndexReviewConversionErrorKind::BindingConflict,
        ));
    }
    Ok(ResourceIndexValidatedBoundaryReviewTransition {
        owner_id: record.owner_id.clone(),
        entry_id: record.entry_id.clone(),
        unit_id: record.unit_id.clone(),
        batch_id: record.batch_id.clone(),
        parent_run_id: record.parent_run_id.clone(),
        runtime_session_id: record.runtime_session_id.clone(),
        pending_payload_sha256: record.payload_sha256.clone(),
        expected_queue_revision: record.revision,
        boundary: boundary.clone(),
        parent_envelope,
        decision: boundary_decision.clone(),
    })
}

fn valid_internal_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.is_ascii()
        && !value.chars().any(char::is_whitespace)
}

const fn error(kind: ResourceIndexReviewConversionErrorKind) -> ResourceIndexReviewConversionError {
    ResourceIndexReviewConversionError { kind }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yichen_contracts::{
        LlmToolboxRoute, LlmWebSearchProvider, RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID,
        RESOURCE_INDEX_STAGE_SCHEMA_VERSION, ResourceBoundaryKind, ResourceIndexBoundaryResolution,
        ResourceIndexBoundaryResolutionPatch, ResourceIndexClassificationFact,
        ResourceIndexClassificationValue, ResourceIndexFactOverridePatch,
        ResourceIndexFactProvenance, ResourceIndexFactProvenanceKind, ResourceIndexFactSnapshot,
        ResourceIndexFieldValue, ResourceIndexFieldValueStatus, ResourceIndexGeneratedFactValue,
        ResourceIndexItemInstructionPatch, ResourceIndexPipelineFieldCardinality,
        ResourceIndexPipelineFieldValueType, ResourceIndexPipelineUnknownPolicy,
        ResourceIndexReviewBoundaryDecision, ResourceIndexReviewClassificationOptionView,
        ResourceIndexReviewFactDecision, ResourceIndexReviewFactFieldContractView,
        ResourceIndexReviewFactFieldScope, ResourceIndexReviewFactSchemaView,
        ResourceIndexReviewSearchDiagnostic, ResourceIndexReviewSearchDiagnostics,
        ResourceIndexReviewSearchKind, ResourceIndexReviewSearchOutcome,
        ResourceIndexReviewSearchQueryOrigin, ResourceIndexReviewSearchRelevanceMode,
        ResourceIndexReviewSearchResultDisposition, ResourceIndexReviewSearchResultSummary,
        ResourceIndexSourceSnapshot, ResourceIndexStageExecutionMode,
        ResourceManagerFactCompleteness, ResourceManagerItemLlmSemantics,
        ResourceManagerItemScriptFacts, ResourceManagerPackageLlmSemantics,
        ResourceManagerPackageScriptFacts, ResourceManagerResourceItem,
        ResourceManagerSemanticProvenance, ResourceManagerSourceRef,
    };

    use super::*;
    use crate::fact_review_queue::{
        attach_resource_index_pending_fact_search_diagnostics,
        build_pending_boundary_review_payload, build_pending_fact_review_payload,
        publish_reviewed_fact_payloads,
    };
    use crate::fact_review_unit::{
        ResourceIndexFactReviewUnitScope, build_resource_index_fact_review_units,
        resource_index_fact_review_internal_group_key,
    };
    use crate::resource_boundary_index::{
        ResourceBoundaryIndexProjection, ResourceBoundaryObservedFence,
        ResourceBoundaryReviewEntry, resource_boundary_source_fingerprint_sha256,
    };
    use crate::staged_execution_envelope::{
        RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION,
        RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_ID,
        RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION, ResourceStagedBoundaryHandoff,
        ResourceStagedExecutionBinding, ResourceStagedExecutionCredentialBinding,
        ResourceStagedExecutionRootBinding,
    };

    fn model_provenance(run_id: &str) -> ResourceIndexFactProvenance {
        ResourceIndexFactProvenance {
            kind: ResourceIndexFactProvenanceKind::ModelGenerated,
            producer_id: "resource.fact_model".to_owned(),
            run_id: Some(run_id.to_owned()),
            model_ref: Some("ollama/model".to_owned()),
            source_urls: Vec::new(),
            recorded_at_unix_ms: 10,
        }
    }

    fn human_provenance(recorded_at_unix_ms: u64) -> ResourceIndexFactProvenance {
        ResourceIndexFactProvenance {
            kind: ResourceIndexFactProvenanceKind::HumanOverride,
            producer_id: "resource.review_user".to_owned(),
            run_id: None,
            model_ref: None,
            source_urls: Vec::new(),
            recorded_at_unix_ms,
        }
    }

    fn item(item_id: &str, containing_group: Option<&str>) -> ResourceManagerResourceItem {
        let boundary_path = containing_group.map_or_else(
            || format!("{item_id}.bin"),
            |group| format!("{group}/{item_id}.bin"),
        );
        ResourceManagerResourceItem {
            item_id: item_id.to_owned(),
            source_labels: vec![format!("{item_id}.bin")],
            boundary_kind: Some(ResourceBoundaryKind::SingleFile),
            containing_group: containing_group.map(str::to_owned),
            indexing_note: String::new(),
            source_refs: vec![ResourceManagerSourceRef {
                relative_ref: boundary_path,
                role: "resource_boundary".to_owned(),
            }],
            script_facts: ResourceManagerItemScriptFacts {
                total_size_bytes: 1,
                modified_at_unix_ms: None,
                inspected_at_unix_ms: 5,
                detected_formats: Vec::new(),
                facets: Vec::new(),
                completeness: ResourceManagerFactCompleteness::Complete,
                lightweight_technical: None,
            },
            llm_semantics: ResourceManagerItemLlmSemantics::default(),
            knowledge_indexed: false,
            information_indexed: false,
        }
    }

    fn source_snapshot() -> ResourceIndexSourceSnapshot {
        ResourceIndexSourceSnapshot {
            package_name: "Package".to_owned(),
            credential_revision: 1,
            folder_modified_at_unix_ms: Some(2),
            total_size_bytes: Some(3),
            captured_at_unix_ms: 5,
        }
    }

    fn package_script_facts() -> ResourceManagerPackageScriptFacts {
        ResourceManagerPackageScriptFacts {
            boundary_kind: ResourceBoundaryKind::Directory,
            primary_entry_ref: ".".to_owned(),
            folder_modified_at_unix_ms: Some(2),
            indexed_folder_modified_at_unix_ms: Some(2),
            total_size_bytes: Some(3),
            observed_at_unix_ms: 5,
            extractor_id: "resource.test".to_owned(),
            extractor_version: "1".to_owned(),
            completeness: ResourceManagerFactCompleteness::Complete,
        }
    }

    fn package_semantics(run_id: &str) -> ResourceManagerPackageLlmSemantics {
        ResourceManagerPackageLlmSemantics {
            provenance: Some(ResourceManagerSemanticProvenance {
                run_id: run_id.to_owned(),
                producer: "resource.fact_model".to_owned(),
                model_ref: Some("ollama/model".to_owned()),
                generated_at_unix_ms: 10,
            }),
            ..Default::default()
        }
    }

    fn snapshot(
        item_ids: &[&str],
        status: ResourceIndexFieldValueStatus,
    ) -> ResourceIndexFactSnapshot {
        let item_ids = item_ids
            .iter()
            .map(|item_id| (*item_id).to_owned())
            .collect::<Vec<_>>();
        ResourceIndexFactSnapshot {
            schema_id: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
            revision: 1,
            generation: 1,
            credential_revision: 1,
            source_fingerprint_sha256: "a".repeat(64),
            item_ids: item_ids.clone(),
            required_facts: item_ids
                .iter()
                .map(|item_id| ResourceIndexFactKey {
                    item_id: Some(item_id.clone()),
                    field_id: "identity.title".to_owned(),
                })
                .collect(),
            script_values: Vec::new(),
            generated_values: item_ids
                .iter()
                .map(|item_id| ResourceIndexGeneratedFactValue {
                    item_id: Some(item_id.clone()),
                    value: ResourceIndexFieldValue {
                        field_id: "identity.title".to_owned(),
                        status,
                        values: if status == ResourceIndexFieldValueStatus::Known {
                            vec![json!(format!("Title {item_id}"))]
                        } else {
                            Vec::new()
                        },
                        evidence_urls: Vec::new(),
                    },
                    provenance: model_provenance("run-1"),
                })
                .collect(),
            human_overrides: Vec::new(),
            classifications: item_ids
                .iter()
                .map(|item_id| ResourceIndexClassificationFact {
                    item_id: item_id.clone(),
                    generated: ResourceIndexClassificationValue {
                        status: ResourceIndexFieldValueStatus::Known,
                        classification_id: Some("document.artbook".to_owned()),
                        confidence_basis_points: Some(9_000),
                        rationale: Some("Fixture".to_owned()),
                        provenance: model_provenance("run-1"),
                    },
                    human_override: None,
                })
                .collect(),
            requires_review: true,
            captured_at_unix_ms: 10,
        }
    }

    fn fact_record(
        item_ids: &[&str],
        containing_group: Option<&str>,
        status: ResourceIndexFieldValueStatus,
    ) -> ResourceIndexPendingReviewRecord {
        let items = item_ids
            .iter()
            .map(|item_id| item(item_id, containing_group))
            .collect::<Vec<_>>();
        let boundary_relative_paths = items
            .iter()
            .map(|item| item.source_refs[0].relative_ref.clone())
            .collect::<Vec<_>>();
        let item_ids_owned = items
            .iter()
            .map(|item| item.item_id.clone())
            .collect::<Vec<_>>();
        let scope = ResourceIndexFactReviewUnitScope {
            internal_group_key: resource_index_fact_review_internal_group_key(
                containing_group,
                &boundary_relative_paths,
            )
            .expect("group key"),
            item_ids: item_ids_owned,
            boundary_relative_paths,
            containing_group: containing_group.map(str::to_owned),
        };
        let snapshot = snapshot(item_ids, status);
        let units = build_resource_index_fact_review_units(
            &items,
            &snapshot,
            std::slice::from_ref(&scope),
            "run-1",
            20,
        )
        .expect("review units");
        let payload = build_pending_fact_review_payload(
            &source_snapshot(),
            &package_script_facts(),
            &package_semantics("run-1"),
            &items,
            &snapshot,
            std::slice::from_ref(&scope),
            &units[0],
        )
        .expect("pending payload");
        let payload_sha256 = payload.canonical_sha256().expect("payload digest");
        let fact = payload.as_fact().expect("fact");
        ResourceIndexPendingReviewRecord {
            owner_id: "owner-1".to_owned(),
            unit_id: fact.review_unit.unit_id.clone(),
            entry_id: "entry-1".to_owned(),
            batch_id: "batch-1".to_owned(),
            parent_run_id: "run-1".to_owned(),
            runtime_session_id: "session-1".to_owned(),
            unit_kind: if containing_group.is_some() {
                ResourceIndexPendingReviewUnitKind::ContainingGroupFact
            } else {
                ResourceIndexPendingReviewUnitKind::StandaloneFact
            },
            group_machine_key: fact.review_unit.internal_group_key.clone(),
            item_ids: fact.review_unit.item_ids.clone(),
            source_fingerprint_sha256: fact.review_unit.source_fingerprint_sha256.clone(),
            payload,
            payload_sha256,
            parent_envelope: json!({}),
            status: ResourceIndexPendingReviewStatus::Pending,
            revision: 1,
            publish_token: None,
            created_at_unix_ms: 20,
            updated_at_unix_ms: 20,
        }
    }

    fn search_diagnostics(
        record: &ResourceIndexPendingReviewRecord,
    ) -> ResourceIndexReviewSearchDiagnostics {
        let fact = record.payload.as_fact().expect("fact payload");
        ResourceIndexReviewSearchDiagnostics {
            origin_run_id: fact.review_unit.origin_run_id.clone(),
            source_fingerprint_sha256: fact.review_unit.source_fingerprint_sha256.clone(),
            total_search_count: 1,
            omitted_search_count: 0,
            searches: vec![ResourceIndexReviewSearchDiagnostic {
                sequence: 1,
                target_item_id: Some(fact.review_unit.item_ids[0].clone()),
                kind: ResourceIndexReviewSearchKind::Broad,
                query_origin: ResourceIndexReviewSearchQueryOrigin::ModelPlanned,
                covered_field_ids: vec!["identity.title".to_owned()],
                query: "CPU-Z official product".to_owned(),
                provider: Some(LlmWebSearchProvider::So360Html),
                outcome: ResourceIndexReviewSearchOutcome::EvidenceFound,
                relevance_mode: ResourceIndexReviewSearchRelevanceMode::LegacyUnchecked,
                attempt_count: 1,
                last_error_code: None,
                completed_at_unix_ms: 19,
                provider_truncated: false,
                raw_result_count: 1,
                evidence_accepted_result_count: 1,
                rejected_result_count: 0,
                omitted_result_summary_count: 0,
                result_summaries: vec![ResourceIndexReviewSearchResultSummary {
                    rank: 1,
                    title: "CPU-Z | Softwares | CPUID".to_owned(),
                    url: "https://www.cpuid.com/softwares/cpu-z.html".to_owned(),
                    snippet: "CPU-Z is published by CPUID, founded in France by Franck Delattre."
                        .to_owned(),
                    disposition: ResourceIndexReviewSearchResultDisposition::EvidenceAccepted,
                    reason_code: None,
                }],
            }],
        }
    }

    fn decision(
        record: &ResourceIndexPendingReviewRecord,
        fact: ResourceIndexReviewFactDecision,
    ) -> ResourceIndexReviewUnitSaveDecision {
        ResourceIndexReviewUnitSaveDecision {
            entry_id: record.entry_id.clone(),
            unit_id: record.unit_id.clone(),
            payload_sha256: record.payload_sha256.clone(),
            decision: ResourceIndexReviewDecision::Fact(fact),
        }
    }

    fn frozen_schema() -> ResourceIndexReviewFactSchemaView {
        ResourceIndexReviewFactSchemaView {
            field_contracts: vec![ResourceIndexReviewFactFieldContractView {
                field_id: "identity.title".to_owned(),
                display_name: "Title".to_owned(),
                explanation: "Authoritative resource title.".to_owned(),
                filling_requirement: "Return one verified title.".to_owned(),
                value_type: ResourceIndexPipelineFieldValueType::Text,
                cardinality: ResourceIndexPipelineFieldCardinality::Single,
                minimum_values: 1,
                maximum_values: 1,
                scope: ResourceIndexReviewFactFieldScope::Item,
                unknown_policy: ResourceIndexPipelineUnknownPolicy::Allowed,
                not_available_allowed: true,
                options: Vec::new(),
            }],
            classification_options: vec![ResourceIndexReviewClassificationOptionView {
                classification_id: "document.artbook".to_owned(),
                display_name: "Artbook".to_owned(),
                explanation: "Illustration collection.".to_owned(),
                pipeline_id: Some("resource.document.artbook".to_owned()),
                pipeline_version: Some(1),
            }],
        }
    }

    #[test]
    fn public_review_load_requires_and_projects_the_frozen_fact_schema() {
        let record = fact_record(&["item-1"], None, ResourceIndexFieldValueStatus::Known);
        assert_eq!(
            resource_index_review_load_result_from_records(
                std::slice::from_ref(&record),
                &BTreeMap::new(),
            )
            .expect_err("public fact view cannot consult mutable settings")
            .kind(),
            ResourceIndexReviewConversionErrorKind::InvalidRecord
        );

        let schema = frozen_schema();
        let result = resource_index_review_load_result_from_records(
            std::slice::from_ref(&record),
            &BTreeMap::from([(record.unit_id.clone(), schema.clone())]),
        )
        .expect("frozen review projection");
        let ResourceIndexReviewUnitView::Fact { frozen_schema, .. } = &result.units[0] else {
            panic!("expected fact review unit");
        };
        assert_eq!(frozen_schema.as_ref(), Some(&schema));
        result.validate().expect("public load result validates");
    }

    #[test]
    fn public_fact_view_copies_the_pending_search_diagnostics_read_only() {
        let mut record = fact_record(&["item-1"], None, ResourceIndexFieldValueStatus::Known);
        let diagnostics = search_diagnostics(&record);
        record.payload = attach_resource_index_pending_fact_search_diagnostics(
            record.payload,
            diagnostics.clone(),
        )
        .expect("diagnostic pending payload");
        record.payload_sha256 = record.payload.canonical_sha256().expect("payload digest");

        let result = resource_index_review_load_result_from_records(
            std::slice::from_ref(&record),
            &BTreeMap::from([(record.unit_id.clone(), frozen_schema())]),
        )
        .expect("public diagnostic projection");
        let ResourceIndexReviewUnitView::Fact {
            search_diagnostics, ..
        } = &result.units[0]
        else {
            panic!("expected fact review unit");
        };
        assert_eq!(search_diagnostics.as_ref(), Some(&diagnostics));
        assert_eq!(
            record
                .payload
                .as_fact()
                .expect("pending fact")
                .search_diagnostics
                .as_ref(),
            Some(&diagnostics),
            "view conversion must not mutate the Pending audit"
        );
        result.validate().expect("diagnostic view validates");
    }

    #[test]
    fn all_black_confirmation_publishes_and_keeps_instruction_patch_outside_digest_base() {
        let record = fact_record(&["item-1"], None, ResourceIndexFieldValueStatus::Known);
        let original_digest = record.payload_sha256.clone();
        let save = decision(
            &record,
            ResourceIndexReviewFactDecision {
                structure_action: None,
                field_overrides: Vec::new(),
                classification_overrides: Vec::new(),
                item_instruction_updates: vec![ResourceIndexItemInstructionPatch {
                    item_id: "item-1".to_owned(),
                    indexing_note: "Use the Japanese release title.".to_owned(),
                }],
                review_acknowledgements: None,
            },
        );

        let accepted = resource_index_accepted_fact_from_save_decision(&record, &save, 25)
            .expect("accepted fact");
        assert_eq!(accepted.pending_payload_sha256, original_digest);
        assert!(accepted.fact.items[0].indexing_note.is_empty());
        assert_eq!(
            accepted.reviewed_items[0].indexing_note,
            "Use the Japanese release title."
        );
        accepted.validate().expect("accepted payload validates");

        let published = publish_reviewed_fact_payloads(None, &[accepted], "publish-1", 30)
            .expect("reviewed publication");
        assert_eq!(
            published.items[0].indexing_note,
            "Use the Japanese release title."
        );
    }

    #[test]
    fn red_field_cannot_publish_until_the_whole_containing_group_is_complete() {
        let record = fact_record(
            &["item-1", "item-2"],
            Some("artbooks"),
            ResourceIndexFieldValueStatus::Unknown,
        );
        let provenance = human_provenance(25);
        let save = decision(
            &record,
            ResourceIndexReviewFactDecision {
                structure_action: None,
                field_overrides: vec![ResourceIndexFactOverridePatch {
                    item_id: Some("item-1".to_owned()),
                    field_id: "identity.title".to_owned(),
                    replacement: Some(ResourceIndexFieldValue {
                        field_id: "identity.title".to_owned(),
                        status: ResourceIndexFieldValueStatus::Known,
                        values: vec![json!("Corrected title")],
                        evidence_urls: Vec::new(),
                    }),
                    provenance,
                }],
                classification_overrides: Vec::new(),
                item_instruction_updates: Vec::new(),
                review_acknowledgements: None,
            },
        );

        let conversion_error = resource_index_accepted_fact_from_save_decision(&record, &save, 25)
            .expect_err("second red item keeps the complete group pending");
        assert_eq!(
            conversion_error.kind(),
            ResourceIndexReviewConversionErrorKind::IncompleteReview
        );
    }

    #[test]
    fn persisted_group_draft_merges_with_later_sibling_and_tombstone_stays_red() {
        let mut group = fact_record(
            &["item-1", "item-2"],
            Some("artbooks"),
            ResourceIndexFieldValueStatus::Unknown,
        );
        let automatic_sha256 = crate::resource_index_pending_fact_automatic_sha256(&group.payload)
            .expect("automatic digest");
        let group_fact = match &mut group.payload.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        };
        group_fact.review_draft = Some(ResourceIndexReviewFactDraft {
            entry_id: group.entry_id.clone(),
            unit_id: group.unit_id.clone(),
            base_automatic_payload_sha256: automatic_sha256,
            item_ids: group.item_ids.clone(),
            decision: ResourceIndexReviewFactDecision {
                structure_action: None,
                field_overrides: vec![ResourceIndexFactOverridePatch {
                    item_id: Some("item-1".to_owned()),
                    field_id: "identity.title".to_owned(),
                    replacement: Some(ResourceIndexFieldValue {
                        field_id: "identity.title".to_owned(),
                        status: ResourceIndexFieldValueStatus::Known,
                        values: vec![json!("First title")],
                        evidence_urls: Vec::new(),
                    }),
                    provenance: human_provenance(25),
                }],
                classification_overrides: Vec::new(),
                item_instruction_updates: Vec::new(),
                review_acknowledgements: None,
            },
            cleared_field_keys: Vec::new(),
            cleared_classification_item_ids: Vec::new(),
            review_acknowledgements: None,
            updated_at_unix_ms: 25,
        });
        group.payload.validate().expect("durable group draft");
        group.payload_sha256 = group.payload.canonical_sha256().expect("draft digest");
        let save = decision(
            &group,
            ResourceIndexReviewFactDecision {
                structure_action: None,
                field_overrides: vec![ResourceIndexFactOverridePatch {
                    item_id: Some("item-2".to_owned()),
                    field_id: "identity.title".to_owned(),
                    replacement: Some(ResourceIndexFieldValue {
                        field_id: "identity.title".to_owned(),
                        status: ResourceIndexFieldValueStatus::Known,
                        values: vec![json!("Second title")],
                        evidence_urls: Vec::new(),
                    }),
                    provenance: human_provenance(30),
                }],
                classification_overrides: Vec::new(),
                item_instruction_updates: Vec::new(),
                review_acknowledgements: None,
            },
        );
        let accepted = resource_index_accepted_fact_from_save_decision(&group, &save, 30)
            .expect("stored sibling edit joins the final decision");
        assert_eq!(accepted.reviewed_fact_snapshot.human_overrides.len(), 2);

        let mut cleared = fact_record(&["item-1"], None, ResourceIndexFieldValueStatus::Known);
        let automatic_sha256 =
            crate::resource_index_pending_fact_automatic_sha256(&cleared.payload)
                .expect("automatic digest");
        let cleared_fact = match &mut cleared.payload.body {
            ResourceIndexPendingReviewBody::Fact(fact) => fact,
            ResourceIndexPendingReviewBody::Boundary(_) => unreachable!(),
        };
        cleared_fact.review_draft = Some(ResourceIndexReviewFactDraft {
            entry_id: cleared.entry_id.clone(),
            unit_id: cleared.unit_id.clone(),
            base_automatic_payload_sha256: automatic_sha256,
            item_ids: cleared.item_ids.clone(),
            decision: ResourceIndexReviewFactDecision {
                structure_action: None,
                field_overrides: Vec::new(),
                classification_overrides: Vec::new(),
                item_instruction_updates: Vec::new(),
                review_acknowledgements: None,
            },
            cleared_field_keys: vec![ResourceIndexFactKey {
                item_id: Some("item-1".to_owned()),
                field_id: "identity.title".to_owned(),
            }],
            cleared_classification_item_ids: Vec::new(),
            review_acknowledgements: None,
            updated_at_unix_ms: 25,
        });
        cleared.payload.validate().expect("clear tombstone");
        cleared.payload_sha256 = cleared.payload.canonical_sha256().expect("draft digest");
        let save = decision(
            &cleared,
            ResourceIndexReviewFactDecision {
                structure_action: None,
                field_overrides: Vec::new(),
                classification_overrides: Vec::new(),
                item_instruction_updates: Vec::new(),
                review_acknowledgements: None,
            },
        );
        assert_eq!(
            resource_index_accepted_fact_from_save_decision(&cleared, &save, 30)
                .expect_err("clear tombstone remains red")
                .kind(),
            ResourceIndexReviewConversionErrorKind::IncompleteDraft
        );
    }

    #[test]
    fn payload_digest_and_queue_status_are_hard_save_fences() {
        let mut record = fact_record(&["item-1"], None, ResourceIndexFieldValueStatus::Known);
        let save = decision(
            &record,
            ResourceIndexReviewFactDecision {
                structure_action: None,
                field_overrides: Vec::new(),
                classification_overrides: Vec::new(),
                item_instruction_updates: Vec::new(),
                review_acknowledgements: None,
            },
        );
        record.payload_sha256 = "b".repeat(64);
        assert_eq!(
            resource_index_review_unit_view_from_record(&record)
                .expect_err("digest drift")
                .kind(),
            ResourceIndexReviewConversionErrorKind::PayloadDigestMismatch
        );

        record.payload_sha256 = save.payload_sha256.clone();
        record.status = ResourceIndexPendingReviewStatus::Publishing;
        assert_eq!(
            resource_index_accepted_fact_from_save_decision(&record, &save, 25)
                .expect_err("publishing row cannot be reclaimed by conversion")
                .kind(),
            ResourceIndexReviewConversionErrorKind::RecordNotPending
        );
    }

    #[test]
    fn structural_fact_decision_cannot_enter_the_ycr_publication_converter() {
        let record = fact_record(&["item-1"], None, ResourceIndexFieldValueStatus::Known);
        let save = decision(
            &record,
            ResourceIndexReviewFactDecision {
                structure_action: Some(
                    yichen_contracts::ResourceIndexReviewFactStructureAction::ExpandItemsOneLevel {
                        item_ids: vec!["item-1".to_owned()],
                    },
                ),
                field_overrides: Vec::new(),
                classification_overrides: Vec::new(),
                item_instruction_updates: Vec::new(),
                review_acknowledgements: None,
            },
        );
        assert_eq!(
            resource_index_accepted_fact_from_save_decision(&record, &save, 25)
                .expect_err("structure must use the queue replacement path")
                .kind(),
            ResourceIndexReviewConversionErrorKind::StructureTransitionRequired
        );

        let discard = decision(
            &record,
            ResourceIndexReviewFactDecision {
                structure_action: Some(
                    yichen_contracts::ResourceIndexReviewFactStructureAction::DiscardPendingUnit,
                ),
                field_overrides: Vec::new(),
                classification_overrides: Vec::new(),
                item_instruction_updates: Vec::new(),
                review_acknowledgements: None,
            },
        );
        assert_eq!(
            resource_index_accepted_fact_from_save_decision(&record, &discard, 25)
                .expect_err("discard must never enter YCR publication")
                .kind(),
            ResourceIndexReviewConversionErrorKind::StructureTransitionRequired
        );
        assert_eq!(
            resource_index_fact_structure_transition_from_save_decision(&record, &discard)
                .expect_err("discard has its own queue deletion path")
                .kind(),
            ResourceIndexReviewConversionErrorKind::StructureTransitionRequired
        );
    }

    #[test]
    fn boundary_view_exposes_review_entries_without_internal_projection() {
        let observed_fences = vec![ResourceBoundaryObservedFence {
            boundary_relative_path: ".".to_owned(),
            digest_sha256: "f".repeat(64),
        }];
        let projection = ResourceBoundaryIndexProjection {
            package_name: "Package".to_owned(),
            requires_review: true,
            items: Vec::new(),
            review: vec![ResourceBoundaryReviewEntry {
                boundary_relative_path: "artbooks".to_owned(),
                reason: "needs review".to_owned(),
            }],
            source_fingerprint_sha256: resource_boundary_source_fingerprint_sha256(
                &observed_fences,
            )
            .expect("source fingerprint"),
            observed_fences,
            excluded_entry_count: 0,
        };
        let payload =
            build_pending_boundary_review_payload(&source_snapshot(), "run-1", projection, 20)
                .expect("pending boundary");
        let boundary = match &payload.body {
            ResourceIndexPendingReviewBody::Boundary(boundary) => boundary,
            ResourceIndexPendingReviewBody::Fact(_) => panic!("expected boundary"),
        };
        let payload_sha256 = payload.canonical_sha256().expect("payload digest");
        let parent_envelope = ResourceStagedExecutionEnvelope {
            schema_id: RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_ID.to_owned(),
            schema_version: RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION,
            engine_version: RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION,
            state_revision: 2,
            binding: ResourceStagedExecutionBinding {
                run_id: "run-1".to_owned(),
                entry_id: "entry-1".to_owned(),
                attempt_generation: 1,
                execution_mode: ResourceIndexStageExecutionMode::Automatic,
                credential: ResourceStagedExecutionCredentialBinding {
                    credential_file_name: ".yichen_resource.ycr".to_owned(),
                    credential_revision: 1,
                },
                root: ResourceStagedExecutionRootBinding {
                    canonical_root: "I:\\Package".to_owned(),
                    package_name: "Package".to_owned(),
                },
                frozen_route: LlmToolboxRoute {
                    channel_id: "ollama".to_owned(),
                    model_id: "qwen".to_owned(),
                    definition_fingerprint: "0".repeat(64),
                },
                prompt_catalog_revision: 1,
            },
            phase: ResourceStagedExecutionPhase::BoundaryReviewReady {
                boundary: ResourceStagedBoundaryHandoff {
                    projection: boundary.projection.clone(),
                    review: boundary.review_entries.clone(),
                },
            },
            last_applied_work: None,
        };
        parent_envelope.validate().expect("parent envelope");
        let record = ResourceIndexPendingReviewRecord {
            owner_id: "owner-1".to_owned(),
            unit_id: format!("boundary-review-{}", boundary.boundary_fence_sha256),
            entry_id: "entry-1".to_owned(),
            batch_id: "batch-1".to_owned(),
            parent_run_id: "run-1".to_owned(),
            runtime_session_id: "session-1".to_owned(),
            unit_kind: ResourceIndexPendingReviewUnitKind::Boundary,
            group_machine_key: format!("boundary-group-{}", boundary.boundary_fence_sha256),
            item_ids: Vec::new(),
            source_fingerprint_sha256: boundary.projection.source_fingerprint_sha256.clone(),
            payload,
            payload_sha256,
            parent_envelope: serde_json::to_value(parent_envelope).expect("parent envelope JSON"),
            status: ResourceIndexPendingReviewStatus::Pending,
            revision: 1,
            publish_token: None,
            created_at_unix_ms: 20,
            updated_at_unix_ms: 20,
        };

        let view =
            resource_index_review_unit_view_from_record(&record).expect("public boundary view");
        let encoded = serde_json::to_value(view).expect("view JSON");
        assert_eq!(encoded["kind"], "boundary");
        assert_eq!(encoded["review_entries"].as_array().map(Vec::len), Some(1));
        assert!(encoded.get("projection").is_none());
        assert!(encoded.get("parent_envelope").is_none());

        let review_id = encoded["review_entries"][0]["review_id"]
            .as_str()
            .expect("review id")
            .to_owned();
        let save = ResourceIndexReviewUnitSaveDecision {
            entry_id: record.entry_id.clone(),
            unit_id: record.unit_id.clone(),
            payload_sha256: record.payload_sha256.clone(),
            decision: ResourceIndexReviewDecision::Boundary(ResourceIndexReviewBoundaryDecision {
                resolve_boundaries: vec![ResourceIndexBoundaryResolutionPatch {
                    review_id,
                    boundary_relative_path: "artbooks".to_owned(),
                    resolution: ResourceIndexBoundaryResolution::KeepAsItem,
                }],
                expand_directories: Vec::new(),
                reject_item_ids: Vec::new(),
                merge_containing_groups: Vec::new(),
            }),
        };
        let transition = resource_index_boundary_transition_from_save_decision(&record, &save)
            .expect("validated boundary transition");
        assert_eq!(transition.boundary.review_entries.len(), 1);
        assert_eq!(transition.pending_payload_sha256, record.payload_sha256);
        assert_eq!(transition.expected_queue_revision, 1);
    }
}
