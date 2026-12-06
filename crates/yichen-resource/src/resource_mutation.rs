use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    RESOURCE_MUTATION_MAX_STEPS, RESOURCE_MUTATION_MAX_SUBJECTS, RESOURCE_MUTATION_PLAN_REVISION,
    ResourceBoundaryEntry, ResourceBoundaryEntryKind, ResourceBoundaryKind,
    ResourceManagerFactCompleteness, ResourceManagerIndexExecution, ResourceManagerIndexStatus,
    ResourceManagerResourceInfo, ResourceMutationAffectedSubject,
    ResourceMutationCatalogOwnerAction, ResourceMutationExecutionResult,
    ResourceMutationLocalBlocker, ResourceMutationOperationKind, ResourceMutationOwnerAction,
    ResourceMutationOwnerReceipt, ResourceMutationPlan, ResourceMutationPlanStep,
    ResourceMutationRequest, ResourceMutationResourceImpact, ResourceMutationResourceInventory,
    ResourceMutationStage1OwnerAction, ResourceMutationStage2OwnerAction,
    ResourceMutationStage3OwnerAction, ResourceMutationStepReceipt, resource_mutation_plan_sha256,
};

use crate::index_artifacts::RESOURCE_INDEX_ARTIFACT_EXTENSION_NAMESPACE_PREFIX;
use crate::temporary_index_commit::TEMPORARY_INDEX_EXTENSION_NAMESPACE;
use crate::{
    CredentialFileLock, ResourceCredentialPackage, read_package, replace_package, write_new_package,
};

