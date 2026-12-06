//! Human boundary review is a structural transition, not a publication.
//!
//! This module performs no database or credential write. It verifies the
//! shallow source fences, applies one complete human boundary decision, and
//! prepares the exact pending Fact units that may atomically replace the
//! Boundary queue row.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use yichen_contracts::{
    RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID, RESOURCE_INDEX_PIPELINE_BATCH_SNAPSHOT_SCHEMA_VERSION,
    RESOURCE_INDEX_STAGE_SCHEMA_VERSION, ResourceIndexClassificationFact,
    ResourceIndexClassificationValue, ResourceIndexCustomFieldDefinition, ResourceIndexFactKey,
    ResourceIndexFactProvenance, ResourceIndexFactProvenanceKind, ResourceIndexFactSnapshot,
    ResourceIndexFieldValue, ResourceIndexFieldValueStatus, ResourceIndexGeneratedFactValue,
    ResourceIndexPipelineBatchSnapshot, ResourceIndexPromptCatalog,
    ResourceIndexReviewBoundaryDecision, ResourceManagerPackageLlmSemantics,
    ResourceManagerResourceInfo, ResourceManagerResourceItem,
};

use crate::fact_review_queue::{
    ResourceIndexPendingReviewBody, ResourceIndexPendingReviewPayload,
    build_pending_fact_review_payload,
};
use crate::fact_review_unit::{
    ResourceIndexFactReviewUnitScope, build_resource_index_fact_review_units,
    resource_index_fact_review_internal_group_key,
};
use crate::fact_stage::{
    ResourceFactFieldScope, compile_resource_fact_field_contracts_for_prompt_catalog,
};
use crate::resource_boundary_index::{
    ResourceBoundaryDirectoryAssessment, ResourceBoundaryDirectoryDecision,
    ResourceBoundaryDirectoryPlan, ResourceBoundaryEntryAssessment, ResourceBoundaryEntryRole,
    ResourceBoundaryIndexProjection, ResourceBoundaryItemProjection, ResourceBoundaryObservedFence,
    apply_resource_boundary_directory_decision, apply_resource_boundary_entry_decisions,
    resource_boundary_item_id, resource_boundary_observed_fence_for_scan,
    resource_boundary_source_fingerprint_sha256,
    scan_resource_boundary_with_ignored_root_entry_names, verify_resource_boundary_fences,
};
use crate::resource_boundary_projection::materialize_resource_boundary_item_projection;
use crate::review_ipc::ResourceIndexValidatedBoundaryReviewTransition;
use crate::staged_execution_envelope::{
    ResourceStagedBoundaryHandoff, ResourceStagedExecutionEnvelope, ResourceStagedExecutionPhase,
    ResourceStagedFactUnitPlanEntry, build_resource_staged_fact_unit_plan,
    validate_resource_staged_execution_transition,
};

const REVIEW_PENDING_PRODUCER_ID: &str = "resource.boundary_review";
const RESOURCE_BOUNDARY_SOURCE_ROLE: &str = "resource_boundary";

pub struct ResourceIndexBoundaryFactTransitionRequest<'a> {
    pub transition: &'a ResourceIndexValidatedBoundaryReviewTransition,
    pub source_resource: &'a ResourceManagerResourceInfo,
    pub batch_snapshot: &'a ResourceIndexPipelineBatchSnapshot,
    pub custom_fields: &'a [ResourceIndexCustomFieldDefinition],
    pub prompt_catalog: &'a ResourceIndexPromptCatalog,
    pub now_unix_ms: u64,
}

pub(crate) struct ReviewModelFieldIds {
    pub package: BTreeSet<String>,
    pub item: BTreeSet<String>,
}

/// Fully prepared replacement for one pending Boundary queue row.
///
/// The payload list is complete and ordered by the final frozen Fact plan. A
/// storage adapter must insert the entire list and delete the Boundary row in
/// one transaction or do neither.
#[derive(Clone, Debug, PartialEq)]
pub struct ResourceIndexBoundaryFactTransitionResult {
    pub owner_id: String,
    pub entry_id: String,
    pub batch_id: String,
    pub parent_run_id: String,
    pub runtime_session_id: String,
    pub boundary_unit_id: String,
    pub pending_boundary_payload_sha256: String,
    pub expected_boundary_queue_revision: u64,
    pub parent_envelope: ResourceStagedExecutionEnvelope,
    pub fact_payloads: Vec<ResourceIndexPendingReviewPayload>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceIndexBoundaryFactTransitionErrorKind {
    InvalidRequest,
    InvalidSource,
    SourceChanged,
    InvalidDecision,
    EmptyProjection,
    MaterializationFailed,
    InvalidFactPayload,
    InvalidTransition,
    Overflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceIndexBoundaryFactTransitionError {
    kind: ResourceIndexBoundaryFactTransitionErrorKind,
}

impl ResourceIndexBoundaryFactTransitionError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexBoundaryFactTransitionErrorKind {
        self.kind
    }
}

impl fmt::Display for ResourceIndexBoundaryFactTransitionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "resource boundary fact transition error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ResourceIndexBoundaryFactTransitionError {}

/// Verifies and prepares the human-determined boundary as red pending Fact
/// units. This deliberately does not publish a YCR and does not call a model.
pub fn prepare_resource_index_boundary_fact_transition(
    request: ResourceIndexBoundaryFactTransitionRequest<'_>,
) -> Result<ResourceIndexBoundaryFactTransitionResult, ResourceIndexBoundaryFactTransitionError> {
    validate_request(&request)?;
    let transition = request.transition;
    let source = request.source_resource;
    let package_root = Path::new(&source.absolute_folder_path);
    let ignored_root_entry_names = vec![source.credential_file_name.clone()];

    verify_resource_boundary_fences(
        package_root,
        &ignored_root_entry_names,
        &transition.boundary.projection.observed_fences,
        &transition.boundary.projection.source_fingerprint_sha256,
    )
    .map_err(|_| transition_error(ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged))?;

    let (projection, rejected_item_ids) = apply_boundary_decision(
        source,
        package_root,
        &ignored_root_entry_names,
        &transition.boundary.projection,
        &transition.decision,
    )?;
    if projection.items.is_empty() {
        return Err(transition_error(
            ResourceIndexBoundaryFactTransitionErrorKind::EmptyProjection,
        ));
    }

    let items = materialize_items(
        source,
        package_root,
        &projection,
        &rejected_item_ids,
        request.now_unix_ms,
    )?;
    let scopes = review_scopes(&items)?;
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
            .map_err(|_| {
                transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition)
            })?;

