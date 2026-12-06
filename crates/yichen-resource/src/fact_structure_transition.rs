//! Human Fact structure edits replace the complete pending Fact plan.
//!
//! Expanding a directory or collapsing a containing group changes the package
//! boundary fingerprint. Keeping sibling queue rows from the previous plan
//! would therefore mix two source identities. This module prepares one
//! complete, blank, review-required replacement plan; storage must swap the
//! whole old plan for this result in one transaction.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use yichen_contracts::{
    RESOURCE_INDEX_PIPELINE_BATCH_SNAPSHOT_SCHEMA_VERSION, ResourceIndexBoundaryExpandPatch,
    ResourceIndexContainingGroupMergePatch, ResourceIndexPipelineBatchSnapshot,
    ResourceIndexPromptCatalog, ResourceIndexReviewBoundaryDecision,
    ResourceIndexReviewFactStructureAction, ResourceManagerPackageLlmSemantics,
    ResourceManagerResourceInfo, ResourceManagerResourceItem,
};

use crate::boundary_review_fact_transition::{
    ResourceIndexBoundaryFactTransitionErrorKind, apply_boundary_decision, boundary_parent,
    materialize_items, pending_fact_snapshot, review_model_field_ids, review_scopes,
};
use crate::fact_review_queue::{
    ResourceIndexPendingReviewBody, ResourceIndexPendingReviewPayload,
    build_pending_fact_review_payload,
};
use crate::fact_review_unit::build_resource_index_fact_review_units;
use crate::resource_boundary_index::verify_resource_boundary_fences;
use crate::review_ipc::ResourceIndexValidatedFactStructureTransition;
use crate::staged_execution_envelope::{
    ResourceStagedBoundaryHandoff, ResourceStagedExecutionEnvelope, ResourceStagedExecutionPhase,
    ResourceStagedFactUnitPlanEntry, build_resource_staged_fact_unit_plan,
    validate_resource_staged_execution_transition,
};

const RESOURCE_BOUNDARY_SOURCE_ROLE: &str = "resource_boundary";

pub struct ResourceIndexFactStructureTransitionRequest<'a> {
    pub transition: &'a ResourceIndexValidatedFactStructureTransition,
    pub source_resource: &'a ResourceManagerResourceInfo,
    pub batch_snapshot: &'a ResourceIndexPipelineBatchSnapshot,
    pub custom_fields: &'a [yichen_contracts::ResourceIndexCustomFieldDefinition],
    pub prompt_catalog: &'a ResourceIndexPromptCatalog,
    pub now_unix_ms: u64,
}