const RESOURCE_MUTATION_SOURCE_CHANGED_REASON: &str = "resource.mutation_source_changed";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceMutationPlanningErrorKind {
    InvalidRequest,
    InventoryMismatch,
    RevisionConflict,
    SourceFenceConflict,
    Integrity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceMutationPlanningError {
    kind: ResourceMutationPlanningErrorKind,
}

impl ResourceMutationPlanningError {
    #[must_use]
    pub const fn kind(&self) -> ResourceMutationPlanningErrorKind {
        self.kind
    }
}

fn planning_error(kind: ResourceMutationPlanningErrorKind) -> ResourceMutationPlanningError {
    ResourceMutationPlanningError { kind }
}

/// Creates an immutable impact preview. The caller must collect inventories
/// from each stage owner before calling this function; the planner does not
/// query or write stage tables itself.
pub fn plan_resource_mutation(
    request: &ResourceMutationRequest,
    inventories: &[ResourceMutationResourceInventory],
    planned_at_unix_ms: u64,
) -> Result<ResourceMutationPlan, ResourceMutationPlanningError> {
    request
        .validate()
        .map_err(|_| planning_error(ResourceMutationPlanningErrorKind::InvalidRequest))?;
    if planned_at_unix_ms < request.requested_at_unix_ms
        || inventories.len() != request.targets.len()
        || inventories
            .windows(2)
            .any(|window| window[0].resource_id >= window[1].resource_id)
    {
        return Err(planning_error(
            ResourceMutationPlanningErrorKind::InventoryMismatch,
        ));
    }

    let mut subject_count = 0_usize;
    for (target, inventory) in request.targets.iter().zip(inventories) {
        inventory
            .validate()
            .map_err(|_| planning_error(ResourceMutationPlanningErrorKind::Integrity))?;
        if inventory.owner_id != request.owner_id || inventory.resource_id != target.resource_id {
            return Err(planning_error(
                ResourceMutationPlanningErrorKind::InventoryMismatch,
            ));
        }
        if inventory.observed_resource_revision != target.expected_resource_revision {
            return Err(planning_error(
                ResourceMutationPlanningErrorKind::RevisionConflict,
            ));
        }
        if inventory.observed_source_fence_sha256 != target.expected_source_fence_sha256 {
            return Err(planning_error(
                ResourceMutationPlanningErrorKind::SourceFenceConflict,
            ));
        }
        subject_count = subject_count.saturating_add(inventory.subjects.len());
    }
    if subject_count > RESOURCE_MUTATION_MAX_SUBJECTS {
        return Err(planning_error(ResourceMutationPlanningErrorKind::Integrity));
    }
    let affected_resources = inventories.to_vec();
    validate_identity_operation(&request.operation, &affected_resources)?;
    let blockers = selected_blockers(&affected_resources, request.operation.kind());
    let actions = build_owner_actions(
        &affected_resources,
        &request.operation,
        request.expected_catalog_revision,
        &request.targets,
    )?;
    if actions.len() > RESOURCE_MUTATION_MAX_STEPS || actions.len() > u32::MAX as usize {
        return Err(planning_error(ResourceMutationPlanningErrorKind::Integrity));
    }
    let steps = actions
        .into_iter()
        .enumerate()
        .map(|(index, action)| ResourceMutationPlanStep {
            sequence: u32::try_from(index + 1).expect("bounded mutation step sequence"),
            action,
        })
        .collect();
    let mut plan = ResourceMutationPlan {
        plan_id: request.mutation_id.clone(),
        plan_revision: RESOURCE_MUTATION_PLAN_REVISION,
        owner_id: request.owner_id.clone(),
        operation: request.operation.clone(),
        expected_catalog_revision: request.expected_catalog_revision,
        targets: request.targets.clone(),
        affected_resources,
        blockers,
        steps,
        planned_at_unix_ms,
        plan_sha256: String::new(),
    };
    plan.plan_sha256 = resource_mutation_plan_sha256(&plan)
        .map_err(|_| planning_error(ResourceMutationPlanningErrorKind::Integrity))?;
    validate_resource_mutation_plan(&plan)?;
    Ok(plan)
}

pub fn validate_resource_mutation_plan(
    plan: &ResourceMutationPlan,
) -> Result<(), ResourceMutationPlanningError> {
    ResourceMutationRequest {
        mutation_id: plan.plan_id.clone(),
        owner_id: plan.owner_id.clone(),
        operation: plan.operation.clone(),
        expected_catalog_revision: plan.expected_catalog_revision,
        targets: plan.targets.clone(),
        requested_at_unix_ms: plan.planned_at_unix_ms,
    }
    .validate()
    .map_err(|_| planning_error(ResourceMutationPlanningErrorKind::InvalidRequest))?;
    if plan.plan_revision != RESOURCE_MUTATION_PLAN_REVISION
        || resource_mutation_plan_sha256(plan)
            .map_err(|_| planning_error(ResourceMutationPlanningErrorKind::Integrity))?
            != plan.plan_sha256
        || plan.affected_resources.len() != plan.targets.len()
        || plan
            .affected_resources
            .windows(2)
            .any(|window| window[0].resource_id >= window[1].resource_id)
    {
        return Err(planning_error(ResourceMutationPlanningErrorKind::Integrity));
    }
    let mut subject_count = 0_usize;
    for (target, impact) in plan.targets.iter().zip(&plan.affected_resources) {
        impact
            .validate()
            .map_err(|_| planning_error(ResourceMutationPlanningErrorKind::Integrity))?;
        if impact.owner_id != plan.owner_id || impact.resource_id != target.resource_id {
            return Err(planning_error(
                ResourceMutationPlanningErrorKind::InventoryMismatch,
            ));
        }
        if impact.observed_resource_revision != target.expected_resource_revision {
            return Err(planning_error(
                ResourceMutationPlanningErrorKind::RevisionConflict,
            ));
        }
        if impact.observed_source_fence_sha256 != target.expected_source_fence_sha256 {
            return Err(planning_error(
                ResourceMutationPlanningErrorKind::SourceFenceConflict,
            ));
        }
        subject_count = subject_count.saturating_add(impact.subjects.len());
    }
    if subject_count > RESOURCE_MUTATION_MAX_SUBJECTS
        || plan.blockers != selected_blockers(&plan.affected_resources, plan.operation.kind())
    {
        return Err(planning_error(ResourceMutationPlanningErrorKind::Integrity));
    }
    validate_identity_operation(&plan.operation, &plan.affected_resources)?;

    let expected_actions = build_owner_actions(
        &plan.affected_resources,
        &plan.operation,
        plan.expected_catalog_revision,
        &plan.targets,
    )?;
    if plan.steps.len() != expected_actions.len()
        || plan.steps.len() > RESOURCE_MUTATION_MAX_STEPS
        || plan.steps.iter().zip(expected_actions).enumerate().any(
            |(index, (step, expected_action))| {
                step.sequence != u32::try_from(index + 1).unwrap_or(u32::MAX)
                    || step.action != expected_action
            },
        )
    {
        return Err(planning_error(ResourceMutationPlanningErrorKind::Integrity));
    }
    Ok(())
}

fn selected_blockers(
    impacts: &[ResourceMutationResourceImpact],
    operation: ResourceMutationOperationKind,
) -> Vec<ResourceMutationLocalBlocker> {
    let mut blockers = impacts
        .iter()
        .flat_map(|impact| impact.local_blockers.iter())
        .filter(|blocker| blocker.operation == operation)
        .cloned()
        .collect::<Vec<_>>();
    blockers.sort();
    blockers.dedup();
    blockers
}

fn validate_identity_operation(
    operation: &yichen_contracts::ResourceMutationOperation,
    impacts: &[ResourceMutationResourceImpact],
) -> Result<(), ResourceMutationPlanningError> {
    match operation {
        yichen_contracts::ResourceMutationOperation::Split { outputs } => {
            let source = impacts.first().ok_or_else(|| {
                planning_error(ResourceMutationPlanningErrorKind::InventoryMismatch)
            })?;
            let available = source
                .identity
                .items
                .iter()
                .map(|item| item.item_id.as_str())
                .collect::<std::collections::BTreeSet<_>>();
            let selected = outputs
                .iter()
                .flat_map(|output| output.item_ids.iter().map(String::as_str))
                .collect::<std::collections::BTreeSet<_>>();
            if selected.is_empty()
                || selected.len() >= available.len()
                || !selected.is_subset(&available)
            {
                return Err(planning_error(
                    ResourceMutationPlanningErrorKind::InventoryMismatch,
                ));
            }
        }
        yichen_contracts::ResourceMutationOperation::Merge {
            destination_resource_id,
            source_placements,
        } => {
            let impact_ids = impacts
                .iter()
                .map(|impact| impact.identity.resource_id)
                .collect::<Vec<_>>();
            if !impact_ids.contains(destination_resource_id)
                || source_placements.iter().any(|placement| {
                    !impact_ids.contains(&placement.source_resource_id)
                        || placement.source_resource_id == *destination_resource_id
                })
            {
                return Err(planning_error(
                    ResourceMutationPlanningErrorKind::InventoryMismatch,
                ));
            }
        }
        yichen_contracts::ResourceMutationOperation::RemoveMissing
        | yichen_contracts::ResourceMutationOperation::Delete
        | yichen_contracts::ResourceMutationOperation::Reindex => {}
    }
    Ok(())
}

fn build_owner_actions(
    impacts: &[ResourceMutationResourceImpact],
    operation: &yichen_contracts::ResourceMutationOperation,
    expected_catalog_revision: u64,
    targets: &[yichen_contracts::ResourceMutationTarget],
) -> Result<Vec<ResourceMutationOwnerAction>, ResourceMutationPlanningError> {
    let mut actions = Vec::new();
    for impact in impacts {
        for subject in &impact.subjects {
            match subject {
                ResourceMutationAffectedSubject::Stage1Run {
                    run_id,
                    batch_id,
                    generation,
                    expected_revision,
                    expected_control_revision,
                    source_fence_sha256,
                } => actions.push(ResourceMutationOwnerAction::Stage1(
                    ResourceMutationStage1OwnerAction::CancelRun {
                        resource_id: impact.resource_id,
                        run_id: run_id.clone(),
                        batch_id: batch_id.clone(),
                        generation: *generation,
                        expected_revision: *expected_revision,
                        expected_control_revision: *expected_control_revision,
                        source_fence_sha256: source_fence_sha256.clone(),
                    },
                )),
                // Legacy Stage 1 review rows have no stale transition. They
                // remain visible in affected_resources and become stale through
                // the final catalog source/revision CAS.
                ResourceMutationAffectedSubject::Stage1Review { .. } => {}
                ResourceMutationAffectedSubject::Stage2Session {
                    session_id,
                    item_id,
                    expected_revision,
                    source_fence_sha256,
                } => actions.push(ResourceMutationOwnerAction::Stage2(
                    ResourceMutationStage2OwnerAction::CancelSession {
                        resource_id: impact.resource_id,
                        session_id: *session_id,
                        item_id: item_id.clone(),
                        expected_revision: *expected_revision,
                        source_fence_sha256: source_fence_sha256.clone(),
                    },
                )),
                ResourceMutationAffectedSubject::Stage2Review {
                    review_id,
                    session_id,
                    item_id,
                    expected_revision,
                    source_fence_sha256,
                } => actions.push(ResourceMutationOwnerAction::Stage2(
                    ResourceMutationStage2OwnerAction::MarkReviewStale {
                        resource_id: impact.resource_id,
                        review_id: review_id.clone(),
                        session_id: *session_id,
                        item_id: item_id.clone(),
                        expected_revision: *expected_revision,
                        source_fence_sha256: source_fence_sha256.clone(),
                        reason_code: RESOURCE_MUTATION_SOURCE_CHANGED_REASON.to_owned(),
                    },
                )),
                // Publication invalidation is owned by the same Stage 2 review
                // transition and is still retained in affected_resources.
                ResourceMutationAffectedSubject::Stage2Publication { .. } => {}
                ResourceMutationAffectedSubject::Stage3Session {
                    session_id,
                    expected_revision,
                    source_fence_sha256,
                } => actions.push(ResourceMutationOwnerAction::Stage3(
                    ResourceMutationStage3OwnerAction::CancelSession {
                        resource_id: impact.resource_id,
                        session_id: session_id.clone(),
                        expected_revision: *expected_revision,
                        source_fence_sha256: source_fence_sha256.clone(),
                    },
                )),
                ResourceMutationAffectedSubject::Stage3Review {
                    review_id,
                    session_id,
                    expected_revision,
                    source_fence_sha256,
                } => actions.push(ResourceMutationOwnerAction::Stage3(
                    ResourceMutationStage3OwnerAction::MarkReviewStale {
                        resource_id: impact.resource_id,
                        review_id: review_id.clone(),
                        session_id: session_id.clone(),
                        expected_revision: *expected_revision,
                        source_fence_sha256: source_fence_sha256.clone(),
                        reason_code: RESOURCE_MUTATION_SOURCE_CHANGED_REASON.to_owned(),
                    },
                )),
                ResourceMutationAffectedSubject::Stage3ActiveCorpus {
                    corpus_id,
                    corpus_version,
                    session_id,
                    source_fence_sha256,
                } => actions.push(ResourceMutationOwnerAction::Stage3(
                    ResourceMutationStage3OwnerAction::RetireActiveCorpus {
                        resource_id: impact.resource_id,
                        corpus_id: corpus_id.clone(),
                        corpus_version: *corpus_version,
                        session_id: session_id.clone(),
                        source_fence_sha256: source_fence_sha256.clone(),
                    },
                )),
            }
        }
    }
    actions.push(ResourceMutationOwnerAction::Catalog(
        ResourceMutationCatalogOwnerAction {
            operation: operation.clone(),
            expected_catalog_revision,
            targets: targets.to_vec(),
        },
    ));
    if actions.len() > RESOURCE_MUTATION_MAX_STEPS {
        return Err(planning_error(ResourceMutationPlanningErrorKind::Integrity));
    }
    Ok(actions)
}

/// The desktop/storage adapter implements these methods by delegating to the
/// existing stage-owned CAS operations. The coordinator never writes another
/// stage's tables directly.
pub trait ResourceMutationOwnerPort {
    type Error;

    fn apply_stage1_cas(
        &mut self,
        action: &ResourceMutationStage1OwnerAction,
    ) -> Result<ResourceMutationOwnerReceipt, Self::Error>;

    fn apply_stage2_cas(
        &mut self,
        action: &ResourceMutationStage2OwnerAction,
    ) -> Result<ResourceMutationOwnerReceipt, Self::Error>;

    fn apply_stage3_cas(
        &mut self,
        action: &ResourceMutationStage3OwnerAction,
    ) -> Result<ResourceMutationOwnerReceipt, Self::Error>;

    fn commit_catalog_cas(
        &mut self,
        action: &ResourceMutationCatalogOwnerAction,
    ) -> Result<ResourceMutationOwnerReceipt, Self::Error>;
}

/// Accepts the one restart shape that can exist after every stage-owner CAS
/// has landed but before the Split/Merge filesystem recovery marker is
/// durable. Catalog identity remains frozen exactly; subjects may only be the
/// original rows or the terminal/advanced form of an action in this plan.
/// The owner ports still perform the authoritative state and revision CAS when
/// the plan is replayed.
pub fn resource_identity_mutation_replay_inventories_compatible(
    plan: &ResourceMutationPlan,
    observed: &[ResourceMutationResourceInventory],
) -> bool {
    if !matches!(
        &plan.operation,
        yichen_contracts::ResourceMutationOperation::Split { .. }
            | yichen_contracts::ResourceMutationOperation::Merge { .. }
    ) || !plan.blockers.is_empty()
        || validate_resource_mutation_plan(plan).is_err()
        || observed.len() != plan.affected_resources.len()
        || observed
            .iter()
            .any(|inventory| inventory.validate().is_err())
        || observed
            .iter()
            .map(|inventory| inventory.resource_id)
            .collect::<BTreeSet<_>>()
            .len()
            != observed.len()
    {
        return false;
    }

    plan.affected_resources.iter().all(|planned| {
        let Some(current) = observed
            .iter()
            .find(|inventory| inventory.resource_id == planned.resource_id)
        else {
            return false;
        };
        if current.owner_id != planned.owner_id
            || current.observed_resource_revision != planned.observed_resource_revision
            || current.observed_source_fence_sha256 != planned.observed_source_fence_sha256
            || current.identity != planned.identity
            || current.local_blockers != planned.local_blockers
        {
            return false;
        }

        current.subjects.iter().all(|subject| {
            planned
                .subjects
                .iter()
                .any(|candidate| replay_subject_matches(candidate, subject))
        }) && planned.subjects.iter().all(|subject| {
            current
                .subjects
                .iter()
                .any(|candidate| replay_subject_matches(subject, candidate))
                || replay_subject_may_be_absent(subject)
        })
    })
}

fn replay_subject_matches(
    planned: &ResourceMutationAffectedSubject,
    observed: &ResourceMutationAffectedSubject,
) -> bool {
    if planned == observed {
        return true;
    }
    match (planned, observed) {
        (
            ResourceMutationAffectedSubject::Stage1Run {
                run_id: planned_run,
                batch_id: planned_batch,
                generation: planned_generation,
                expected_revision: planned_revision,
                expected_control_revision: planned_control_revision,
                source_fence_sha256: planned_fence,
            },
            ResourceMutationAffectedSubject::Stage1Run {
                run_id: observed_run,
                batch_id: observed_batch,
                generation: observed_generation,
                expected_revision: observed_revision,
                expected_control_revision: observed_control_revision,
                source_fence_sha256: observed_fence,
            },
        ) => {
            observed_run == planned_run
                && observed_batch == planned_batch
                && observed_generation == planned_generation
                && observed_revision == planned_revision
                && observed_control_revision >= planned_control_revision
                && observed_fence == planned_fence
        }
        (
            ResourceMutationAffectedSubject::Stage2Session {
                session_id: planned_session,
                item_id: planned_item,
                expected_revision: planned_revision,
                source_fence_sha256: planned_fence,
            },
            ResourceMutationAffectedSubject::Stage2Session {
                session_id: observed_session,
                item_id: observed_item,
                expected_revision: observed_revision,
                source_fence_sha256: observed_fence,
            },
        ) => {
            observed_session == planned_session
                && observed_item == planned_item
                && observed_revision >= planned_revision
                && observed_fence == planned_fence
        }
        (
            ResourceMutationAffectedSubject::Stage2Review {
                review_id: planned_review,
                session_id: planned_session,
                item_id: planned_item,
                expected_revision: planned_revision,
                source_fence_sha256: planned_fence,
            },
            ResourceMutationAffectedSubject::Stage2Review {
                review_id: observed_review,
                session_id: observed_session,
                item_id: observed_item,
                expected_revision: observed_revision,
                source_fence_sha256: observed_fence,
            },
        ) => {
            observed_review == planned_review
                && observed_session == planned_session
                && observed_item == planned_item
                && observed_revision >= planned_revision
                && observed_fence == planned_fence
        }
        (
            ResourceMutationAffectedSubject::Stage3Session {
                session_id: planned_session,
                expected_revision: planned_revision,
                source_fence_sha256: planned_fence,
            },
            ResourceMutationAffectedSubject::Stage3Session {
                session_id: observed_session,
                expected_revision: observed_revision,
                source_fence_sha256: observed_fence,
            },
        ) => {
            observed_session == planned_session
                && observed_revision >= planned_revision
                && observed_fence == planned_fence
        }
        (
            ResourceMutationAffectedSubject::Stage3Review {
                review_id: planned_review,
                session_id: planned_session,
                expected_revision: planned_revision,
                source_fence_sha256: planned_fence,
            },
            ResourceMutationAffectedSubject::Stage3Review {
                review_id: observed_review,
                session_id: observed_session,
                expected_revision: observed_revision,
                source_fence_sha256: observed_fence,
            },
        ) => {
            observed_review == planned_review
                && observed_session == planned_session
                && observed_revision >= planned_revision
                && observed_fence == planned_fence
        }
        _ => false,
    }
}

fn replay_subject_may_be_absent(subject: &ResourceMutationAffectedSubject) -> bool {
    !matches!(
        subject,
        ResourceMutationAffectedSubject::Stage1Review { .. }
    )
}

#[derive(Debug)]
pub enum ResourceMutationExecutionError<E> {
    InvalidPlan(ResourceMutationPlanningError),
    Blocked(Vec<ResourceMutationLocalBlocker>),
    InvalidReceipt {
        sequence: u32,
        completed: Vec<ResourceMutationStepReceipt>,
    },
    Owner {
        sequence: u32,
        completed: Vec<ResourceMutationStepReceipt>,
        source: E,
    },
}

pub fn execute_resource_mutation_plan<P: ResourceMutationOwnerPort>(
    plan: &ResourceMutationPlan,
    port: &mut P,
) -> Result<ResourceMutationExecutionResult, ResourceMutationExecutionError<P::Error>> {
    validate_resource_mutation_plan(plan).map_err(ResourceMutationExecutionError::InvalidPlan)?;
    if !plan.blockers.is_empty() {
        return Err(ResourceMutationExecutionError::Blocked(
            plan.blockers.clone(),
        ));
    }

    let mut receipts = Vec::with_capacity(plan.steps.len());
    for step in &plan.steps {
        let receipt = match &step.action {
            ResourceMutationOwnerAction::Stage1(action) => port.apply_stage1_cas(action),
            ResourceMutationOwnerAction::Stage2(action) => port.apply_stage2_cas(action),
            ResourceMutationOwnerAction::Stage3(action) => port.apply_stage3_cas(action),
            ResourceMutationOwnerAction::Catalog(action) => port.commit_catalog_cas(action),
        }
        .map_err(|source| ResourceMutationExecutionError::Owner {
            sequence: step.sequence,
            completed: receipts.clone(),
            source,
        })?;
        if receipt.applied_at_unix_ms == 0 || receipt.resulting_revision == Some(0) {
            return Err(ResourceMutationExecutionError::InvalidReceipt {
                sequence: step.sequence,
                completed: receipts,
            });
        }
        receipts.push(ResourceMutationStepReceipt {
            sequence: step.sequence,
            receipt,
        });
    }
    Ok(ResourceMutationExecutionResult {
        plan_id: plan.plan_id.clone(),
        plan_revision: plan.plan_revision,
        plan_sha256: plan.plan_sha256.clone(),
        receipts,
    })
}

/// Applies every stage-owned action in a validated plan while leaving the
/// final catalog CAS to a caller that must first complete another durable
/// boundary, such as an invalid-credential filesystem transaction.
pub fn execute_resource_mutation_pre_catalog<P: ResourceMutationOwnerPort>(
    plan: &ResourceMutationPlan,
    port: &mut P,
) -> Result<Vec<ResourceMutationStepReceipt>, ResourceMutationExecutionError<P::Error>> {
    validate_resource_mutation_plan(plan).map_err(ResourceMutationExecutionError::InvalidPlan)?;
    if !plan.blockers.is_empty() {
        return Err(ResourceMutationExecutionError::Blocked(
            plan.blockers.clone(),
        ));
    }
    let Some(catalog_step) = plan.steps.last() else {
        return Err(ResourceMutationExecutionError::InvalidPlan(planning_error(
            ResourceMutationPlanningErrorKind::Integrity,
        )));
    };
    if !matches!(catalog_step.action, ResourceMutationOwnerAction::Catalog(_))
        || plan.steps[..plan.steps.len() - 1]
            .iter()
            .any(|step| matches!(step.action, ResourceMutationOwnerAction::Catalog(_)))
    {
        return Err(ResourceMutationExecutionError::InvalidPlan(planning_error(
            ResourceMutationPlanningErrorKind::Integrity,
        )));
    }

    let mut receipts = Vec::with_capacity(plan.steps.len().saturating_sub(1));
    for step in &plan.steps[..plan.steps.len() - 1] {
        let receipt = match &step.action {
            ResourceMutationOwnerAction::Stage1(action) => port.apply_stage1_cas(action),
            ResourceMutationOwnerAction::Stage2(action) => port.apply_stage2_cas(action),
            ResourceMutationOwnerAction::Stage3(action) => port.apply_stage3_cas(action),
            ResourceMutationOwnerAction::Catalog(_) => unreachable!("validated above"),
        }
        .map_err(|source| ResourceMutationExecutionError::Owner {
            sequence: step.sequence,
            completed: receipts.clone(),
            source,
        })?;
        if receipt.applied_at_unix_ms == 0 || receipt.resulting_revision == Some(0) {
            return Err(ResourceMutationExecutionError::InvalidReceipt {
                sequence: step.sequence,
                completed: receipts,
            });
        }
        receipts.push(ResourceMutationStepReceipt {
            sequence: step.sequence,
            receipt,
        });
    }
    Ok(receipts)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceIdentityMutationFileErrorKind {
    InvalidPlan,
    SourceChanged,
    Conflict,
    Io,
    Integrity,
}

#[derive(Debug)]
pub struct ResourceIdentityMutationFileError {
    kind: ResourceIdentityMutationFileErrorKind,
}

impl ResourceIdentityMutationFileError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIdentityMutationFileErrorKind {
        self.kind
    }
}

#[derive(Debug)]
pub struct ResourceIdentityMutationFileOutcome {
    /// Replacement rows for the selected catalog targets plus any newly split
    /// identities. The desktop owner merges these with untouched catalog rows
    /// and performs the generation CAS.
    pub replacement_resources: Vec<ResourceManagerResourceInfo>,
    marker_path: PathBuf,
    merge_backup_paths: Vec<PathBuf>,
}

#[derive(Serialize)]
struct ResourceIdentityMutationMarker<'a> {
    schema_id: &'static str,
    schema_version: u32,
    plan_id: &'a str,
    plan_revision: u64,
    plan_sha256: &'a str,
    operation: &'a yichen_contracts::ResourceMutationOperation,
}