    // The accepted batch's custom definitions are frozen with the task. Compile
    // the same Stage 1 field contracts used by automatic execution.
    let fields = review_model_field_ids(request.custom_fields, request.prompt_catalog)?;
    if fields.item.is_empty() {
        return Err(transition_error(
            ResourceIndexBoundaryFactTransitionErrorKind::InvalidFactPayload,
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
    let mut fact_payloads = Vec::with_capacity(plan.entries.len());
    for (entry_index, entry) in plan.entries.iter().enumerate() {
        let scope = scopes_by_key
            .get(entry.internal_group_key.as_str())
            .copied()
            .ok_or_else(|| {
                transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition)
            })?;
        if entry.item_ids != scope.item_ids
            || entry.boundary_relative_paths != scope.boundary_relative_paths
            || entry.containing_group != scope.containing_group
        {
            return Err(transition_error(
                ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition,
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
                        transition_error(
                            ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition,
                        )
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let snapshot = pending_fact_snapshot(
            &entry.item_ids,
            &fields.package,
            &fields.item,
            entry_index == 0,
            &boundary.projection.source_fingerprint_sha256,
            u64::from(transition.parent_envelope.binding.attempt_generation),
            transition.boundary.source_snapshot.credential_revision,
            request.now_unix_ms,
        )?;
        let unit_scopes = vec![scope.clone()];
        let units = build_resource_index_fact_review_units(
            &unit_items,
            &snapshot,
            &unit_scopes,
            &entry.unit_run_id,
            request.now_unix_ms,
        )
        .map_err(|_| {
            transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidFactPayload)
        })?;
        let unit = units
            .first()
            .filter(|unit| units.len() == 1 && unit.unit_id == entry.unit_id)
            .ok_or_else(|| {
                transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidFactPayload)
            })?;
        let payload = build_pending_fact_review_payload(
            &transition.boundary.source_snapshot,
            &source.script_facts,
            &ResourceManagerPackageLlmSemantics::default(),
            &unit_items,
            &snapshot,
            &unit_scopes,
            unit,
        )
        .map_err(|_| {
            transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidFactPayload)
        })?;
        fact_payloads.push(payload);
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
        .ok_or_else(|| transition_error(ResourceIndexBoundaryFactTransitionErrorKind::Overflow))?;
    parent_envelope.phase = ResourceStagedExecutionPhase::ReviewReady {
        boundary,
        plan,
        completed_unit_ids,
    };
    validate_resource_staged_execution_transition(&transition.parent_envelope, &parent_envelope)
        .map_err(|_| {
            transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition)
        })?;

    let result = ResourceIndexBoundaryFactTransitionResult {
        owner_id: transition.owner_id.clone(),
        entry_id: transition.entry_id.clone(),
        batch_id: transition.batch_id.clone(),
        parent_run_id: transition.parent_run_id.clone(),
        runtime_session_id: transition.runtime_session_id.clone(),
        boundary_unit_id: transition.unit_id.clone(),
        pending_boundary_payload_sha256: transition.pending_payload_sha256.clone(),
        expected_boundary_queue_revision: transition.expected_queue_revision,
        parent_envelope,
        fact_payloads,
    };
    result.validate()?;
    Ok(result)
}

pub(crate) fn review_model_field_ids(
    custom_fields: &[ResourceIndexCustomFieldDefinition],
    prompt_catalog: &ResourceIndexPromptCatalog,
) -> Result<ReviewModelFieldIds, ResourceIndexBoundaryFactTransitionError> {
    let contracts =
        compile_resource_fact_field_contracts_for_prompt_catalog(custom_fields, prompt_catalog)
            .map_err(|_| {
                transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidFactPayload)
            })?;
    let mut package = BTreeSet::new();
    let mut item = BTreeSet::new();
    for contract in contracts {
        match contract.scope {
            ResourceFactFieldScope::Package => {
                package.insert(contract.field_id);
            }
            ResourceFactFieldScope::Item => {
                item.insert(contract.field_id);
            }
            ResourceFactFieldScope::PackageAndItem => {
                package.insert(contract.field_id.clone());
                item.insert(contract.field_id);
            }
        }
    }
    Ok(ReviewModelFieldIds { package, item })
}

impl ResourceIndexBoundaryFactTransitionResult {
    pub fn validate(&self) -> Result<(), ResourceIndexBoundaryFactTransitionError> {
        if self.owner_id.is_empty()
            || self.entry_id.is_empty()
            || self.batch_id.is_empty()
            || self.parent_run_id.is_empty()
            || self.runtime_session_id.is_empty()
            || self.boundary_unit_id.is_empty()
            || self.pending_boundary_payload_sha256.len() != 64
            || self.expected_boundary_queue_revision == 0
            || self.fact_payloads.is_empty()
            || self.parent_envelope.binding.entry_id != self.entry_id
            || self.parent_envelope.binding.run_id != self.parent_run_id
        {
            return Err(transition_error(
                ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition,
            ));
        }
        self.parent_envelope.validate().map_err(|_| {
            transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition)
        })?;
        let ResourceStagedExecutionPhase::ReviewReady { plan, .. } = &self.parent_envelope.phase
        else {
            return Err(transition_error(
                ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition,
            ));
        };
        if plan.entries.len() != self.fact_payloads.len() {
            return Err(transition_error(
                ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition,
            ));
        }
        for (entry, payload) in plan.entries.iter().zip(&self.fact_payloads) {
            payload.validate().map_err(|_| {
                transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidFactPayload)
            })?;
            let ResourceIndexPendingReviewBody::Fact(fact) = &payload.body else {
                return Err(transition_error(
                    ResourceIndexBoundaryFactTransitionErrorKind::InvalidFactPayload,
                ));
            };
            if fact.review_unit.unit_id != entry.unit_id
                || fact.review_unit.origin_run_id != entry.unit_run_id
                || fact.review_unit.item_ids != entry.item_ids
                || fact.review_unit.internal_group_key != entry.internal_group_key
            {
                return Err(transition_error(
                    ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition,
                ));
            }
        }
        Ok(())
    }
}