/// Complete replacement for the pending Fact plan containing one structural
/// review decision.
#[derive(Clone, Debug, PartialEq)]
pub struct ResourceIndexFactStructureTransitionResult {
    pub owner_id: String,
    pub entry_id: String,
    pub batch_id: String,
    pub parent_run_id: String,
    pub runtime_session_id: String,
    pub triggering_unit_id: String,
    pub pending_trigger_payload_sha256: String,
    pub expected_trigger_queue_revision: u64,
    /// Exact old plan that storage must remove. Partial replacement is invalid.
    pub replaced_unit_ids: Vec<String>,
    pub previous_parent_envelope: ResourceStagedExecutionEnvelope,
    pub parent_envelope: ResourceStagedExecutionEnvelope,
    pub fact_payloads: Vec<ResourceIndexPendingReviewPayload>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceIndexFactStructureTransitionErrorKind {
    InvalidRequest,
    InvalidSource,
    SourceChanged,
    InvalidAction,
    EmptyProjection,
    MaterializationFailed,
    InvalidFactPayload,
    InvalidTransition,
    Overflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceIndexFactStructureTransitionError {
    kind: ResourceIndexFactStructureTransitionErrorKind,
}

impl ResourceIndexFactStructureTransitionError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexFactStructureTransitionErrorKind {
        self.kind
    }
}

impl fmt::Display for ResourceIndexFactStructureTransitionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "resource Fact structure transition error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ResourceIndexFactStructureTransitionError {}

/// Re-verifies the source and prepares a whole-plan structural replacement.
/// This performs no database, model, or YCR write.
pub fn prepare_resource_index_fact_structure_transition(
    request: ResourceIndexFactStructureTransitionRequest<'_>,
) -> Result<ResourceIndexFactStructureTransitionResult, ResourceIndexFactStructureTransitionError> {
    validate_request(&request)?;
    let transition = request.transition;
    let source = request.source_resource;
    let package_root = Path::new(&source.absolute_folder_path);
    let ignored_root_entry_names = vec![source.credential_file_name.clone()];
    let ResourceStagedExecutionPhase::ReviewReady {
        boundary: previous_boundary,
        plan: previous_plan,
        completed_unit_ids: previous_completed_unit_ids,
    } = &transition.parent_envelope.phase
    else {
        return Err(error(
            ResourceIndexFactStructureTransitionErrorKind::InvalidTransition,
        ));
    };

    verify_resource_boundary_fences(
        package_root,
        &ignored_root_entry_names,
        &previous_boundary.projection.observed_fences,
        &previous_boundary.projection.source_fingerprint_sha256,
    )
    .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::SourceChanged))?;

    let decision = boundary_decision_for_action(transition)?;
    let (projection, rejected_item_ids) = apply_boundary_decision(
        source,
        package_root,
        &ignored_root_entry_names,
        &previous_boundary.projection,
        &decision,
    )
    .map_err(map_boundary_error)?;
    if projection.items.is_empty() {
        return Err(error(
            ResourceIndexFactStructureTransitionErrorKind::EmptyProjection,
        ));
    }
    if !rejected_item_ids.is_empty() {
        return Err(error(
            ResourceIndexFactStructureTransitionErrorKind::InvalidAction,
        ));
    }

    let items = materialize_items(
        source,
        package_root,
        &projection,
        &rejected_item_ids,
        request.now_unix_ms,
    )
    .map_err(map_boundary_error)?;
    let scopes = review_scopes(&items).map_err(map_boundary_error)?;
    let boundary = ResourceStagedBoundaryHandoff {
        projection,
        review: Vec::new(),
    };
    let plan_entries = scopes
        .iter()
        .map(|scope| ResourceStagedFactUnitPlanEntry {
            ordinal: 0,
            unit_id: String::new(),
            unit_run_id: String::new(),
            item_ids: scope.item_ids.clone(),
            boundary_relative_paths: scope.boundary_relative_paths.clone(),
            containing_group: scope.containing_group.clone(),
            internal_group_key: String::new(),
        })
        .collect();
    let plan =
        build_resource_staged_fact_unit_plan(&boundary, &transition.parent_run_id, plan_entries)
            .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::InvalidTransition))?;

    let fields = review_model_field_ids(request.custom_fields, request.prompt_catalog)
        .map_err(map_boundary_error)?;
    if fields.item.is_empty() {
        return Err(error(
            ResourceIndexFactStructureTransitionErrorKind::InvalidFactPayload,
        ));
    }
    let items_by_id = items
        .iter()
        .map(|item| (item.item_id.as_str(), item))
        .collect::<BTreeMap<_, _>>();
    let scopes_by_key = scopes
        .iter()
        .map(|scope| (scope.internal_group_key.as_str(), scope))
        .collect::<BTreeMap<_, _>>();
    let source_owns_package_fields = transition
        .fact
        .fact_snapshot
        .required_facts
        .iter()
        .any(|fact| fact.item_id.is_none())
        || transition
            .fact
            .fact_snapshot
            .script_values
            .iter()
            .any(|fact| fact.item_id.is_none())
        || transition
            .fact
            .fact_snapshot
            .generated_values
            .iter()
            .any(|fact| fact.item_id.is_none())
        || transition
            .fact
            .fact_snapshot
            .human_overrides
            .iter()
            .any(|fact| fact.item_id.is_none());
    let mut fact_payloads = Vec::with_capacity(plan.entries.len());
    for (entry_index, entry) in plan.entries.iter().enumerate() {
        let scope = scopes_by_key
            .get(entry.internal_group_key.as_str())
            .copied()
            .ok_or_else(|| {
                error(ResourceIndexFactStructureTransitionErrorKind::InvalidTransition)
            })?;
        if entry.item_ids != scope.item_ids
            || entry.boundary_relative_paths != scope.boundary_relative_paths
            || entry.containing_group != scope.containing_group
        {
            return Err(error(
                ResourceIndexFactStructureTransitionErrorKind::InvalidTransition,
            ));
        }
        let unit_items = entry
            .item_ids
            .iter()
            .map(|item_id| {
                items_by_id
                    .get(item_id.as_str())
                    .copied()
                    .cloned()
                    .ok_or_else(|| {
                        error(ResourceIndexFactStructureTransitionErrorKind::InvalidTransition)
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let snapshot = pending_fact_snapshot(
            &entry.item_ids,
            &fields.package,
            &fields.item,
            source_owns_package_fields && entry_index == 0,
            &boundary.projection.source_fingerprint_sha256,
            u64::from(transition.parent_envelope.binding.attempt_generation),
            transition.fact.source_snapshot.credential_revision,
            request.now_unix_ms,
        )
        .map_err(map_boundary_error)?;
        let unit_scopes = vec![scope.clone()];
        let units = build_resource_index_fact_review_units(
            &unit_items,
            &snapshot,
            &unit_scopes,
            &entry.unit_run_id,
            request.now_unix_ms,
        )
        .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::InvalidFactPayload))?;
        let unit = units
            .first()
            .filter(|unit| units.len() == 1 && unit.unit_id == entry.unit_id)
            .ok_or_else(|| {
                error(ResourceIndexFactStructureTransitionErrorKind::InvalidFactPayload)
            })?;
        fact_payloads.push(
            build_pending_fact_review_payload(
                &transition.fact.source_snapshot,
                &source.script_facts,
                &ResourceManagerPackageLlmSemantics::default(),
                &unit_items,
                &snapshot,
                &unit_scopes,
                unit,
            )
            .map_err(|_| {
                error(ResourceIndexFactStructureTransitionErrorKind::InvalidFactPayload)
            })?,
        );
    }

    let completed_unit_ids = plan
        .entries
        .iter()
        .map(|entry| entry.unit_id.clone())
        .collect();
    let mut parent_envelope = transition.parent_envelope.clone();
    parent_envelope.state_revision = parent_envelope
        .state_revision
        .checked_add(1)
        .ok_or_else(|| error(ResourceIndexFactStructureTransitionErrorKind::Overflow))?;
    parent_envelope.phase = ResourceStagedExecutionPhase::ReviewReady {
        boundary,
        plan,
        completed_unit_ids,
    };
    validate_resource_staged_execution_transition(&transition.parent_envelope, &parent_envelope)
        .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::InvalidTransition))?;

    let result = ResourceIndexFactStructureTransitionResult {
        owner_id: transition.owner_id.clone(),
        entry_id: transition.entry_id.clone(),
        batch_id: transition.batch_id.clone(),
        parent_run_id: transition.parent_run_id.clone(),
        runtime_session_id: transition.runtime_session_id.clone(),
        triggering_unit_id: transition.unit_id.clone(),
        pending_trigger_payload_sha256: transition.pending_payload_sha256.clone(),
        expected_trigger_queue_revision: transition.expected_queue_revision,
        replaced_unit_ids: previous_plan
            .entries
            .iter()
            .map(|entry| entry.unit_id.clone())
            .collect(),
        previous_parent_envelope: transition.parent_envelope.clone(),
        parent_envelope,
        fact_payloads,
    };
    if previous_completed_unit_ids != &result.replaced_unit_ids {
        return Err(error(
            ResourceIndexFactStructureTransitionErrorKind::InvalidTransition,
        ));
    }
    result.validate()?;
    Ok(result)
}