/// Returns the deterministic owner-local recovery marker path for identity
/// Split/Merge. Marker existence means all stage-owner CAS steps completed and
/// the final filesystem/catalog owner may be replayed without rerunning them.
pub fn resource_identity_mutation_marker_path(
    plan: &ResourceMutationPlan,
) -> Result<PathBuf, ResourceIdentityMutationFileError> {
    validate_resource_mutation_plan(plan)
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan))?;
    let anchor_resource_id = match &plan.operation {
        yichen_contracts::ResourceMutationOperation::Split { .. } => {
            plan.targets.first().map(|target| target.resource_id)
        }
        yichen_contracts::ResourceMutationOperation::Merge {
            destination_resource_id,
            ..
        } => Some(*destination_resource_id),
        _ => None,
    }
    .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan))?;
    let anchor = plan
        .affected_resources
        .iter()
        .find(|impact| impact.resource_id == anchor_resource_id)
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan))?;
    let folder = Path::new(&anchor.identity.absolute_folder_path);
    if !folder.is_absolute() {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::InvalidPlan,
        ));
    }
    let parent = folder
        .parent()
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan))?;
    let short_digest = plan
        .plan_sha256
        .get(..24)
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan))?;
    Ok(parent.join(format!(".yichen-resource-mutation-{short_digest}.json")))
}

pub fn resource_identity_mutation_marker_matches(
    plan: &ResourceMutationPlan,
) -> Result<bool, ResourceIdentityMutationFileError> {
    let path = resource_identity_mutation_marker_path(plan)?;
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(_) => {
            return Err(identity_file_error(
                ResourceIdentityMutationFileErrorKind::Io,
            ));
        }
    };
    if !metadata.is_file() || metadata_is_link_like(&metadata) || metadata.len() > 64 * 1024 {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::Integrity,
        ));
    }
    let observed = fs::read(path)
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
    Ok(observed == resource_identity_mutation_marker_bytes(plan)?)
}

/// Applies or resumes the filesystem half of a Split/Merge. It is intentionally
/// idempotent: every move accepts exactly one of source-present or
/// destination-present, and every generated credential is verified by its
/// frozen identity before reuse.
pub fn apply_resource_identity_mutation_files(
    plan: &ResourceMutationPlan,
    current_targets: &[ResourceManagerResourceInfo],
    now_unix_ms: u64,
) -> Result<ResourceIdentityMutationFileOutcome, ResourceIdentityMutationFileError> {
    validate_resource_mutation_plan(plan)
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan))?;
    if !plan.blockers.is_empty() || now_unix_ms == 0 {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::InvalidPlan,
        ));
    }
    let current = current_targets
        .iter()
        .map(|resource| (resource.resource_id, resource))
        .collect::<BTreeMap<_, _>>();
    if current.len() != current_targets.len()
        || plan.targets.iter().any(|target| {
            current.get(&target.resource_id).is_none_or(|resource| {
                resource.record_revision != target.expected_resource_revision
            })
        })
    {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::SourceChanged,
        ));
    }
    let marker_path = resource_identity_mutation_marker_path(plan)?;
    let recovering = resource_identity_mutation_marker_matches(plan)?;
    if !recovering {
        preflight_identity_mutation_destinations(plan)?;
        write_resource_identity_mutation_marker(plan, &marker_path)?;
    }

    let (mut replacement_resources, merge_backup_paths) = match &plan.operation {
        yichen_contracts::ResourceMutationOperation::Split { outputs } => {
            apply_split_files(plan, &current, outputs, now_unix_ms)?
        }
        yichen_contracts::ResourceMutationOperation::Merge {
            destination_resource_id,
            source_placements,
        } => apply_merge_files(
            plan,
            &current,
            *destination_resource_id,
            source_placements,
            now_unix_ms,
        )?,
        _ => {
            return Err(identity_file_error(
                ResourceIdentityMutationFileErrorKind::InvalidPlan,
            ));
        }
    };
    replacement_resources.sort_by(|left, right| left.entry_id.cmp(&right.entry_id));
    Ok(ResourceIdentityMutationFileOutcome {
        replacement_resources,
        marker_path,
        merge_backup_paths,
    })
}