fn validate_request(
    request: &ResourceIndexBoundaryFactTransitionRequest<'_>,
) -> Result<(), ResourceIndexBoundaryFactTransitionError> {
    let transition = request.transition;
    let source = request.source_resource;
    source.validate().map_err(|_| {
        transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidSource)
    })?;
    request.batch_snapshot.validate().map_err(|_| {
        transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidRequest)
    })?;
    request.prompt_catalog.validate().map_err(|_| {
        transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidRequest)
    })?;
    if request.batch_snapshot.schema_version
        != RESOURCE_INDEX_PIPELINE_BATCH_SNAPSHOT_SCHEMA_VERSION
        || request.prompt_catalog.revision
            != transition.parent_envelope.binding.prompt_catalog_revision
        || request.now_unix_ms == 0
        || request.now_unix_ms < transition.boundary.completed_at_unix_ms
        || transition.boundary.source_snapshot.captured_at_unix_ms > request.now_unix_ms
        || transition.parent_envelope.binding.entry_id != transition.entry_id
        || transition.parent_envelope.binding.run_id != transition.parent_run_id
        || source.entry_id != transition.entry_id
        || source.package_name != transition.boundary.source_snapshot.package_name
        || source.package_name != transition.parent_envelope.binding.root.package_name
        || source.credential_file_name
            != transition
                .parent_envelope
                .binding
                .credential
                .credential_file_name
        || source.credential_revision != transition.boundary.source_snapshot.credential_revision
        || source.credential_revision
            != transition
                .parent_envelope
                .binding
                .credential
                .credential_revision
        || source.absolute_folder_path != transition.parent_envelope.binding.root.canonical_root
        || source.script_facts.folder_modified_at_unix_ms
            != transition
                .boundary
                .source_snapshot
                .folder_modified_at_unix_ms
        || source.script_facts.total_size_bytes
            != transition.boundary.source_snapshot.total_size_bytes
        || source.script_facts.observed_at_unix_ms > request.now_unix_ms
        || source.index_execution.attempt_count
            != transition.parent_envelope.binding.attempt_generation
    {
        return Err(transition_error(
            ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged,
        ));
    }
    let credential_path = Path::new(&source.credential_absolute_path);
    if !credential_path.is_absolute()
        || credential_path.parent() != Some(Path::new(&source.absolute_folder_path))
        || credential_path.file_name().and_then(|name| name.to_str())
            != Some(source.credential_file_name.as_str())
    {
        return Err(transition_error(
            ResourceIndexBoundaryFactTransitionErrorKind::InvalidSource,
        ));
    }
    Ok(())
}

pub(crate) fn apply_boundary_decision(
    source: &ResourceManagerResourceInfo,
    package_root: &Path,
    ignored_root_entry_names: &[String],
    current: &ResourceBoundaryIndexProjection,
    decision: &ResourceIndexReviewBoundaryDecision,
) -> Result<
    (ResourceBoundaryIndexProjection, BTreeSet<String>),
    ResourceIndexBoundaryFactTransitionError,