impl ResourceIndexFactStructureTransitionResult {
    pub fn validate(&self) -> Result<(), ResourceIndexFactStructureTransitionError> {
        if self.owner_id.is_empty()
            || self.entry_id.is_empty()
            || self.batch_id.is_empty()
            || self.parent_run_id.is_empty()
            || self.runtime_session_id.is_empty()
            || self.triggering_unit_id.is_empty()
            || self.pending_trigger_payload_sha256.len() != 64
            || self.expected_trigger_queue_revision == 0
            || self.replaced_unit_ids.is_empty()
            || self.fact_payloads.is_empty()
            || self.previous_parent_envelope.binding.entry_id != self.entry_id
            || self.previous_parent_envelope.binding.run_id != self.parent_run_id
            || self.parent_envelope.binding.entry_id != self.entry_id
            || self.parent_envelope.binding.run_id != self.parent_run_id
        {
            return Err(error(
                ResourceIndexFactStructureTransitionErrorKind::InvalidTransition,
            ));
        }
        self.previous_parent_envelope
            .validate()
            .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::InvalidTransition))?;
        self.parent_envelope
            .validate()
            .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::InvalidTransition))?;
        validate_resource_staged_execution_transition(
            &self.previous_parent_envelope,
            &self.parent_envelope,
        )
        .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::InvalidTransition))?;
        let ResourceStagedExecutionPhase::ReviewReady {
            plan: previous_plan,
            completed_unit_ids: previous_completed,
            ..
        } = &self.previous_parent_envelope.phase
        else {
            return Err(error(
                ResourceIndexFactStructureTransitionErrorKind::InvalidTransition,
            ));
        };
        let ResourceStagedExecutionPhase::ReviewReady {
            plan: next_plan,
            completed_unit_ids: next_completed,
            ..
        } = &self.parent_envelope.phase
        else {
            return Err(error(
                ResourceIndexFactStructureTransitionErrorKind::InvalidTransition,
            ));
        };
        let expected_previous = previous_plan
            .entries
            .iter()
            .map(|entry| entry.unit_id.clone())
            .collect::<Vec<_>>();
        let expected_next = next_plan
            .entries
            .iter()
            .map(|entry| entry.unit_id.clone())
            .collect::<Vec<_>>();
        if self.replaced_unit_ids != expected_previous
            || previous_completed != &expected_previous
            || next_completed != &expected_next
            || !self
                .replaced_unit_ids
                .iter()
                .any(|unit_id| unit_id == &self.triggering_unit_id)
            || self.fact_payloads.len() != next_plan.entries.len()
            || self.replaced_unit_ids.iter().collect::<BTreeSet<_>>().len()
                != self.replaced_unit_ids.len()
        {
            return Err(error(
                ResourceIndexFactStructureTransitionErrorKind::InvalidTransition,
            ));
        }
        for (entry, payload) in next_plan.entries.iter().zip(&self.fact_payloads) {
            payload.validate().map_err(|_| {
                error(ResourceIndexFactStructureTransitionErrorKind::InvalidFactPayload)
            })?;
            let ResourceIndexPendingReviewBody::Fact(fact) = &payload.body else {
                return Err(error(
                    ResourceIndexFactStructureTransitionErrorKind::InvalidFactPayload,
                ));
            };
            if fact.review_unit.unit_id != entry.unit_id
                || fact.review_unit.origin_run_id != entry.unit_run_id
                || fact.review_unit.item_ids != entry.item_ids
                || fact.review_unit.internal_group_key != entry.internal_group_key
                || fact.fact_snapshot.source_fingerprint_sha256
                    != fact.review_unit.source_fingerprint_sha256
            {
                return Err(error(
                    ResourceIndexFactStructureTransitionErrorKind::InvalidTransition,
                ));
            }
        }
        Ok(())
    }
}