/// Cleanup occurs only after the catalog/identity transaction is durable.
/// Failure leaves non-`.ycr` recovery artifacts and is safe to retry.
pub fn cleanup_resource_identity_mutation_files(
    outcome: &ResourceIdentityMutationFileOutcome,
) -> Result<(), ResourceIdentityMutationFileError> {
    for backup in &outcome.merge_backup_paths {
        match fs::remove_file(backup) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(identity_file_error(
                    ResourceIdentityMutationFileErrorKind::Io,
                ));
            }
        }
    }
    match fs::remove_file(&outcome.marker_path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::Io,
        )),
    }
}

pub fn cleanup_resource_identity_mutation_recovery(
    plan: &ResourceMutationPlan,
) -> Result<(), ResourceIdentityMutationFileError> {
    let marker_path = resource_identity_mutation_marker_path(plan)?;
    let mut backups = Vec::new();
    if let yichen_contracts::ResourceMutationOperation::Merge {
        destination_resource_id,
        source_placements,
    } = &plan.operation
    {
        let destination = plan
            .affected_resources
            .iter()
            .find(|impact| impact.resource_id == *destination_resource_id)
            .ok_or_else(|| {
                identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan)
            })?;
        let destination_root = Path::new(&destination.identity.absolute_folder_path);
        for placement in source_placements {
            let source = plan
                .affected_resources
                .iter()
                .find(|impact| impact.resource_id == placement.source_resource_id)
                .ok_or_else(|| {
                    identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan)
                })?;
            backups.push(
                destination_root
                    .join(&placement.destination_child_name)
                    .join(merge_backup_file_name(
                        &source.identity.credential_file_name,
                        source.resource_id,
                    )),
            );
        }
    }
    cleanup_resource_identity_mutation_files(&ResourceIdentityMutationFileOutcome {
        replacement_resources: Vec::new(),
        marker_path,
        merge_backup_paths: backups,
    })
}

/// Detects the exact post-CAS catalog shape for recovery after a crash between
/// the database commit and marker cleanup.
pub fn resource_identity_mutation_catalog_applied(
    plan: &ResourceMutationPlan,
    catalog_generation: u64,
    resources: &[ResourceManagerResourceInfo],
) -> bool {
    if catalog_generation != plan.expected_catalog_revision.saturating_add(1) {
        return false;
    }
    match &plan.operation {
        yichen_contracts::ResourceMutationOperation::Split { outputs } => {
            let Some(source_target) = plan.targets.first() else {
                return false;
            };
            let source_advanced = resources.iter().any(|resource| {
                resource.resource_id == source_target.resource_id
                    && resource.record_revision
                        == source_target.expected_resource_revision.saturating_add(1)
            });
            source_advanced
                && outputs.iter().all(|output| {
                    resources.iter().any(|resource| {
                        resource.resource_id == output.new_resource_id
                            && resource.record_revision == 1
                            && resource.package_name == output.container_name
                            && resource.credential_file_name == output.credential_file_name
                    })
                })
        }
        yichen_contracts::ResourceMutationOperation::Merge {
            destination_resource_id,
            source_placements,
        } => {
            let Some(destination_target) = plan
                .targets
                .iter()
                .find(|target| target.resource_id == *destination_resource_id)
            else {
                return false;
            };
            resources.iter().any(|resource| {
                resource.resource_id == *destination_resource_id
                    && resource.record_revision
                        == destination_target
                            .expected_resource_revision
                            .saturating_add(1)
            }) && source_placements.iter().all(|placement| {
                resources
                    .iter()
                    .all(|resource| resource.resource_id != placement.source_resource_id)
            })
        }
        _ => false,
    }
}

fn apply_split_files(
    plan: &ResourceMutationPlan,
    current: &BTreeMap<u64, &ResourceManagerResourceInfo>,
    outputs: &[yichen_contracts::ResourceMutationSplitOutput],
    now_unix_ms: u64,
) -> Result<(Vec<ResourceManagerResourceInfo>, Vec<PathBuf>), ResourceIdentityMutationFileError> {
    let source_target = plan
        .targets
        .first()
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan))?;
    let source = *current
        .get(&source_target.resource_id)
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::SourceChanged))?;
    let impact = plan
        .affected_resources
        .iter()
        .find(|impact| impact.resource_id == source.resource_id)
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan))?;
    let source_root = verified_resource_root(&impact.identity)?;
    let source_credential = verified_credential_path(&impact.identity, &source_root)?;
    let _source_lock = CredentialFileLock::acquire(&source_credential)
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Conflict))?;
    let source_package = read_package(&source_credential)
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::SourceChanged))?;
    if source_package.credential.resource_id != source.resource_id
        || !matches!(
            source_package.credential.credential_revision,
            revision if revision == source.credential_revision
                || revision == source.credential_revision.saturating_add(1)
        )
    {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::SourceChanged,
        ));
    }
    drop(_source_lock);

    let parent = source_root
        .parent()
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan))?;
    let mut output_rows = Vec::with_capacity(outputs.len());
    for output in outputs {
        let output_root = parent.join(&output.container_name);
        if !output_root.exists() {
            fs::create_dir(&output_root)
                .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
        }
        ensure_plain_directory(&output_root)?;
        let refs = split_output_source_refs(impact, output)?;
        for relative_ref in refs {
            move_split_source_ref(&source_root, &output_root, &relative_ref)?;
        }

        let output_credential = output_root.join(&output.credential_file_name);
        let output_package = if output_credential.exists() {
            let package = read_package(&output_credential).map_err(|_| {
                identity_file_error(ResourceIdentityMutationFileErrorKind::Integrity)
            })?;
            if package.credential.resource_id != output.new_resource_id
                || package.credential.credential_revision != 1
                || package.credential.display_name != output.container_name
            {
                return Err(identity_file_error(
                    ResourceIdentityMutationFileErrorKind::Conflict,
                ));
            }
            package
        } else {
            let package = split_output_package(
                &source_package,
                output.new_resource_id,
                &output.container_name,
                now_unix_ms,
            )?;
            write_new_package(&output_credential, &package)
                .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
            package
        };
        output_rows.push(project_identity_mutation_resource(
            source,
            &output_root,
            &output_credential,
            &output_package,
            output.new_resource_id,
            1,
            now_unix_ms,
            false,
        )?);
    }

    let next_source_package = revised_root_package(
        &source_package,
        source.resource_id,
        source.credential_revision,
        &source.package_name,
        now_unix_ms,
    )?;
    if source_package.credential.credential_revision == source.credential_revision {
        let _lock = CredentialFileLock::acquire(&source_credential)
            .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Conflict))?;
        replace_package(&source_credential, &next_source_package)
            .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
    }
    let mut rows = vec![project_identity_mutation_resource(
        source,
        &source_root,
        &source_credential,
        &next_source_package,
        source.resource_id,
        source.record_revision.saturating_add(1),
        now_unix_ms,
        true,
    )?];
    rows.extend(output_rows);
    Ok((rows, Vec::new()))
}

fn apply_merge_files(
    plan: &ResourceMutationPlan,
    current: &BTreeMap<u64, &ResourceManagerResourceInfo>,
    destination_resource_id: u64,
    placements: &[yichen_contracts::ResourceMutationMergePlacement],
    now_unix_ms: u64,
) -> Result<(Vec<ResourceManagerResourceInfo>, Vec<PathBuf>), ResourceIdentityMutationFileError> {
    let destination = *current
        .get(&destination_resource_id)
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::SourceChanged))?;
    let destination_impact = plan
        .affected_resources
        .iter()
        .find(|impact| impact.resource_id == destination_resource_id)
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan))?;
    let destination_root = verified_resource_root(&destination_impact.identity)?;
    let destination_credential =
        verified_credential_path(&destination_impact.identity, &destination_root)?;
    let destination_package = read_package(&destination_credential)
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::SourceChanged))?;
    if destination_package.credential.resource_id != destination_resource_id
        || !matches!(
            destination_package.credential.credential_revision,
            revision if revision == destination.credential_revision
                || revision == destination.credential_revision.saturating_add(1)
        )
    {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::SourceChanged,
        ));
    }

    let mut backup_paths = Vec::with_capacity(placements.len());
    for placement in placements {
        let source = *current.get(&placement.source_resource_id).ok_or_else(|| {
            identity_file_error(ResourceIdentityMutationFileErrorKind::SourceChanged)
        })?;
        let source_impact = plan
            .affected_resources
            .iter()
            .find(|impact| impact.resource_id == placement.source_resource_id)
            .ok_or_else(|| {
                identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan)
            })?;
        let source_root = PathBuf::from(&source_impact.identity.absolute_folder_path);
        let moved_root = destination_root.join(&placement.destination_child_name);
        let backup_name = merge_backup_file_name(
            &source_impact.identity.credential_file_name,
            source.resource_id,
        );
        if source_root.exists() {
            ensure_plain_directory(&source_root)?;
            if moved_root.exists() {
                return Err(identity_file_error(
                    ResourceIdentityMutationFileErrorKind::Conflict,
                ));
            }
            let source_credential =
                verified_credential_path(&source_impact.identity, &source_root)?;
            let backup = source_root.join(&backup_name);
            if source_credential.exists() {
                if backup.exists() {
                    return Err(identity_file_error(
                        ResourceIdentityMutationFileErrorKind::Conflict,
                    ));
                }
                let package = read_package(&source_credential).map_err(|_| {
                    identity_file_error(ResourceIdentityMutationFileErrorKind::SourceChanged)
                })?;
                if package.credential.resource_id != source.resource_id
                    || package.credential.credential_revision != source.credential_revision
                {
                    return Err(identity_file_error(
                        ResourceIdentityMutationFileErrorKind::SourceChanged,
                    ));
                }
                fs::rename(&source_credential, &backup)
                    .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
            } else if !backup.exists() {
                return Err(identity_file_error(
                    ResourceIdentityMutationFileErrorKind::SourceChanged,
                ));
            }
            fs::rename(&source_root, &moved_root)
                .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
        } else if !moved_root.exists() {
            return Err(identity_file_error(
                ResourceIdentityMutationFileErrorKind::SourceChanged,
            ));
        }
        ensure_plain_directory(&moved_root)?;
        let moved_backup = moved_root.join(&backup_name);
        if !moved_backup.is_file() {
            return Err(identity_file_error(
                ResourceIdentityMutationFileErrorKind::Integrity,
            ));
        }
        backup_paths.push(moved_backup);
    }

    let next_destination_package = revised_root_package(
        &destination_package,
        destination.resource_id,
        destination.credential_revision,
        &destination.package_name,
        now_unix_ms,
    )?;
    if destination_package.credential.credential_revision == destination.credential_revision {
        let _lock = CredentialFileLock::acquire(&destination_credential)
            .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Conflict))?;
        replace_package(&destination_credential, &next_destination_package)
            .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
    }
    let row = project_identity_mutation_resource(
        destination,
        &destination_root,
        &destination_credential,
        &next_destination_package,
        destination.resource_id,
        destination.record_revision.saturating_add(1),
        now_unix_ms,
        true,
    )?;
    Ok((vec![row], backup_paths))
}