> {
    current.validate().map_err(|_| {
        transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidRequest)
    })?;
    decision.validate().map_err(|_| {
        transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision)
    })?;
    let mut items = current
        .items
        .iter()
        .cloned()
        .map(|item| (item.boundary_relative_path.clone(), item))
        .collect::<BTreeMap<_, _>>();
    let mut fences = current
        .observed_fences
        .iter()
        .cloned()
        .map(|fence| (fence.boundary_relative_path.clone(), fence))
        .collect::<BTreeMap<_, _>>();
    let mut excluded_entry_count = current.excluded_entry_count;

    for resolution in &decision.resolve_boundaries {
        match resolution.resolution {
            yichen_contracts::ResourceIndexBoundaryResolution::KeepAsItem => {
                let (projection, fence) = projection_for_review_boundary(
                    package_root,
                    ignored_root_entry_names,
                    &resolution.boundary_relative_path,
                )?;
                insert_fence(&mut fences, fence)?;
                if items
                    .insert(projection.boundary_relative_path.clone(), projection)
                    .is_some()
                {
                    return Err(transition_error(
                        ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision,
                    ));
                }
            }
            yichen_contracts::ResourceIndexBoundaryResolution::Exclude => {
                excluded_entry_count = excluded_entry_count.checked_add(1).ok_or_else(|| {
                    transition_error(ResourceIndexBoundaryFactTransitionErrorKind::Overflow)
                })?;
            }
        }
    }

    for expand in &decision.expand_directories {
        if let Some(item_id) = &expand.item_id {
            let expected_id =
                resource_boundary_item_id(source.resource_id, &expand.boundary_relative_path)
                    .map_err(|_| {
                        transition_error(
                            ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision,
                        )
                    })?;
            let target = items
                .get(&expand.boundary_relative_path)
                .filter(|target| {
                    expected_id == *item_id
                        && target.metadata.kind
                            == crate::resource_boundary_index::ResourceBoundaryEntryKind::Directory
                })
                .ok_or_else(|| {
                    transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision)
                })?;
            let _ = target;
            items.remove(&expand.boundary_relative_path);
        }
        let scan = scan_resource_boundary_with_ignored_root_entry_names(
            package_root,
            Path::new(&expand.boundary_relative_path),
            ignored_root_entry_names,
        )
        .map_err(|_| {
            transition_error(ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged)
        })?;
        if scan.entries.is_empty() {
            return Err(transition_error(
                ResourceIndexBoundaryFactTransitionErrorKind::EmptyProjection,
            ));
        }
        insert_fence(
            &mut fences,
            resource_boundary_observed_fence_for_scan(&scan).map_err(|_| {
                transition_error(ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged)
            })?,
        )?;
        let decisions = scan
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.relative_path.clone(),
                    ResourceBoundaryEntryAssessment {
                        role: ResourceBoundaryEntryRole::Item,
                        reason: "human_expand_immediate_children".to_owned(),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        let application =
            apply_resource_boundary_entry_decisions(&scan, &decisions).map_err(|_| {
                transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision)
            })?;
        if !application.review.is_empty()
            || !application.next_layer_scans.is_empty()
            || application.items.is_empty()
        {
            return Err(transition_error(
                ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision,
            ));
        }
        for item in application.items {
            if items
                .insert(item.boundary_relative_path.clone(), item)
                .is_some()
            {
                return Err(transition_error(
                    ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision,
                ));
            }
        }
    }

    for merge in &decision.merge_containing_groups {
        let mut actual_child_ids = items
            .values()
            .filter(|item| {
                item.containing_group.as_deref() == Some(merge.containing_group.as_str())
                    && boundary_parent(&item.boundary_relative_path)
                        == merge.parent_boundary_relative_path
            })
            .map(|item| {
                resource_boundary_item_id(source.resource_id, &item.boundary_relative_path).map_err(
                    |_| {
                        transition_error(
                            ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision,
                        )
                    },
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        actual_child_ids.sort();
        if actual_child_ids != merge.child_item_ids {
            return Err(transition_error(
                ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision,
            ));
        }
        let scan = scan_resource_boundary_with_ignored_root_entry_names(
            package_root,
            Path::new(&merge.parent_boundary_relative_path),
            ignored_root_entry_names,
        )
        .map_err(|_| {
            transition_error(ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged)
        })?;
        insert_fence(
            &mut fences,
            resource_boundary_observed_fence_for_scan(&scan).map_err(|_| {
                transition_error(ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged)
            })?,
        )?;
        let plan = apply_resource_boundary_directory_decision(
            &scan,
            &ResourceBoundaryDirectoryAssessment {
                decision: ResourceBoundaryDirectoryDecision::One,
                reason: "human_merge_containing_group".to_owned(),
            },
        )
        .map_err(|_| {
            transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision)
        })?;
        let ResourceBoundaryDirectoryPlan::SingleItem(parent) = plan else {
            return Err(transition_error(
                ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision,
            ));
        };
        let child_paths = items
            .values()
            .filter(|item| {
                item.containing_group.as_deref() == Some(merge.containing_group.as_str())
                    && boundary_parent(&item.boundary_relative_path)
                        == merge.parent_boundary_relative_path
            })
            .map(|item| item.boundary_relative_path.clone())
            .collect::<Vec<_>>();
        for path in child_paths {
            items.remove(&path);
        }
        if items
            .insert(parent.boundary_relative_path.clone(), parent)
            .is_some()
        {
            return Err(transition_error(
                ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision,
            ));
        }
    }

    let projected_item_ids = items
        .values()
        .map(|item| {
            resource_boundary_item_id(source.resource_id, &item.boundary_relative_path).map_err(
                |_| transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision),
            )
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    let rejected_item_ids = decision
        .reject_item_ids
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>();
    if !rejected_item_ids.is_subset(&projected_item_ids) {
        return Err(transition_error(
            ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision,
        ));
    }

    let observed_fences = fences.into_values().collect::<Vec<_>>();
    let source_fingerprint_sha256 = resource_boundary_source_fingerprint_sha256(&observed_fences)
        .map_err(|_| {
        transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition)
    })?;
    let projection = ResourceBoundaryIndexProjection {
        package_name: current.package_name.clone(),
        requires_review: false,
        items: items.into_values().collect(),
        review: Vec::new(),
        observed_fences,
        source_fingerprint_sha256,
        excluded_entry_count,
    };
    projection.validate().map_err(|_| {
        transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition)
    })?;
    Ok((projection, rejected_item_ids))
}

pub(crate) fn materialize_items(
    source: &ResourceManagerResourceInfo,
    package_root: &Path,
    projection: &ResourceBoundaryIndexProjection,
    rejected_item_ids: &BTreeSet<String>,
    now_unix_ms: u64,
) -> Result<Vec<ResourceManagerResourceItem>, ResourceIndexBoundaryFactTransitionError> {
    let previous = source
        .items
        .iter()
        .map(|item| (item.item_id.as_str(), item))
        .collect::<BTreeMap<_, _>>();
    let mut items = projection
        .items
        .iter()
        .map(|boundary| {
            let item_id =
                resource_boundary_item_id(source.resource_id, &boundary.boundary_relative_path)
                    .map_err(|_| {
                        transition_error(
                            ResourceIndexBoundaryFactTransitionErrorKind::MaterializationFailed,
                        )
                    })?;
            let previous = previous.get(item_id.as_str()).copied();
            let mut item = materialize_resource_boundary_item_projection(
                source.resource_id,
                package_root,
                boundary,
                &projection.source_fingerprint_sha256,
                now_unix_ms,
                previous,
            )
            .map_err(|_| {
                transition_error(
                    ResourceIndexBoundaryFactTransitionErrorKind::MaterializationFailed,
                )
            })?;
            // All model-authored content is deliberately cleared. The rejection
            // list remains validated above, but newly materialized boundary Fact
            // units are red regardless of how each item entered the projection.
            item.llm_semantics = Default::default();
            if rejected_item_ids.contains(&item.item_id) {
                item.llm_semantics = Default::default();
            }
            item.validate().map_err(|_| {
                transition_error(
                    ResourceIndexBoundaryFactTransitionErrorKind::MaterializationFailed,
                )
            })?;
            Ok(item)
        })
        .collect::<Result<Vec<_>, _>>()?;
    items.sort_by(|left, right| left.item_id.cmp(&right.item_id));
    Ok(items)
}