fn validate_request(
    request: &ResourceIndexFactStructureTransitionRequest<'_>,
) -> Result<(), ResourceIndexFactStructureTransitionError> {
    let transition = request.transition;
    let source = request.source_resource;
    source
        .validate()
        .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::InvalidSource))?;
    request
        .batch_snapshot
        .validate()
        .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::InvalidRequest))?;
    request
        .prompt_catalog
        .validate()
        .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::InvalidRequest))?;
    transition
        .action
        .validate()
        .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::InvalidAction))?;
    transition
        .parent_envelope
        .validate()
        .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::InvalidTransition))?;
    transition
        .fact
        .validate()
        .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::InvalidRequest))?;
    if request.batch_snapshot.schema_version
        != RESOURCE_INDEX_PIPELINE_BATCH_SNAPSHOT_SCHEMA_VERSION
        || request.prompt_catalog.revision
            != transition.parent_envelope.binding.prompt_catalog_revision
        || request.now_unix_ms == 0
        || request.now_unix_ms < transition.fact.review_unit.completed_at_unix_ms
        || transition.fact.source_snapshot.captured_at_unix_ms > request.now_unix_ms
        || transition.parent_envelope.binding.entry_id != transition.entry_id
        || transition.parent_envelope.binding.run_id != transition.parent_run_id
        || source.entry_id != transition.entry_id
        || source.package_name != transition.fact.source_snapshot.package_name
        || source.package_name != transition.parent_envelope.binding.root.package_name
        || source.credential_file_name
            != transition
                .parent_envelope
                .binding
                .credential
                .credential_file_name
        || source.credential_revision != transition.fact.source_snapshot.credential_revision
        || source.credential_revision
            != transition
                .parent_envelope
                .binding
                .credential
                .credential_revision
        || source.absolute_folder_path != transition.parent_envelope.binding.root.canonical_root
        || source.script_facts.folder_modified_at_unix_ms
            != transition.fact.source_snapshot.folder_modified_at_unix_ms
        || source.script_facts.total_size_bytes != transition.fact.source_snapshot.total_size_bytes
        || source.script_facts.observed_at_unix_ms > request.now_unix_ms
        || source.index_execution.attempt_count
            != transition.parent_envelope.binding.attempt_generation
        || transition.pending_payload_sha256.len() != 64
        || transition.expected_queue_revision == 0
    {
        return Err(error(
            ResourceIndexFactStructureTransitionErrorKind::SourceChanged,
        ));
    }
    let credential_path = Path::new(&source.credential_absolute_path);
    if !credential_path.is_absolute()
        || credential_path.parent() != Some(Path::new(&source.absolute_folder_path))
        || credential_path.file_name().and_then(|name| name.to_str())
            != Some(source.credential_file_name.as_str())
    {
        return Err(error(
            ResourceIndexFactStructureTransitionErrorKind::InvalidSource,
        ));
    }
    Ok(())
}