fn preflight_identity_mutation_destinations(
    plan: &ResourceMutationPlan,
) -> Result<(), ResourceIdentityMutationFileError> {
    match &plan.operation {
        yichen_contracts::ResourceMutationOperation::Split { outputs } => {
            let source = plan.affected_resources.first().ok_or_else(|| {
                identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan)
            })?;
            let source_root = verified_resource_root(&source.identity)?;
            let parent = source_root.parent().ok_or_else(|| {
                identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan)
            })?;
            if outputs
                .iter()
                .any(|output| parent.join(&output.container_name).exists())
            {
                return Err(identity_file_error(
                    ResourceIdentityMutationFileErrorKind::Conflict,
                ));
            }
            let mut refs = Vec::new();
            for output in outputs {
                for relative_ref in split_output_source_refs(source, output)? {
                    let source_path = source_root.join(&relative_ref);
                    let metadata = fs::symlink_metadata(source_path).map_err(|_| {
                        identity_file_error(ResourceIdentityMutationFileErrorKind::SourceChanged)
                    })?;
                    if metadata_is_link_like(&metadata)
                        || !(metadata.is_file() || metadata.is_dir())
                    {
                        return Err(identity_file_error(
                            ResourceIdentityMutationFileErrorKind::Conflict,
                        ));
                    }
                    refs.push(output_path_key(&relative_ref));
                }
            }
            refs.sort();
            if refs.windows(2).any(|pair| {
                pair[0] == pair[1]
                    || pair[1]
                        .strip_prefix(&pair[0])
                        .is_some_and(|suffix| suffix.starts_with('/'))
            }) {
                return Err(identity_file_error(
                    ResourceIdentityMutationFileErrorKind::InvalidPlan,
                ));
            }
        }
        yichen_contracts::ResourceMutationOperation::Merge {
            destination_resource_id,
            source_placements,
        } => {
            let destination = plan
                .affected_resources
                .iter()
                .find(|impact| impact.resource_id == *destination_resource_id)
                .ok_or_else(|| {
                    identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan)
                })?;
            let destination_root = verified_resource_root(&destination.identity)?;
            if source_placements.iter().any(|placement| {
                destination_root
                    .join(&placement.destination_child_name)
                    .exists()
            }) {
                return Err(identity_file_error(
                    ResourceIdentityMutationFileErrorKind::Conflict,
                ));
            }
        }
        _ => {
            return Err(identity_file_error(
                ResourceIdentityMutationFileErrorKind::InvalidPlan,
            ));
        }
    }
    Ok(())
}

fn split_output_source_refs(
    impact: &ResourceMutationResourceImpact,
    output: &yichen_contracts::ResourceMutationSplitOutput,
) -> Result<BTreeSet<String>, ResourceIdentityMutationFileError> {
    let items = impact
        .identity
        .items
        .iter()
        .map(|item| (item.item_id.as_str(), item))
        .collect::<BTreeMap<_, _>>();
    let source_credential = output_path_key(&impact.identity.credential_file_name);
    let output_credential = output_path_key(&output.credential_file_name);
    let mut refs = BTreeSet::new();
    for item_id in &output.item_ids {
        let item = items.get(item_id.as_str()).ok_or_else(|| {
            identity_file_error(ResourceIdentityMutationFileErrorKind::InvalidPlan)
        })?;
        if !matches!(
            item.boundary_kind,
            Some(ResourceBoundaryKind::SingleFile | ResourceBoundaryKind::Directory)
        ) {
            return Err(identity_file_error(
                ResourceIdentityMutationFileErrorKind::InvalidPlan,
            ));
        }
        let mut item_has_ref = false;
        for source_ref in &item.source_refs {
            if matches!(
                source_ref.role.as_str(),
                "resource_boundary" | "candidate_source"
            ) {
                let key = output_path_key(&source_ref.relative_ref);
                if !portable_identity_ref(&source_ref.relative_ref)
                    || key == source_credential
                    || key == output_credential
                {
                    return Err(identity_file_error(
                        ResourceIdentityMutationFileErrorKind::InvalidPlan,
                    ));
                }
                refs.insert(source_ref.relative_ref.clone());
                item_has_ref = true;
            }
        }
        if !item_has_ref {
            return Err(identity_file_error(
                ResourceIdentityMutationFileErrorKind::InvalidPlan,
            ));
        }
    }
    if refs.is_empty() {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::InvalidPlan,
        ));
    }
    Ok(refs)
}

fn write_resource_identity_mutation_marker(
    plan: &ResourceMutationPlan,
    path: &Path,
) -> Result<(), ResourceIdentityMutationFileError> {
    let bytes = resource_identity_mutation_marker_bytes(plan)?;
    let temporary = path.with_extension("json.temporary");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Conflict))?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
    drop(file);
    if fs::rename(&temporary, path).is_err() {
        let _ = fs::remove_file(&temporary);
        if !resource_identity_mutation_marker_matches(plan)? {
            return Err(identity_file_error(
                ResourceIdentityMutationFileErrorKind::Conflict,
            ));
        }
    }
    Ok(())
}

fn resource_identity_mutation_marker_bytes(
    plan: &ResourceMutationPlan,
) -> Result<Vec<u8>, ResourceIdentityMutationFileError> {
    serde_json::to_vec(&ResourceIdentityMutationMarker {
        schema_id: "yichen.resource.identity_mutation_marker",
        schema_version: 1,
        plan_id: &plan.plan_id,
        plan_revision: plan.plan_revision,
        plan_sha256: &plan.plan_sha256,
        operation: &plan.operation,
    })
    .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Integrity))
}

fn verified_resource_root(
    identity: &yichen_contracts::ResourceMutationIdentityInventory,
) -> Result<PathBuf, ResourceIdentityMutationFileError> {
    let root = PathBuf::from(&identity.absolute_folder_path);
    if !root.is_absolute() {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::InvalidPlan,
        ));
    }
    ensure_plain_directory(&root)?;
    root.canonicalize()
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::SourceChanged))
}

fn verified_credential_path(
    identity: &yichen_contracts::ResourceMutationIdentityInventory,
    root: &Path,
) -> Result<PathBuf, ResourceIdentityMutationFileError> {
    let credential = PathBuf::from(&identity.credential_absolute_path);
    if credential
        .parent()
        .is_none_or(|parent| normalized_identity_path(parent) != normalized_identity_path(root))
        || credential.file_name().and_then(|name| name.to_str())
            != Some(identity.credential_file_name.as_str())
    {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::InvalidPlan,
        ));
    }
    let metadata = fs::symlink_metadata(&credential)
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::SourceChanged))?;
    if !metadata.is_file() || metadata_is_link_like(&metadata) {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::SourceChanged,
        ));
    }
    Ok(credential)
}

fn ensure_plain_directory(path: &Path) -> Result<(), ResourceIdentityMutationFileError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::SourceChanged))?;
    if !metadata.is_dir() || metadata_is_link_like(&metadata) {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::Conflict,
        ));
    }
    Ok(())
}

fn move_split_source_ref(
    source_root: &Path,
    output_root: &Path,
    relative_ref: &str,
) -> Result<(), ResourceIdentityMutationFileError> {
    if !portable_identity_ref(relative_ref) {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::InvalidPlan,
        ));
    }
    let source = source_root.join(relative_ref);
    let destination = output_root.join(relative_ref);
    match (source.exists(), destination.exists()) {
        (true, false) => {
            let metadata = fs::symlink_metadata(&source).map_err(|_| {
                identity_file_error(ResourceIdentityMutationFileErrorKind::SourceChanged)
            })?;
            if metadata_is_link_like(&metadata) || !(metadata.is_file() || metadata.is_dir()) {
                return Err(identity_file_error(
                    ResourceIdentityMutationFileErrorKind::Conflict,
                ));
            }
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)
                    .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
            }
            fs::rename(source, destination)
                .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))
        }
        (false, true) => {
            let metadata = fs::symlink_metadata(destination).map_err(|_| {
                identity_file_error(ResourceIdentityMutationFileErrorKind::SourceChanged)
            })?;
            if metadata_is_link_like(&metadata) || !(metadata.is_file() || metadata.is_dir()) {
                return Err(identity_file_error(
                    ResourceIdentityMutationFileErrorKind::Conflict,
                ));
            }
            Ok(())
        }
        _ => Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::Conflict,
        )),
    }
}

fn split_output_package(
    source: &ResourceCredentialPackage,
    resource_id: u64,
    display_name: &str,
    now_unix_ms: u64,
) -> Result<ResourceCredentialPackage, ResourceIdentityMutationFileError> {
    let mut package = source.clone();
    package.credential.resource_id = resource_id;
    package.credential.credential_revision = 1;
    package.credential.created_at_unix_ms = now_unix_ms;
    package.credential.updated_at_unix_ms = now_unix_ms;
    package.credential.display_name = display_name.to_owned();
    reset_package_to_unindexed_root(&mut package, resource_id, 1)?;
    Ok(package)
}