pub(crate) fn review_scopes(
    items: &[ResourceManagerResourceItem],
) -> Result<Vec<ResourceIndexFactReviewUnitScope>, ResourceIndexBoundaryFactTransitionError> {
    let mut grouped = BTreeMap::<String, (Option<String>, Vec<String>, Vec<String>)>::new();
    for item in items {
        let boundary_path = item_boundary_relative_path(item)?.to_owned();
        let grouping_identity = if item.containing_group.is_some() {
            boundary_parent(&boundary_path)
        } else {
            boundary_path.clone()
        };
        let (_, item_ids, boundary_paths) = grouped
            .entry(grouping_identity)
            .or_insert_with(|| (item.containing_group.clone(), Vec::new(), Vec::new()));
        item_ids.push(item.item_id.clone());
        boundary_paths.push(boundary_path);
    }
    let mut scopes = Vec::with_capacity(grouped.len());
    for (_, (containing_group, mut item_ids, mut boundary_relative_paths)) in grouped {
        item_ids.sort();
        boundary_relative_paths.sort();
        let internal_group_key = resource_index_fact_review_internal_group_key(
            containing_group.as_deref(),
            &boundary_relative_paths,
        )
        .map_err(|_| {
            transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition)
        })?;
        scopes.push(ResourceIndexFactReviewUnitScope {
            item_ids,
            boundary_relative_paths,
            containing_group,
            internal_group_key,
        });
    }
    scopes.sort_by(|left, right| left.item_ids[0].cmp(&right.item_ids[0]));
    Ok(scopes)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn pending_fact_snapshot(
    item_ids: &[String],
    package_fields: &BTreeSet<String>,
    item_fields: &BTreeSet<String>,
    owns_package_fields: bool,
    source_fingerprint_sha256: &str,
    generation: u64,
    credential_revision: u64,
    now_unix_ms: u64,
) -> Result<ResourceIndexFactSnapshot, ResourceIndexBoundaryFactTransitionError> {
    let provenance = ResourceIndexFactProvenance {
        kind: ResourceIndexFactProvenanceKind::ReviewPending,
        producer_id: REVIEW_PENDING_PRODUCER_ID.to_owned(),
        run_id: None,
        model_ref: None,
        source_urls: Vec::new(),
        recorded_at_unix_ms: now_unix_ms,
    };
    let mut required_facts = Vec::with_capacity(
        item_ids
            .len()
            .saturating_mul(item_fields.len())
            .saturating_add(if owns_package_fields {
                package_fields.len()
            } else {
                0
            }),
    );
    let mut generated_values = Vec::with_capacity(required_facts.capacity());
    if owns_package_fields {
        for field_id in package_fields {
            required_facts.push(ResourceIndexFactKey {
                item_id: None,
                field_id: field_id.clone(),
            });
            generated_values.push(ResourceIndexGeneratedFactValue {
                item_id: None,
                value: ResourceIndexFieldValue {
                    field_id: field_id.clone(),
                    status: ResourceIndexFieldValueStatus::Unknown,
                    values: Vec::new(),
                    evidence_urls: Vec::new(),
                },
                provenance: provenance.clone(),
            });
        }
    }
    for item_id in item_ids {
        for field_id in item_fields {
            required_facts.push(ResourceIndexFactKey {
                item_id: Some(item_id.clone()),
                field_id: field_id.clone(),
            });
            generated_values.push(ResourceIndexGeneratedFactValue {
                item_id: Some(item_id.clone()),
                value: ResourceIndexFieldValue {
                    field_id: field_id.clone(),
                    status: ResourceIndexFieldValueStatus::Unknown,
                    values: Vec::new(),
                    evidence_urls: Vec::new(),
                },
                provenance: provenance.clone(),
            });
        }
    }
    let classifications = item_ids
        .iter()
        .map(|item_id| ResourceIndexClassificationFact {
            item_id: item_id.clone(),
            generated: ResourceIndexClassificationValue {
                status: ResourceIndexFieldValueStatus::Unknown,
                classification_id: None,
                confidence_basis_points: None,
                rationale: None,
                provenance: provenance.clone(),
            },
            human_override: None,
        })
        .collect();
    let snapshot = ResourceIndexFactSnapshot {
        schema_id: RESOURCE_INDEX_FACT_SNAPSHOT_SCHEMA_ID.to_owned(),
        schema_version: RESOURCE_INDEX_STAGE_SCHEMA_VERSION,
        revision: 1,
        generation,
        credential_revision,
        source_fingerprint_sha256: source_fingerprint_sha256.to_owned(),
        item_ids: item_ids.to_vec(),
        required_facts,
        script_values: Vec::new(),
        generated_values,
        human_overrides: Vec::new(),
        classifications,
        requires_review: true,
        captured_at_unix_ms: now_unix_ms,
    };
    snapshot.validate().map_err(|_| {
        transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidFactPayload)
    })?;
    Ok(snapshot)
}

fn projection_for_review_boundary(
    package_root: &Path,
    ignored_root_entry_names: &[String],
    boundary_relative_path: &str,
) -> Result<
    (
        ResourceBoundaryItemProjection,
        ResourceBoundaryObservedFence,
    ),
    ResourceIndexBoundaryFactTransitionError,