fn boundary_decision_for_action(
    transition: &ResourceIndexValidatedFactStructureTransition,
) -> Result<ResourceIndexReviewBoundaryDecision, ResourceIndexFactStructureTransitionError> {
    let decision = match &transition.action {
        ResourceIndexReviewFactStructureAction::DiscardPendingUnit => {
            return Err(error(
                ResourceIndexFactStructureTransitionErrorKind::InvalidAction,
            ));
        }
        ResourceIndexReviewFactStructureAction::ExpandItemsOneLevel { item_ids } => {
            let mut expand_directories = item_ids
                .iter()
                .map(|item_id| {
                    let item = transition
                        .fact
                        .items
                        .binary_search_by(|item| item.item_id.cmp(item_id))
                        .ok()
                        .and_then(|index| transition.fact.items.get(index))
                        .ok_or_else(|| {
                            error(ResourceIndexFactStructureTransitionErrorKind::InvalidAction)
                        })?;
                    let boundary_relative_path = item_boundary_relative_path(item)?.to_owned();
                    Ok(ResourceIndexBoundaryExpandPatch {
                        item_id: Some(item_id.clone()),
                        review_id: None,
                        boundary_relative_path,
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            expand_directories.sort_by(|left, right| {
                left.boundary_relative_path
                    .cmp(&right.boundary_relative_path)
            });
            ResourceIndexReviewBoundaryDecision {
                resolve_boundaries: Vec::new(),
                expand_directories,
                reject_item_ids: Vec::new(),
                merge_containing_groups: Vec::new(),
            }
        }
        ResourceIndexReviewFactStructureAction::CollapseContainingGroup => {
            let containing_group = transition
                .fact
                .review_scope
                .containing_group
                .clone()
                .ok_or_else(|| {
                    error(ResourceIndexFactStructureTransitionErrorKind::InvalidAction)
                })?;
            let mut parents = transition
                .fact
                .review_scope
                .boundary_relative_paths
                .iter()
                .map(|path| boundary_parent(path))
                .collect::<BTreeSet<_>>();
            let parent_boundary_relative_path = parents
                .pop_first()
                .filter(|_| parents.is_empty())
                .ok_or_else(|| {
                    error(ResourceIndexFactStructureTransitionErrorKind::InvalidAction)
                })?;
            ResourceIndexReviewBoundaryDecision {
                resolve_boundaries: Vec::new(),
                expand_directories: Vec::new(),
                reject_item_ids: Vec::new(),
                merge_containing_groups: vec![ResourceIndexContainingGroupMergePatch {
                    child_item_ids: transition.fact.review_unit.item_ids.clone(),
                    containing_group,
                    parent_boundary_relative_path,
                }],
            }
        }
    };
    decision
        .validate()
        .map_err(|_| error(ResourceIndexFactStructureTransitionErrorKind::InvalidAction))?;
    Ok(decision)
}

fn item_boundary_relative_path(
    item: &ResourceManagerResourceItem,
) -> Result<&str, ResourceIndexFactStructureTransitionError> {
    let mut refs = item
        .source_refs
        .iter()
        .filter(|source| source.role == RESOURCE_BOUNDARY_SOURCE_ROLE);
    match (
        refs.next().map(|source| source.relative_ref.as_str()),
        refs.next(),
    ) {
        (Some(path), None) => Ok(path),
        _ => Err(error(
            ResourceIndexFactStructureTransitionErrorKind::InvalidAction,
        )),
    }
}

const fn map_boundary_error(
    source: crate::boundary_review_fact_transition::ResourceIndexBoundaryFactTransitionError,
) -> ResourceIndexFactStructureTransitionError {
    let kind = match source.kind() {
        ResourceIndexBoundaryFactTransitionErrorKind::InvalidRequest => {
            ResourceIndexFactStructureTransitionErrorKind::InvalidRequest
        }
        ResourceIndexBoundaryFactTransitionErrorKind::InvalidSource => {
            ResourceIndexFactStructureTransitionErrorKind::InvalidSource
        }
        ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged => {
            ResourceIndexFactStructureTransitionErrorKind::SourceChanged
        }
        ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision => {
            ResourceIndexFactStructureTransitionErrorKind::InvalidAction
        }
        ResourceIndexBoundaryFactTransitionErrorKind::EmptyProjection => {
            ResourceIndexFactStructureTransitionErrorKind::EmptyProjection
        }
        ResourceIndexBoundaryFactTransitionErrorKind::MaterializationFailed => {
            ResourceIndexFactStructureTransitionErrorKind::MaterializationFailed
        }
        ResourceIndexBoundaryFactTransitionErrorKind::InvalidFactPayload => {
            ResourceIndexFactStructureTransitionErrorKind::InvalidFactPayload
        }
        ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition => {
            ResourceIndexFactStructureTransitionErrorKind::InvalidTransition
        }
        ResourceIndexBoundaryFactTransitionErrorKind::Overflow => {
            ResourceIndexFactStructureTransitionErrorKind::Overflow
        }
    };
    error(kind)
}

const fn error(
    kind: ResourceIndexFactStructureTransitionErrorKind,
) -> ResourceIndexFactStructureTransitionError {
    ResourceIndexFactStructureTransitionError { kind }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::Path;
    use std::time::Duration;

    use yichen_contracts::{
        ResourceIndexContainingGroupMergePatch, ResourceIndexFieldValueStatus,
        ResourceIndexReviewDecision, ResourceIndexReviewFactDecision,
        ResourceIndexReviewFactStructureAction, ResourceIndexReviewUnitSaveDecision,
    };

    use super::*;
    use crate::boundary_review_fact_transition::tests::Fixture;
    use crate::resource_boundary_index::{
        resource_boundary_observed_fence_for_scan,
        scan_resource_boundary_with_ignored_root_entry_names,
    };
    use crate::review_ipc::{
        ResourceIndexValidatedFactStructureTransition,
        resource_index_fact_structure_transition_from_save_decision,
    };
    use crate::storage::{
        ResourceIndexPendingReviewRecord, ResourceIndexPendingReviewStatus,
        ResourceIndexPendingReviewUnitKind,
    };

    pub(crate) fn validated_transition(
        fixture: &Fixture,
        action: ResourceIndexReviewFactStructureAction,
    ) -> ResourceIndexValidatedFactStructureTransition {
        let prepared = fixture.prepare().expect("initial pending Fact plan");
        assert_eq!(prepared.fact_payloads.len(), 1);
        let payload = prepared.fact_payloads[0].clone();
        let fact = payload.as_fact().expect("Fact payload");
        let payload_sha256 = payload.canonical_sha256().expect("payload digest");
        let record = ResourceIndexPendingReviewRecord {
            owner_id: "owner-1".to_owned(),
            unit_id: fact.review_unit.unit_id.clone(),
            entry_id: "entry-1".to_owned(),
            batch_id: "batch-1".to_owned(),
            parent_run_id: "run-1".to_owned(),
            runtime_session_id: "session-1".to_owned(),
            unit_kind: if fact.review_unit.containing_group.is_some() {
                ResourceIndexPendingReviewUnitKind::ContainingGroupFact
            } else {
                ResourceIndexPendingReviewUnitKind::StandaloneFact
            },
            group_machine_key: fact.review_unit.internal_group_key.clone(),
            item_ids: fact.review_unit.item_ids.clone(),
            payload: payload.clone(),
            payload_sha256: payload_sha256.clone(),
            source_fingerprint_sha256: fact.review_unit.source_fingerprint_sha256.clone(),
            parent_envelope: serde_json::to_value(prepared.parent_envelope)
                .expect("parent envelope"),
            status: ResourceIndexPendingReviewStatus::Pending,
            revision: 1,
            publish_token: None,
            created_at_unix_ms: fact.review_unit.completed_at_unix_ms,
            updated_at_unix_ms: fact.review_unit.completed_at_unix_ms,
        };
        let decision = ResourceIndexReviewUnitSaveDecision {
            entry_id: record.entry_id.clone(),
            unit_id: record.unit_id.clone(),
            payload_sha256,
            decision: ResourceIndexReviewDecision::Fact(ResourceIndexReviewFactDecision {
                structure_action: Some(action),
                field_overrides: Vec::new(),
                classification_overrides: Vec::new(),
                item_instruction_updates: Vec::new(),
                review_acknowledgements: None,
            }),
        };
        resource_index_fact_structure_transition_from_save_decision(&record, &decision)
            .expect("validated Fact structure decision")
    }

    fn settle_boundary(root: &Path, relative: &Path) {
        let ignored = ["resource.ycr".to_owned()];
        let mut previous = None;
        let mut stable_samples = 0_u8;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(25));
            let scan =
                scan_resource_boundary_with_ignored_root_entry_names(root, relative, &ignored)
                    .expect("settling scan");
            let fence = resource_boundary_observed_fence_for_scan(&scan).expect("settling fence");
            if previous.as_ref() == Some(&fence) {
                stable_samples += 1;
                if stable_samples == 3 {
                    return;
                }
            } else {
                stable_samples = 0;
            }
            previous = Some(fence);
        }
        panic!("boundary metadata did not settle");
    }

    #[test]
    fn expanding_group_directories_replaces_the_complete_plan_with_red_units() {
        let fixture = Fixture::new();
        fs::create_dir_all(fixture.root.join("Artbooks/Volume One/Page Set One"))
            .expect("first page set");
        fs::create_dir_all(fixture.root.join("Artbooks/Volume Two/Page Set Two"))
            .expect("second page set");
        settle_boundary(&fixture.root, Path::new("Artbooks"));
        settle_boundary(&fixture.root, Path::new("Artbooks/Volume One"));
        settle_boundary(&fixture.root, Path::new("Artbooks/Volume Two"));
        let initial = fixture.prepare().expect("initial group");
        let item_ids = initial.fact_payloads[0]
            .as_fact()
            .expect("group Fact")
            .review_unit
            .item_ids
            .clone();
        let transition = validated_transition(
            &fixture,
            ResourceIndexReviewFactStructureAction::ExpandItemsOneLevel { item_ids },
        );
        let result = prepare_resource_index_fact_structure_transition(
            ResourceIndexFactStructureTransitionRequest {
                transition: &transition,
                source_resource: &fixture.source,
                batch_snapshot: &fixture.snapshot,
                custom_fields: &fixture.custom_fields,
                prompt_catalog: &fixture.prompt_catalog,
                now_unix_ms: 40,
            },
        )
        .expect("expanded replacement");
        assert_eq!(result.replaced_unit_ids.len(), 1);
        assert_eq!(result.fact_payloads.len(), 2);
        assert!(
            result
                .fact_payloads
                .iter()
                .flat_map(|payload| payload.as_fact().expect("Fact").items.iter())
                .all(|item| item.boundary_kind.is_some())
        );
        assert!(
            result
                .fact_payloads
                .iter()
                .flat_map(|payload| {
                    payload
                        .as_fact()
                        .expect("Fact")
                        .fact_snapshot
                        .generated_values
                        .iter()
                })
                .all(|value| value.value.status == ResourceIndexFieldValueStatus::Unknown)
        );
    }

    #[test]
    fn collapsing_a_complete_containing_group_creates_one_red_parent_item() {
        let fixture = Fixture::new();
        let transition = validated_transition(
            &fixture,
            ResourceIndexReviewFactStructureAction::CollapseContainingGroup,
        );
        let result = prepare_resource_index_fact_structure_transition(
            ResourceIndexFactStructureTransitionRequest {
                transition: &transition,
                source_resource: &fixture.source,
                batch_snapshot: &fixture.snapshot,
                custom_fields: &fixture.custom_fields,
                prompt_catalog: &fixture.prompt_catalog,
                now_unix_ms: 40,
            },
        )
        .expect("collapsed replacement");
        assert_eq!(result.fact_payloads.len(), 1);
        let fact = result.fact_payloads[0].as_fact().expect("parent Fact");
        assert_eq!(fact.items.len(), 1);
        assert!(fact.review_unit.containing_group.is_none());
        let boundary_ref = fact.items[0]
            .source_refs
            .iter()
            .find(|source| source.role == RESOURCE_BOUNDARY_SOURCE_ROLE)
            .expect("boundary source");
        assert_eq!(boundary_ref.relative_ref, "Artbooks");
    }

    #[test]
    fn frozen_previous_catalog_preserves_resource_type_during_structure_edit() {
        let mut fixture = Fixture::new();
        fixture.prompt_catalog = yichen_contracts::previous_resource_index_prompt_catalog();
        let transition = validated_transition(
            &fixture,
            ResourceIndexReviewFactStructureAction::CollapseContainingGroup,
        );
        let result = prepare_resource_index_fact_structure_transition(
            ResourceIndexFactStructureTransitionRequest {
                transition: &transition,
                source_resource: &fixture.source,
                batch_snapshot: &fixture.snapshot,
                custom_fields: &fixture.custom_fields,
                prompt_catalog: &fixture.prompt_catalog,
                now_unix_ms: 40,
            },
        )
        .expect("frozen structure replacement");
        assert!(result.fact_payloads.iter().all(|payload| {
            payload
                .as_fact()
                .expect("Fact payload")
                .fact_snapshot
                .generated_values
                .iter()
                .any(|value| value.value.field_id == "fact.resource_type")
        }));
    }

    #[test]
    fn a_partial_containing_group_merge_is_rejected() {
        let fixture = Fixture::new();
        let prepared = fixture.prepare().expect("initial group");
        let ResourceStagedExecutionPhase::ReviewReady { boundary, .. } =
            &prepared.parent_envelope.phase
        else {
            panic!("review-ready plan");
        };
        let fact = prepared.fact_payloads[0].as_fact().expect("group Fact");
        let decision = ResourceIndexReviewBoundaryDecision {
            resolve_boundaries: Vec::new(),
            expand_directories: Vec::new(),
            reject_item_ids: Vec::new(),
            merge_containing_groups: vec![ResourceIndexContainingGroupMergePatch {
                child_item_ids: vec![fact.review_unit.item_ids[0].clone()],
                containing_group: fact
                    .review_unit
                    .containing_group
                    .clone()
                    .expect("containing group"),
                parent_boundary_relative_path: "Artbooks".to_owned(),
            }],
        };
        let error = apply_boundary_decision(
            &fixture.source,
            &fixture.root,
            &["resource.ycr".to_owned()],
            &boundary.projection,
            &decision,
        )
        .expect_err("partial group merge");
        assert_eq!(
            error.kind(),
            ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision
        );
    }

    #[test]
    fn source_fence_change_rejects_structure_replacement() {
        let fixture = Fixture::new();
        let transition = validated_transition(
            &fixture,
            ResourceIndexReviewFactStructureAction::CollapseContainingGroup,
        );
        fs::write(fixture.root.join("late-resource.bin"), b"changed").expect("source change");
        let error = prepare_resource_index_fact_structure_transition(
            ResourceIndexFactStructureTransitionRequest {
                transition: &transition,
                source_resource: &fixture.source,
                batch_snapshot: &fixture.snapshot,
                custom_fields: &fixture.custom_fields,
                prompt_catalog: &fixture.prompt_catalog,
                now_unix_ms: 40,
            },
        )
        .expect_err("stale source fence");
        assert_eq!(
            error.kind(),
            ResourceIndexFactStructureTransitionErrorKind::SourceChanged
        );
    }
}