fn revised_root_package(
    source: &ResourceCredentialPackage,
    resource_id: u64,
    expected_revision: u64,
    display_name: &str,
    now_unix_ms: u64,
) -> Result<ResourceCredentialPackage, ResourceIdentityMutationFileError> {
    if source.credential.resource_id != resource_id {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::SourceChanged,
        ));
    }
    if source.credential.credential_revision == expected_revision.saturating_add(1)
        && source.credential.boundary_kind == ResourceBoundaryKind::Directory
        && source.credential.primary_entry == "."
        && !source
            .credential
            .extensions
            .contains_key(TEMPORARY_INDEX_EXTENSION_NAMESPACE)
    {
        return Ok(source.clone());
    }
    if source.credential.credential_revision != expected_revision {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::SourceChanged,
        ));
    }
    let mut package = source.clone();
    package.credential.credential_revision = expected_revision
        .checked_add(1)
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::Integrity))?;
    package.credential.updated_at_unix_ms = now_unix_ms;
    package.credential.display_name = display_name.to_owned();
    reset_package_to_unindexed_root(
        &mut package,
        resource_id,
        expected_revision.saturating_add(1),
    )?;
    Ok(package)
}

fn reset_package_to_unindexed_root(
    package: &mut ResourceCredentialPackage,
    resource_id: u64,
    credential_revision: u64,
) -> Result<(), ResourceIdentityMutationFileError> {
    package.credential.boundary_kind = ResourceBoundaryKind::Directory;
    package.credential.primary_entry = ".".to_owned();
    let removed = package
        .credential
        .extensions
        .keys()
        .filter(|namespace| {
            namespace.as_str() == TEMPORARY_INDEX_EXTENSION_NAMESPACE
                || namespace.starts_with(RESOURCE_INDEX_ARTIFACT_EXTENSION_NAMESPACE_PREFIX)
        })
        .cloned()
        .collect::<Vec<_>>();
    for namespace in removed {
        package.credential.extensions.remove(&namespace);
        package.extension_metadata.remove(&namespace);
    }
    package.manifest.resource_id = resource_id;
    package.manifest.credential_revision = credential_revision;
    package.manifest.container_relative_root = ".".to_owned();
    package.manifest.primary_entry = ".".to_owned();
    package.manifest.entries = vec![ResourceBoundaryEntry {
        relative_ref: ".".to_owned(),
        kind: ResourceBoundaryEntryKind::Directory,
        media_type: None,
        size_bytes: None,
        modified_at_unix_ms: None,
    }];
    package.manifest.include_rules.clear();
    package.manifest.exclude_rules.clear();
    package.manifest.associated_files.clear();
    package
        .manifest
        .validate_with(&package.credential)
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Integrity))
}

#[allow(clippy::too_many_arguments)]
fn project_identity_mutation_resource(
    template: &ResourceManagerResourceInfo,
    folder: &Path,
    credential: &Path,
    package: &ResourceCredentialPackage,
    resource_id: u64,
    record_revision: u64,
    now_unix_ms: u64,
    preserve_entry_id: bool,
) -> Result<ResourceManagerResourceInfo, ResourceIdentityMutationFileError> {
    let folder = folder
        .canonicalize()
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
    let credential = credential
        .canonicalize()
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
    if credential.parent().is_none_or(|parent| parent != folder) {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::Integrity,
        ));
    }
    let folder_text = folder
        .to_str()
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::Integrity))?;
    let credential_text = credential
        .to_str()
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::Integrity))?;
    let credential_metadata = fs::symlink_metadata(&credential)
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
    if !credential_metadata.is_file() || metadata_is_link_like(&credential_metadata) {
        return Err(identity_file_error(
            ResourceIdentityMutationFileErrorKind::Integrity,
        ));
    }
    let total_size_bytes = directory_size(&folder)?;
    let folder_modified_at_unix_ms = modified_at_unix_ms(
        &fs::metadata(&folder)
            .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?,
    );
    let mut resource = template.clone();
    resource.entry_id = if preserve_entry_id {
        template.entry_id.clone()
    } else {
        format!(
            "resource-entry-{:x}",
            Sha256::digest(credential_text.as_bytes())
        )
    };
    resource.resource_id = resource_id;
    resource.record_revision = record_revision;
    resource.package_name = folder
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::Integrity))?
        .to_owned();
    resource.absolute_folder_path = folder_text.to_owned();
    resource.credential_absolute_path = credential_text.to_owned();
    resource.credential_file_name = credential
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| identity_file_error(ResourceIdentityMutationFileErrorKind::Integrity))?
        .to_owned();
    resource.credential_revision = package.credential.credential_revision;
    resource.credential_updated_at_unix_ms = package.credential.updated_at_unix_ms;
    resource.credential_modified_at_unix_ms = modified_at_unix_ms(&credential_metadata);
    resource.credential_size_bytes = Some(credential_metadata.len());
    resource.status = ResourceManagerIndexStatus::Unindexed;
    resource.source_issue = None;
    resource.index_execution = ResourceManagerIndexExecution::default();
    resource.total_size_bytes = Some(total_size_bytes);
    resource.is_latest = None;
    resource.category = None;
    resource.keywords.clear();
    resource.item_count = 0;
    resource.item_summary.clear();
    resource.llm_semantics = Default::default();
    resource.items.clear();
    resource.artifact_refs.clear();
    resource.orphaned_artifacts.clear();
    resource.index_document_revision = None;
    resource.index_stage = Default::default();
    resource.indexed_at_unix_ms = None;
    resource.update_detected = None;
    resource.script_facts.boundary_kind = ResourceBoundaryKind::Directory;
    resource.script_facts.primary_entry_ref = ".".to_owned();
    resource.script_facts.folder_modified_at_unix_ms = folder_modified_at_unix_ms;
    resource.script_facts.indexed_folder_modified_at_unix_ms = None;
    resource.script_facts.total_size_bytes = Some(total_size_bytes);
    resource.script_facts.observed_at_unix_ms = now_unix_ms;
    resource.script_facts.completeness = ResourceManagerFactCompleteness::Complete;
    resource
        .validate()
        .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Integrity))?;
    Ok(resource)
}

fn directory_size(root: &Path) -> Result<u64, ResourceIdentityMutationFileError> {
    let mut total = 0_u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let entries = fs::read_dir(directory)
            .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
        for entry in entries {
            let entry = entry
                .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".merged-backup"))
            {
                continue;
            }
            let metadata = fs::symlink_metadata(entry.path())
                .map_err(|_| identity_file_error(ResourceIdentityMutationFileErrorKind::Io))?;
            if metadata_is_link_like(&metadata) {
                return Err(identity_file_error(
                    ResourceIdentityMutationFileErrorKind::Conflict,
                ));
            }
            if metadata.is_dir() {
                stack.push(entry.path());
            } else if metadata.is_file() {
                total = total.checked_add(metadata.len()).ok_or_else(|| {
                    identity_file_error(ResourceIdentityMutationFileErrorKind::Integrity)
                })?;
            }
        }
    }
    Ok(total)
}

fn portable_identity_ref(value: &str) -> bool {
    value != "."
        && !value.is_empty()
        && !Path::new(value).is_absolute()
        && Path::new(value)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn normalized_identity_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/").to_lowercase()
}

fn output_path_key(value: &str) -> String {
    value.replace('\\', "/").to_lowercase()
}

fn merge_backup_file_name(credential_file_name: &str, resource_id: u64) -> String {
    format!(".{credential_file_name}.resource-{resource_id}.merged-backup")
}

fn modified_at_unix_ms(metadata: &fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()
        .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .filter(|value| *value > 0)
}