> {
    if boundary_relative_path == "." {
        let scan = scan_resource_boundary_with_ignored_root_entry_names(
            package_root,
            Path::new("."),
            ignored_root_entry_names,
        )
        .map_err(|_| {
            transition_error(ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged)
        })?;
        let fence = resource_boundary_observed_fence_for_scan(&scan).map_err(|_| {
            transition_error(ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged)
        })?;
        let plan = apply_resource_boundary_directory_decision(
            &scan,
            &ResourceBoundaryDirectoryAssessment {
                decision: ResourceBoundaryDirectoryDecision::One,
                reason: "human_keep_boundary_as_item".to_owned(),
            },
        )
        .map_err(|_| {
            transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision)
        })?;
        let ResourceBoundaryDirectoryPlan::SingleItem(item) = plan else {
            return Err(transition_error(
                ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision,
            ));
        };
        return Ok((item, fence));
    }

    let parent = boundary_parent(boundary_relative_path);
    let scan = scan_resource_boundary_with_ignored_root_entry_names(
        package_root,
        Path::new(&parent),
        ignored_root_entry_names,
    )
    .map_err(|_| transition_error(ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged))?;
    let fence = resource_boundary_observed_fence_for_scan(&scan).map_err(|_| {
        transition_error(ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged)
    })?;
    if !scan
        .entries
        .iter()
        .any(|entry| entry.relative_path == boundary_relative_path)
    {
        return Err(transition_error(
            ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged,
        ));
    }
    let decisions = scan
        .entries
        .iter()
        .map(|entry| {
            (
                entry.relative_path.clone(),
                ResourceBoundaryEntryAssessment {
                    role: if entry.relative_path == boundary_relative_path {
                        ResourceBoundaryEntryRole::Item
                    } else {
                        ResourceBoundaryEntryRole::Exclude
                    },
                    reason: "human_keep_boundary_as_item".to_owned(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let application = apply_resource_boundary_entry_decisions(&scan, &decisions).map_err(|_| {
        transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision)
    })?;
    if application.items.len() != 1
        || !application.review.is_empty()
        || !application.next_layer_scans.is_empty()
    {
        return Err(transition_error(
            ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision,
        ));
    }
    Ok((
        application.items.into_iter().next().ok_or_else(|| {
            transition_error(ResourceIndexBoundaryFactTransitionErrorKind::InvalidDecision)
        })?,
        fence,
    ))
}

fn insert_fence(
    fences: &mut BTreeMap<String, ResourceBoundaryObservedFence>,
    fence: ResourceBoundaryObservedFence,
) -> Result<(), ResourceIndexBoundaryFactTransitionError> {
    if let Some(existing) = fences.get(&fence.boundary_relative_path) {
        if existing != &fence {
            return Err(transition_error(
                ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged,
            ));
        }
        return Ok(());
    }
    fences.insert(fence.boundary_relative_path.clone(), fence);
    Ok(())
}

fn item_boundary_relative_path(
    item: &ResourceManagerResourceItem,
) -> Result<&str, ResourceIndexBoundaryFactTransitionError> {
    let mut refs = item
        .source_refs
        .iter()
        .filter(|source| source.role == RESOURCE_BOUNDARY_SOURCE_ROLE);
    let path = refs.next().map(|source| source.relative_ref.as_str());
    match (path, refs.next()) {
        (Some(path), None) => Ok(path),
        _ => Err(transition_error(
            ResourceIndexBoundaryFactTransitionErrorKind::InvalidTransition,
        )),
    }
}

pub(crate) fn boundary_parent(path: &str) -> String {
    path.rsplit_once('/')
        .map_or_else(|| ".".to_owned(), |(parent, _)| parent.to_owned())
}

const fn transition_error(
    kind: ResourceIndexBoundaryFactTransitionErrorKind,
) -> ResourceIndexBoundaryFactTransitionError {
    ResourceIndexBoundaryFactTransitionError { kind }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use yichen_contracts::{
        LlmToolboxRoute, RESOURCE_INDEX_PIPELINE_PROFILE_QUICK, ResourceBoundaryKind,
        ResourceIndexBoundaryExpandPatch, ResourceIndexReviewBoundaryDecision,
        ResourceIndexReviewDecision, ResourceIndexReviewUnitSaveDecision,
        ResourceIndexStageExecutionMode, ResourceManagerFactCompleteness,
        ResourceManagerIndexExecution, ResourceManagerIndexStatus,
        ResourceManagerPackageScriptFacts,
    };

    use super::*;
    use crate::fact_review_queue::{
        ResourceIndexPendingReviewBody, build_pending_boundary_review_payload,
    };
    use crate::resource_boundary_index::{
        ResourceBoundaryReviewEntry, resource_boundary_observed_fence_for_scan,
    };
    use crate::review_ipc::resource_index_boundary_transition_from_save_decision;
    use crate::staged_execution_envelope::{
        RESOURCE_STAGED_EXECUTION_ENVELOPE_ENGINE_VERSION,
        RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_ID,
        RESOURCE_STAGED_EXECUTION_ENVELOPE_SCHEMA_VERSION, ResourceStagedExecutionBinding,
        ResourceStagedExecutionCredentialBinding, ResourceStagedExecutionRootBinding,
    };
    use crate::storage::{
        RESOURCE_INDEX_REVIEW_PENDING_CODE, ResourceIndexPendingReviewRecord,
        ResourceIndexPendingReviewStatus, ResourceIndexPendingReviewUnitKind,
    };

    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(1);

    pub(crate) struct Fixture {
        outer: PathBuf,
        pub(crate) root: PathBuf,
        pub(crate) source: ResourceManagerResourceInfo,
        pub(crate) snapshot: ResourceIndexPipelineBatchSnapshot,
        pub(crate) custom_fields: Vec<ResourceIndexCustomFieldDefinition>,
        pub(crate) prompt_catalog: ResourceIndexPromptCatalog,
        pub(crate) pending_boundary: ResourceIndexPendingReviewRecord,
        transition: ResourceIndexValidatedBoundaryReviewTransition,
    }

    impl Fixture {
        pub(crate) fn new() -> Self {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("test clock")
                .as_nanos();
            let outer = std::env::temp_dir().join(format!(
                "yichen-boundary-fact-transition-{}-{now}-{}",
                std::process::id(),
                NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
            ));
            let root = outer.join("Package");
            fs::create_dir_all(root.join("Artbooks/Volume One")).expect("first child");
            fs::create_dir_all(root.join("Artbooks/Volume Two")).expect("second child");
            let credential = root.join("resource.ycr");
            fs::write(&credential, b"ignored credential").expect("credential placeholder");
            settle_boundary_metadata(&root, Path::new("."));
            settle_boundary_metadata(&root, Path::new("Artbooks"));
            settle_boundary_metadata(&root, Path::new("Artbooks/Volume One"));
            settle_boundary_metadata(&root, Path::new("Artbooks/Volume Two"));

            let scan = scan_resource_boundary_with_ignored_root_entry_names(
                &root,
                Path::new("."),
                &["resource.ycr".to_owned()],
            )
            .expect("root scan");
            let observed_fences =
                vec![resource_boundary_observed_fence_for_scan(&scan).expect("root fence")];
            let projection = ResourceBoundaryIndexProjection {
                package_name: "Package".to_owned(),
                requires_review: true,
                items: Vec::new(),
                review: vec![ResourceBoundaryReviewEntry {
                    boundary_relative_path: "Artbooks".to_owned(),
                    reason: "ambiguous resource boundary".to_owned(),
                }],
                source_fingerprint_sha256: resource_boundary_source_fingerprint_sha256(
                    &observed_fences,
                )
                .expect("source fingerprint"),
                observed_fences,
                excluded_entry_count: 0,
            };
            projection.validate().expect("boundary projection");
            let source_snapshot = yichen_contracts::ResourceIndexSourceSnapshot {
                package_name: "Package".to_owned(),
                credential_revision: 1,
                folder_modified_at_unix_ms: None,
                total_size_bytes: None,
                captured_at_unix_ms: 10,
            };
            let payload =
                build_pending_boundary_review_payload(&source_snapshot, "run-1", projection, 20)
                    .expect("boundary payload");
            let boundary = match &payload.body {
                ResourceIndexPendingReviewBody::Boundary(boundary) => boundary.clone(),
                ResourceIndexPendingReviewBody::Fact(_) => panic!("expected boundary"),
            };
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
                        credential_file_name: "resource.ycr".to_owned(),
                        credential_revision: 1,
                    },
                    root: ResourceStagedExecutionRootBinding {
                        canonical_root: root.to_string_lossy().into_owned(),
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
            let payload_sha256 = payload.canonical_sha256().expect("payload digest");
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
                payload,
                payload_sha256: payload_sha256.clone(),
                source_fingerprint_sha256: boundary.projection.source_fingerprint_sha256.clone(),
                parent_envelope: serde_json::to_value(parent_envelope)
                    .expect("parent envelope JSON"),
                status: ResourceIndexPendingReviewStatus::Pending,
                revision: 1,
                publish_token: None,
                created_at_unix_ms: 20,
                updated_at_unix_ms: 20,
            };
            let review_id = boundary.review_entries[0].review_id.clone();
            let save = ResourceIndexReviewUnitSaveDecision {
                entry_id: record.entry_id.clone(),
                unit_id: record.unit_id.clone(),
                payload_sha256,
                decision: ResourceIndexReviewDecision::Boundary(
                    ResourceIndexReviewBoundaryDecision {
                        resolve_boundaries: Vec::new(),
                        expand_directories: vec![ResourceIndexBoundaryExpandPatch {
                            item_id: None,
                            review_id: Some(review_id),
                            boundary_relative_path: "Artbooks".to_owned(),
                        }],
                        reject_item_ids: Vec::new(),
                        merge_containing_groups: Vec::new(),
                    },
                ),
            };
            let transition = resource_index_boundary_transition_from_save_decision(&record, &save)
                .expect("validated transition");

            let index_execution = ResourceManagerIndexExecution {
                attempt_count: 1,
                last_feedback_code: Some(RESOURCE_INDEX_REVIEW_PENDING_CODE.to_owned()),
                ..ResourceManagerIndexExecution::default()
            };
            let source = ResourceManagerResourceInfo {
                entry_id: "entry-1".to_owned(),
                resource_id: 41,
                record_revision: 2,
                package_name: "Package".to_owned(),
                absolute_folder_path: root.to_string_lossy().into_owned(),
                credential_absolute_path: credential.to_string_lossy().into_owned(),
                credential_file_name: "resource.ycr".to_owned(),
                credential_revision: 1,
                credential_updated_at_unix_ms: 10,
                credential_modified_at_unix_ms: None,
                credential_size_bytes: None,
                status: ResourceManagerIndexStatus::Unindexed,
                source_issue: None,
                index_execution,
                total_size_bytes: None,
                is_latest: None,
                category: None,
                keywords: Vec::new(),
                item_count: 0,
                item_summary: Vec::new(),
                script_facts: ResourceManagerPackageScriptFacts {
                    boundary_kind: ResourceBoundaryKind::Directory,
                    primary_entry_ref: ".".to_owned(),
                    folder_modified_at_unix_ms: None,
                    indexed_folder_modified_at_unix_ms: None,
                    total_size_bytes: None,
                    observed_at_unix_ms: 10,
                    extractor_id: "resource.boundary_index".to_owned(),
                    extractor_version: "1".to_owned(),
                    completeness: ResourceManagerFactCompleteness::Complete,
                },
                llm_semantics: Default::default(),
                items: Vec::new(),
                user_metadata_by_item_id: Default::default(),
                icon_descriptors_by_item_id: Default::default(),
                information_preview_by_item_id: Default::default(),
                stage2_admissions: Vec::new(),
                artifact_refs: Vec::new(),
                orphaned_artifacts: Vec::new(),
                index_document_revision: None,
                index_stage: Default::default(),
                indexed_at_unix_ms: None,
                update_detected: None,
                knowledge_indexed: false,
                information_indexed: false,
            };
            source.validate().expect("source resource");
            let snapshot = crate::resource_index_pipeline_batch_snapshot(
                RESOURCE_INDEX_PIPELINE_PROFILE_QUICK,
            )
            .expect("pipeline snapshot");
            let prompt_catalog = yichen_contracts::default_resource_index_prompt_catalog();
            Self {
                outer,
                root,
                source,
                snapshot,
                custom_fields: vec![ResourceIndexCustomFieldDefinition {
                    field_id: "package_note".to_owned(),
                    display_name: "Package note".to_owned(),
                    explanation: "A package-level review note.".to_owned(),
                    instructions: "Fill the package-level note.".to_owned(),
                    format: yichen_contracts::ResourceIndexCustomFieldFormat::SingleTerm,
                    min_values: 1,
                    max_values: 1,
                    options: Vec::new(),
                }],
                prompt_catalog,
                pending_boundary: record,
                transition,
            }
        }

        pub(crate) fn prepare(
            &self,
        ) -> Result<
            ResourceIndexBoundaryFactTransitionResult,
            ResourceIndexBoundaryFactTransitionError,
        > {
            prepare_resource_index_boundary_fact_transition(
                ResourceIndexBoundaryFactTransitionRequest {
                    transition: &self.transition,
                    source_resource: &self.source,
                    batch_snapshot: &self.snapshot,
                    custom_fields: &self.custom_fields,
                    prompt_catalog: &self.prompt_catalog,
                    now_unix_ms: 30,
                },
            )
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.outer);
        }
    }

    fn settle_boundary_metadata(root: &Path, relative: &Path) {
        let ignored = ["resource.ycr".to_owned()];
        let mut previous = None;
        let mut stable_samples = 0_u8;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(25));
            let scan =
                scan_resource_boundary_with_ignored_root_entry_names(root, relative, &ignored)
                    .expect("settling boundary scan");
            let fence =
                resource_boundary_observed_fence_for_scan(&scan).expect("settling boundary fence");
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
        panic!("boundary fixture metadata did not settle");
    }

    #[test]
    fn boundary_expansion_becomes_one_atomic_red_fact_group() {
        let fixture = Fixture::new();
        let expected_fields =
            review_model_field_ids(&fixture.custom_fields, &fixture.prompt_catalog)
                .expect("frozen Stage 1 fields");
        let result = fixture.prepare().expect("prepared fact transition");
        result.validate().expect("result validates");
        assert_eq!(result.fact_payloads.len(), 1);
        let fact = result.fact_payloads[0].as_fact().expect("fact payload");
        assert_eq!(fact.items.len(), 2);
        assert_eq!(
            fact.review_unit.containing_group.as_deref(),
            Some("Artbooks")
        );
        assert!(fact.fact_snapshot.script_values.is_empty());
        assert_eq!(
            fact.fact_snapshot
                .generated_values
                .iter()
                .map(|value| value.value.field_id.clone())
                .collect::<BTreeSet<_>>(),
            expected_fields
                .package
                .union(&expected_fields.item)
                .cloned()
                .collect()
        );
        assert_eq!(
            fact.fact_snapshot
                .generated_values
                .iter()
                .filter(|value| value.item_id.is_none())
                .map(|value| value.value.field_id.as_str())
                .collect::<Vec<_>>(),
            expected_fields
                .package
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
        );
        assert!(fact.fact_snapshot.generated_values.iter().all(|value| {
            value.value.status == ResourceIndexFieldValueStatus::Unknown
                && value.provenance.kind == ResourceIndexFactProvenanceKind::ReviewPending
                && value.provenance.run_id.is_none()
        }));
        assert!(fact.fact_snapshot.classifications.iter().all(|value| {
            value.generated.status == ResourceIndexFieldValueStatus::Unknown
                && value.generated.classification_id.is_none()
                && value.generated.provenance.kind == ResourceIndexFactProvenanceKind::ReviewPending
        }));
        // Mechanical facts remain complete in their dedicated package/item
        // projections; item review payloads intentionally carry no duplicate
        // package-scoped script value.
        assert_eq!(fact.package_script_facts, fixture.source.script_facts);
        assert!(fact.items.iter().all(|item| {
            item.script_facts.completeness == ResourceManagerFactCompleteness::Complete
        }));
        assert!(matches!(
            result.parent_envelope.phase,
            ResourceStagedExecutionPhase::ReviewReady { .. }
        ));
    }

    #[test]
    fn frozen_custom_definitions_are_the_package_field_authority() {
        let fixture = Fixture::new();
        let fields = review_model_field_ids(&fixture.custom_fields, &fixture.prompt_catalog)
            .expect("frozen Stage 1 fields");
        assert!(fields.package.contains("package_note"));
        assert!(!fields.item.contains("package_note"));
    }

    #[test]
    fn current_catalog_does_not_reintroduce_retired_resource_type_during_boundary_review() {
        let fixture = Fixture::new();
        let result = fixture.prepare().expect("current boundary transition");
        assert!(result.fact_payloads.iter().all(|payload| {
            payload
                .as_fact()
                .expect("Fact payload")
                .fact_snapshot
                .generated_values
                .iter()
                .all(|value| value.value.field_id != "fact.resource_type")
        }));
    }

    #[test]
    fn stale_shallow_source_rejects_before_fact_units_are_prepared() {
        let fixture = Fixture::new();
        fs::write(fixture.root.join("late-file.bin"), b"changed").expect("source mutation");
        let error = fixture.prepare().expect_err("stale boundary fence");
        assert_eq!(
            error.kind(),
            ResourceIndexBoundaryFactTransitionErrorKind::SourceChanged
        );
    }
}