#[cfg(windows)]
fn metadata_is_link_like(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn metadata_is_link_like(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

const fn identity_file_error(
    kind: ResourceIdentityMutationFileErrorKind,
) -> ResourceIdentityMutationFileError {
    ResourceIdentityMutationFileError { kind }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;
    use yichen_contracts::{
        ResourceBoundaryKind, ResourceManagerPackageLlmSemantics,
        ResourceManagerPackageScriptFacts, ResourceManagerSourceRef,
        ResourceMutationIdentityInventory, ResourceMutationItemInventory,
        ResourceMutationMergePlacement, ResourceMutationOperation,
        ResourceMutationOwnerDisposition, ResourceMutationSplitOutput, ResourceMutationTarget,
        ResourceTaskStage,
    };

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn create(name: &str) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "yichen-resource-mutation-{name}-{}-{nonce}",
                std::process::id()
            ));
            fs::create_dir(&path).expect("create test root");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_test_resource(
        parent: &Path,
        resource_id: u64,
        package_name: &str,
        files: &[(&str, &[u8])],
    ) -> ResourceManagerResourceInfo {
        let container = parent.join(package_name);
        fs::create_dir(&container).expect("create resource container");
        for (relative_ref, contents) in files {
            let path = container.join(relative_ref);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("create source parent");
            }
            fs::write(path, contents).expect("write source file");
        }
        let credential_file_name = format!("{package_name}.ycr");
        let credential_path = container.join(&credential_file_name);
        let package =
            crate::manager::directory_root_package(resource_id, package_name.to_owned(), 100);
        write_new_package(&credential_path, &package).expect("write credential");
        let container = container.canonicalize().expect("canonical container");
        let credential_path = credential_path
            .canonicalize()
            .expect("canonical credential");
        let credential_metadata = fs::metadata(&credential_path).expect("credential metadata");
        let mut resource = ResourceManagerResourceInfo {
            entry_id: format!("entry-{resource_id}"),
            resource_id,
            record_revision: 3,
            package_name: package_name.to_owned(),
            absolute_folder_path: container.to_string_lossy().into_owned(),
            credential_absolute_path: credential_path.to_string_lossy().into_owned(),
            credential_file_name,
            credential_revision: 1,
            credential_updated_at_unix_ms: 100,
            credential_modified_at_unix_ms: modified_at_unix_ms(&credential_metadata),
            credential_size_bytes: Some(credential_metadata.len()),
            status: ResourceManagerIndexStatus::Unindexed,
            source_issue: None,
            index_execution: ResourceManagerIndexExecution::default(),
            total_size_bytes: Some(directory_size(&container).expect("resource size")),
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
                observed_at_unix_ms: 100,
                extractor_id: "test.resource_mutation".to_owned(),
                extractor_version: "1".to_owned(),
                completeness: ResourceManagerFactCompleteness::Complete,
            },
            llm_semantics: ResourceManagerPackageLlmSemantics::default(),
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
        resource.script_facts.total_size_bytes = resource.total_size_bytes;
        resource.validate().expect("valid resource fixture");
        resource
    }

    fn identity_inventory(
        resource: &ResourceManagerResourceInfo,
        items: &[(&str, &str)],
    ) -> ResourceMutationResourceInventory {
        ResourceMutationResourceInventory {
            owner_id: "owner-1".to_owned(),
            resource_id: resource.resource_id,
            observed_resource_revision: resource.record_revision,
            observed_source_fence_sha256: format!("{:064x}", resource.resource_id),
            identity: ResourceMutationIdentityInventory {
                resource_id: resource.resource_id,
                entry_id: resource.entry_id.clone(),
                package_name: resource.package_name.clone(),
                absolute_folder_path: resource.absolute_folder_path.clone(),
                credential_absolute_path: resource.credential_absolute_path.clone(),
                credential_file_name: resource.credential_file_name.clone(),
                boundary_kind: ResourceBoundaryKind::Directory,
                items: items
                    .iter()
                    .map(|(item_id, relative_ref)| ResourceMutationItemInventory {
                        item_id: (*item_id).to_owned(),
                        boundary_kind: Some(ResourceBoundaryKind::SingleFile),
                        source_refs: vec![ResourceManagerSourceRef {
                            relative_ref: (*relative_ref).to_owned(),
                            role: "resource_boundary".to_owned(),
                        }],
                    })
                    .collect(),
            },
            subjects: Vec::new(),
            local_blockers: Vec::new(),
        }
    }

    fn identity_plan(
        operation: ResourceMutationOperation,
        inventories: &[ResourceMutationResourceInventory],
    ) -> ResourceMutationPlan {
        let targets = inventories
            .iter()
            .map(|inventory| ResourceMutationTarget {
                resource_id: inventory.resource_id,
                expected_resource_revision: inventory.observed_resource_revision,
                expected_source_fence_sha256: inventory.observed_source_fence_sha256.clone(),
            })
            .collect();
        plan_resource_mutation(
            &ResourceMutationRequest {
                mutation_id: "identity-mutation".to_owned(),
                owner_id: "owner-1".to_owned(),
                operation,
                expected_catalog_revision: 9,
                targets,
                requested_at_unix_ms: 100,
            },
            inventories,
            101,
        )
        .expect("identity mutation plan")
    }

    fn target(resource_id: u64, fence: char) -> ResourceMutationTarget {
        ResourceMutationTarget {
            resource_id,
            expected_resource_revision: 3,
            expected_source_fence_sha256: fence.to_string().repeat(64),
        }
    }

    fn request(operation: ResourceMutationOperation) -> ResourceMutationRequest {
        ResourceMutationRequest {
            mutation_id: "mutation-1".to_owned(),
            owner_id: "owner-1".to_owned(),
            operation,
            expected_catalog_revision: 9,
            targets: vec![target(1, 'a')],
            requested_at_unix_ms: 10,
        }
    }

    fn full_inventory() -> ResourceMutationResourceInventory {
        let mut subjects = vec![
            ResourceMutationAffectedSubject::Stage1Run {
                run_id: "stage1-run".to_owned(),
                batch_id: "stage1-batch".to_owned(),
                generation: 2,
                expected_revision: 3,
                expected_control_revision: 4,
                source_fence_sha256: "b".repeat(64),
            },
            ResourceMutationAffectedSubject::Stage1Review {
                review_id: "stage1-review".to_owned(),
                expected_revision: 4,
                source_fence_sha256: "b".repeat(64),
            },
            ResourceMutationAffectedSubject::Stage2Session {
                session_id: 11,
                item_id: "item-active".to_owned(),
                expected_revision: 5,
                source_fence_sha256: "c".repeat(64),
            },
            ResourceMutationAffectedSubject::Stage2Review {
                review_id: "stage2-review".to_owned(),
                session_id: 12,
                item_id: "item-published".to_owned(),
                expected_revision: 6,
                source_fence_sha256: "d".repeat(64),
            },
            ResourceMutationAffectedSubject::Stage2Publication {
                publication_id: "stage2-publication".to_owned(),
                session_id: 12,
                item_id: "item-published".to_owned(),
                publication_revision: 2,
                source_fence_sha256: "d".repeat(64),
            },
            ResourceMutationAffectedSubject::Stage3Session {
                session_id: "stage3-active".to_owned(),
                expected_revision: 7,
                source_fence_sha256: "e".repeat(64),
            },
            ResourceMutationAffectedSubject::Stage3Review {
                review_id: "stage3-review".to_owned(),
                session_id: "stage3-published".to_owned(),
                expected_revision: 8,
                source_fence_sha256: "f".repeat(64),
            },
            ResourceMutationAffectedSubject::Stage3ActiveCorpus {
                corpus_id: "stage3-corpus".to_owned(),
                corpus_version: 2,
                session_id: "stage3-published".to_owned(),
                source_fence_sha256: "f".repeat(64),
            },
        ];
        subjects.sort();
        ResourceMutationResourceInventory {
            owner_id: "owner-1".to_owned(),
            resource_id: 1,
            observed_resource_revision: 3,
            observed_source_fence_sha256: "a".repeat(64),
            identity: ResourceMutationIdentityInventory {
                resource_id: 1,
                entry_id: "entry-1".to_owned(),
                package_name: "package-1".to_owned(),
                absolute_folder_path: "C:/fixtures/package-1".to_owned(),
                credential_absolute_path: "C:/fixtures/package-1/package-1.ycr".to_owned(),
                credential_file_name: "package-1.ycr".to_owned(),
                boundary_kind: ResourceBoundaryKind::Directory,
                items: ["item-active", "item-published"]
                    .into_iter()
                    .map(|item_id| ResourceMutationItemInventory {
                        item_id: item_id.to_owned(),
                        boundary_kind: Some(ResourceBoundaryKind::SingleFile),
                        source_refs: vec![ResourceManagerSourceRef {
                            relative_ref: format!("{item_id}.txt"),
                            role: "resource_boundary".to_owned(),
                        }],
                    })
                    .collect(),
            },
            subjects,
            local_blockers: Vec::new(),
        }
    }

    #[test]
    fn identity_replay_accepts_owner_cas_after_crash_before_marker() {
        let planned = full_inventory();
        let operation = ResourceMutationOperation::Split {
            outputs: vec![ResourceMutationSplitOutput {
                new_resource_id: 2,
                container_name: "split-part".to_owned(),
                credential_file_name: "split-part.ycr".to_owned(),
                item_ids: vec!["item-active".to_owned()],
            }],
        };
        let plan = plan_resource_mutation(
            &ResourceMutationRequest {
                mutation_id: "identity-replay".to_owned(),
                owner_id: planned.owner_id.clone(),
                operation,
                expected_catalog_revision: 9,
                targets: vec![ResourceMutationTarget {
                    resource_id: planned.resource_id,
                    expected_resource_revision: planned.observed_resource_revision,
                    expected_source_fence_sha256: planned.observed_source_fence_sha256.clone(),
                }],
                requested_at_unix_ms: 10,
            },
            std::slice::from_ref(&planned),
            11,
        )
        .expect("identity plan");

        // The catalog and identity are still frozen, but owner CAS operations
        // have either advanced their exact row or made it leave the live
        // inventory. No filesystem marker exists yet in this crash shape.
        let mut observed = planned.clone();
        observed.subjects = planned
            .subjects
            .iter()
            .filter_map(|subject| match subject {
                ResourceMutationAffectedSubject::Stage1Run {
                    run_id,
                    batch_id,
                    generation,
                    expected_revision,
                    expected_control_revision,
                    source_fence_sha256,
                } => Some(ResourceMutationAffectedSubject::Stage1Run {
                    run_id: run_id.clone(),
                    batch_id: batch_id.clone(),
                    generation: *generation,
                    expected_revision: *expected_revision,
                    expected_control_revision: expected_control_revision + 1,
                    source_fence_sha256: source_fence_sha256.clone(),
                }),
                ResourceMutationAffectedSubject::Stage1Review { .. } => Some(subject.clone()),
                ResourceMutationAffectedSubject::Stage2Session {
                    session_id,
                    item_id,
                    expected_revision,
                    source_fence_sha256,
                } => Some(ResourceMutationAffectedSubject::Stage2Session {
                    session_id: *session_id,
                    item_id: item_id.clone(),
                    expected_revision: expected_revision + 1,
                    source_fence_sha256: source_fence_sha256.clone(),
                }),
                _ => None,
            })
            .collect();
        observed.subjects.sort();
        assert!(resource_identity_mutation_replay_inventories_compatible(
            &plan,
            std::slice::from_ref(&observed),
        ));

        observed
            .subjects
            .push(ResourceMutationAffectedSubject::Stage2Session {
                session_id: 99,
                item_id: "item-active".to_owned(),
                expected_revision: 1,
                source_fence_sha256: "9".repeat(64),
            });
        observed.subjects.sort();
        assert!(!resource_identity_mutation_replay_inventories_compatible(
            &plan,
            std::slice::from_ref(&observed),
        ));
    }

    #[test]
    fn plan_lists_all_stage_impacts_and_commits_catalog_last() {
        let inventory = full_inventory();
        let plan = plan_resource_mutation(
            &request(ResourceMutationOperation::Reindex),
            std::slice::from_ref(&inventory),
            11,
        )
        .expect("mutation plan");

        assert_eq!(plan.affected_resources[0].subjects, inventory.subjects);
        assert_eq!(plan.steps.len(), 7);
        assert!(matches!(
            plan.steps.last().map(|step| &step.action),
            Some(ResourceMutationOwnerAction::Catalog(_))
        ));
        assert!(plan.executable());
        validate_resource_mutation_plan(&plan).expect("self-validating plan");
        assert_eq!(plan.plan_sha256.len(), 64);

        let mut tampered = plan.clone();
        tampered.steps[0].sequence = 99;
        assert!(validate_resource_mutation_plan(&tampered).is_err());
    }

    #[test]
    fn planning_rejects_resource_revision_and_source_drift() {
        let mut inventory = full_inventory();
        inventory.observed_resource_revision = 4;
        let error = plan_resource_mutation(
            &request(ResourceMutationOperation::Delete),
            &[inventory.clone()],
            11,
        )
        .expect_err("resource revision drift");
        assert_eq!(
            error.kind(),
            ResourceMutationPlanningErrorKind::RevisionConflict
        );

        inventory.observed_resource_revision = 3;
        inventory.observed_source_fence_sha256 = "9".repeat(64);
        let error = plan_resource_mutation(
            &request(ResourceMutationOperation::Delete),
            &[inventory],
            11,
        )
        .expect_err("source drift");
        assert_eq!(
            error.kind(),
            ResourceMutationPlanningErrorKind::SourceFenceConflict
        );
    }

    #[test]
    fn active_work_is_cancelled_per_target_instead_of_globally_blocking() {
        let inventory = full_inventory();
        let plan = plan_resource_mutation(
            &request(ResourceMutationOperation::Delete),
            &[inventory],
            11,
        )
        .expect("target-local cancellation plan");
        assert!(plan.executable());
        assert!(plan.steps.iter().any(|step| matches!(
            &step.action,
            ResourceMutationOwnerAction::Stage2(
                ResourceMutationStage2OwnerAction::CancelSession { .. }
            )
        )));

        let mut blocked_inventory = full_inventory();
        blocked_inventory
            .local_blockers
            .push(ResourceMutationLocalBlocker {
                resource_id: 1,
                operation: ResourceMutationOperationKind::Delete,
                stage: Some(ResourceTaskStage::Stage3),
                subject_id: Some("stage3-active".to_owned()),
                code: "resource.stage3_owner_unavailable".to_owned(),
            });
        let blocked = plan_resource_mutation(
            &request(ResourceMutationOperation::Delete),
            &[blocked_inventory],
            11,
        )
        .expect("blocked preview remains inspectable");
        assert!(!blocked.executable());
        assert_eq!(blocked.blockers.len(), 1);
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum FakeError {
        Injected,
    }

    #[derive(Default)]
    struct FakePort {
        calls: Vec<&'static str>,
        fail_stage3: bool,
    }

    impl FakePort {
        fn receipt(&mut self, call: &'static str) -> ResourceMutationOwnerReceipt {
            self.calls.push(call);
            ResourceMutationOwnerReceipt {
                disposition: ResourceMutationOwnerDisposition::Applied,
                resulting_revision: Some(self.calls.len() as u64),
                applied_at_unix_ms: 20,
            }
        }
    }

    impl ResourceMutationOwnerPort for FakePort {
        type Error = FakeError;

        fn apply_stage1_cas(
            &mut self,
            _action: &ResourceMutationStage1OwnerAction,
        ) -> Result<ResourceMutationOwnerReceipt, Self::Error> {
            Ok(self.receipt("stage1"))
        }

        fn apply_stage2_cas(
            &mut self,
            _action: &ResourceMutationStage2OwnerAction,
        ) -> Result<ResourceMutationOwnerReceipt, Self::Error> {
            Ok(self.receipt("stage2"))
        }

        fn apply_stage3_cas(
            &mut self,
            _action: &ResourceMutationStage3OwnerAction,
        ) -> Result<ResourceMutationOwnerReceipt, Self::Error> {
            if self.fail_stage3 {
                return Err(FakeError::Injected);
            }
            Ok(self.receipt("stage3"))
        }

        fn commit_catalog_cas(
            &mut self,
            _action: &ResourceMutationCatalogOwnerAction,
        ) -> Result<ResourceMutationOwnerReceipt, Self::Error> {
            Ok(self.receipt("catalog"))
        }
    }

    #[test]
    fn coordinator_delegates_cas_in_order_and_stops_before_catalog_on_failure() {
        let plan = plan_resource_mutation(
            &request(ResourceMutationOperation::Reindex),
            &[full_inventory()],
            11,
        )
        .expect("plan");
        let mut port = FakePort::default();
        let result = execute_resource_mutation_plan(&plan, &mut port).expect("execute");
        assert_eq!(result.receipts.len(), plan.steps.len());
        assert_eq!(port.calls.last(), Some(&"catalog"));

        let mut failing = FakePort {
            fail_stage3: true,
            ..Default::default()
        };
        let error = execute_resource_mutation_plan(&plan, &mut failing)
            .expect_err("stage owner conflict stops execution");
        assert!(matches!(
            error,
            ResourceMutationExecutionError::Owner {
                source: FakeError::Injected,
                ..
            }
        ));
        assert!(!failing.calls.contains(&"catalog"));
    }

    #[test]
    fn pre_catalog_execution_applies_stage_owners_only() {
        let plan = plan_resource_mutation(
            &request(ResourceMutationOperation::Delete),
            &[full_inventory()],
            11,
        )
        .expect("plan");
        let mut port = FakePort::default();
        let receipts =
            execute_resource_mutation_pre_catalog(&plan, &mut port).expect("pre-catalog execution");
        assert_eq!(receipts.len(), plan.steps.len() - 1);
        assert!(!port.calls.contains(&"catalog"));
        assert_eq!(port.calls.len(), plan.steps.len() - 1);
    }

    #[test]
    fn split_moves_complete_item_sources_to_distinct_recoverable_identity() {
        let root = TestDirectory::create("split");
        let source = write_test_resource(
            root.path(),
            1,
            "source",
            &[("keep.txt", b"keep"), ("move.txt", b"move")],
        );
        let inventory = identity_inventory(
            &source,
            &[("item-keep", "keep.txt"), ("item-move", "move.txt")],
        );
        let plan = identity_plan(
            ResourceMutationOperation::Split {
                outputs: vec![ResourceMutationSplitOutput {
                    new_resource_id: 2,
                    container_name: "part-2".to_owned(),
                    credential_file_name: "part-2.ycr".to_owned(),
                    item_ids: vec!["item-move".to_owned()],
                }],
            },
            &[inventory],
        );

        let first =
            apply_resource_identity_mutation_files(&plan, std::slice::from_ref(&source), 200)
                .expect("apply split files");
        assert!(resource_identity_mutation_marker_matches(&plan).expect("marker"));
        assert!(
            Path::new(&source.absolute_folder_path)
                .join("keep.txt")
                .is_file()
        );
        assert!(
            !Path::new(&source.absolute_folder_path)
                .join("move.txt")
                .exists()
        );
        let output_root = root.path().join("part-2");
        assert!(output_root.join("move.txt").is_file());
        assert!(output_root.join("part-2.ycr").is_file());
        let source_package = read_package(Path::new(&source.credential_absolute_path))
            .expect("revised source credential");
        assert_eq!(source_package.credential.credential_revision, 2);
        let source_row = first
            .replacement_resources
            .iter()
            .find(|resource| resource.resource_id == 1)
            .expect("source projection");
        let output_row = first
            .replacement_resources
            .iter()
            .find(|resource| resource.resource_id == 2)
            .expect("output projection");
        assert_ne!(
            source_row.credential_absolute_path,
            output_row.credential_absolute_path
        );
        assert_eq!(source_row.record_revision, 4);
        assert_eq!(output_row.record_revision, 1);

        let replay =
            apply_resource_identity_mutation_files(&plan, std::slice::from_ref(&source), 200)
                .expect("replay split files");
        assert_eq!(replay.replacement_resources.len(), 2);
        cleanup_resource_identity_mutation_files(&replay).expect("cleanup split marker");
        assert!(!resource_identity_mutation_marker_matches(&plan).expect("marker removed"));
    }

    #[test]
    fn split_preflight_rejects_output_credential_collision_without_changes() {
        let root = TestDirectory::create("split-collision");
        let source = write_test_resource(
            root.path(),
            1,
            "source",
            &[("keep.txt", b"keep"), ("part-2.ycr", b"source data")],
        );
        let inventory = identity_inventory(
            &source,
            &[("item-keep", "keep.txt"), ("item-move", "part-2.ycr")],
        );
        let plan = identity_plan(
            ResourceMutationOperation::Split {
                outputs: vec![ResourceMutationSplitOutput {
                    new_resource_id: 2,
                    container_name: "part-2".to_owned(),
                    credential_file_name: "part-2.ycr".to_owned(),
                    item_ids: vec!["item-move".to_owned()],
                }],
            },
            &[inventory],
        );

        let error =
            apply_resource_identity_mutation_files(&plan, std::slice::from_ref(&source), 200)
                .expect_err("credential collision must fail before marker");
        assert_eq!(
            error.kind(),
            ResourceIdentityMutationFileErrorKind::InvalidPlan
        );
        assert!(
            Path::new(&source.absolute_folder_path)
                .join("part-2.ycr")
                .is_file()
        );
        assert!(!root.path().join("part-2").exists());
        assert!(!resource_identity_mutation_marker_matches(&plan).expect("no marker"));
    }

    #[test]
    fn merge_retires_source_credential_before_moving_container_and_replays() {
        let root = TestDirectory::create("merge");
        let destination = write_test_resource(
            root.path(),
            1,
            "destination",
            &[("destination.txt", b"destination")],
        );
        let source = write_test_resource(root.path(), 2, "source", &[("source.txt", b"source")]);
        let inventories = vec![
            identity_inventory(&destination, &[("item-destination", "destination.txt")]),
            identity_inventory(&source, &[("item-source", "source.txt")]),
        ];
        let plan = identity_plan(
            ResourceMutationOperation::Merge {
                destination_resource_id: 1,
                source_placements: vec![ResourceMutationMergePlacement {
                    source_resource_id: 2,
                    destination_child_name: "source".to_owned(),
                }],
            },
            &inventories,
        );
        let current = vec![destination.clone(), source.clone()];

        let first = apply_resource_identity_mutation_files(&plan, &current, 200)
            .expect("apply merge files");
        assert!(!Path::new(&source.absolute_folder_path).exists());
        let moved_root = Path::new(&destination.absolute_folder_path).join("source");
        assert!(moved_root.join("source.txt").is_file());
        assert!(!moved_root.join(&source.credential_file_name).exists());
        assert!(
            moved_root
                .join(merge_backup_file_name(
                    &source.credential_file_name,
                    source.resource_id,
                ))
                .is_file()
        );
        assert_eq!(first.replacement_resources.len(), 1);
        assert_eq!(first.replacement_resources[0].resource_id, 1);
        assert!(resource_identity_mutation_catalog_applied(
            &plan,
            10,
            &first.replacement_resources,
        ));

        let replay = apply_resource_identity_mutation_files(&plan, &current, 200)
            .expect("replay merge files");
        cleanup_resource_identity_mutation_files(&replay).expect("cleanup merge recovery");
        assert!(
            !moved_root
                .join(merge_backup_file_name(
                    &source.credential_file_name,
                    source.resource_id,
                ))
                .exists()
        );
        assert!(!resource_identity_mutation_marker_matches(&plan).expect("marker removed"));
    }
}
