use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use tauri::{AppHandle, Manager, State};
use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, ResourceManagerIndexControlAction,
    ResourceManagerIndexControlDisposition, ResourceManagerIndexControlRequest,
    ResourceManagerIndexControlState, ResourceManagerIndexExecution, ResourceManagerIndexStatus,
    ResourceManagerMutationExecuteRequest, ResourceManagerMutationExecutionResult,
    ResourceManagerMutationImpactSummary, ResourceManagerMutationIntentOperation,
    ResourceManagerMutationPlanPreview, ResourceManagerMutationPlanRequest,
    ResourceManagerResourceInfo, ResourceManagerScanScope, ResourceMutationAffectedSubject,
    ResourceMutationCatalogOwnerAction, ResourceMutationExecutionOutcome,
    ResourceMutationOperation, ResourceMutationOwnerDisposition, ResourceMutationOwnerReceipt,
    ResourceMutationPlan, ResourceMutationRequest, ResourceMutationSplitOutput,
    ResourceMutationStage1OwnerAction, ResourceMutationStage2OwnerAction,
    ResourceMutationStage3OwnerAction, ResourceMutationTarget, Retryability,
};
use yichen_resource::resource_control_plane::{
    ResourceControlPlaneError, ResourceControlPlaneErrorKind,
};
use yichen_resource::resource_control_plane_live::{
    ResourceControlPlaneLiveProjector, catalog_resource_source_fence,
};
use yichen_resource::resource_mutation::{
    ResourceIdentityMutationFileErrorKind, ResourceMutationExecutionError,
    ResourceMutationOwnerPort, apply_resource_identity_mutation_files,
    cleanup_resource_identity_mutation_files, cleanup_resource_identity_mutation_recovery,
    execute_resource_mutation_plan, execute_resource_mutation_pre_catalog, plan_resource_mutation,
    resource_identity_mutation_catalog_applied, resource_identity_mutation_marker_matches,
    resource_identity_mutation_replay_inventories_compatible,
};
use yichen_resource::stage3_service::Stage3KnowledgeBaseService;
use yichen_resource::{
    PostgresResourceIdentityStore, ResourceIdentityErrorKind, ResourceIdentityState,
    resource_manager_source_is_missing,
};

use crate::auth::DesktopIdentityState;
use crate::ipc::{fresh_trace, unix_time_ms};
use crate::llm_workbench::{DesktopLlmWorkbenchRuntimeBridge, DesktopLlmWorkbenchState};
use crate::resource_index_executor::cancel_index_batch_invocations;
use crate::resource_manager::{
    DesktopResourceManagerState, authenticated_resource_store, authentication_required,
    cancel_stage3_workbench_lanes, failed, identity_unavailable, validate_request,
};

pub const RESOURCE_MANAGER_MUTATION_PLAN_COMMAND: &str = "resource.manager_mutation_plan";
pub const RESOURCE_MANAGER_MUTATION_EXECUTE_COMMAND: &str = "resource.manager_mutation_execute";
const RESOURCE_MANAGER_MUTATION_PLAN_TTL_MS: u64 = 15 * 60 * 1_000;
const RESOURCE_MANAGER_MUTATION_PLAN_CACHE_LIMIT: usize = 64;

#[derive(Clone)]
struct CachedResourceMutationPlan {
    owner_id: String,
    plan: ResourceMutationPlan,
    store: Arc<PostgresResourceIdentityStore>,
    reserved_resource_ids: Vec<u64>,
    expires_at_unix_ms: u64,
    execution_attempted: bool,
}

#[derive(Clone, Default)]
pub(crate) struct DesktopResourceMutationPlanState {
    shared: Arc<Mutex<VecDeque<CachedResourceMutationPlan>>>,
}

impl DesktopResourceMutationPlanState {
    fn cache(
        &self,
        entry: CachedResourceMutationPlan,
        now_unix_ms: u64,
    ) -> Result<Vec<CachedResourceMutationPlan>, &'static str> {
        let mut shared = self
            .shared
            .lock()
            .map_err(|_| "resource.mutation.plan_cache_unavailable")?;
        let mut retired = Vec::new();
        let mut retained = VecDeque::with_capacity(shared.len().saturating_add(1));
        while let Some(existing) = shared.pop_front() {
            if existing.expires_at_unix_ms <= now_unix_ms
                || existing.plan.plan_sha256 == entry.plan.plan_sha256
            {
                retired.push(existing);
            } else {
                retained.push_back(existing);
            }
        }
        while retained.len() >= RESOURCE_MANAGER_MUTATION_PLAN_CACHE_LIMIT {
            if let Some(existing) = retained.pop_front() {
                retired.push(existing);
            }
        }
        retained.push_back(entry);
        *shared = retained;
        Ok(retired)
    }

    fn resolve_for_execute(
        &self,
        owner_id: &str,
        plan_sha256: &str,
        now_unix_ms: u64,
    ) -> Result<
        (
            Option<CachedResourceMutationPlan>,
            Vec<CachedResourceMutationPlan>,
        ),
        &'static str,
    > {
        let mut shared = self
            .shared
            .lock()
            .map_err(|_| "resource.mutation.plan_cache_unavailable")?;
        let mut retired = Vec::new();
        let mut retained = VecDeque::with_capacity(shared.len());
        let mut selected = None;
        while let Some(existing) = shared.pop_front() {
            if existing.expires_at_unix_ms <= now_unix_ms {
                retired.push(existing);
                continue;
            }
            if existing.owner_id == owner_id && existing.plan.plan_sha256 == plan_sha256 {
                selected = Some(existing.clone());
            }
            retained.push_back(existing);
        }
        *shared = retained;
        Ok((selected, retired))
    }

    fn mark_execution_attempted(
        &self,
        owner_id: &str,
        plan_sha256: &str,
    ) -> Result<(), &'static str> {
        let mut shared = self
            .shared
            .lock()
            .map_err(|_| "resource.mutation.plan_cache_unavailable")?;
        let entry = shared
            .iter_mut()
            .find(|entry| entry.owner_id == owner_id && entry.plan.plan_sha256 == plan_sha256)
            .ok_or("resource.mutation.plan_missing_or_expired")?;
        entry.execution_attempted = true;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage3CorpusRetirementLookup {
    Exact(usize),
    Absent,
    Replaced,
}

fn classify_stage3_corpus_retirement(
    active: &[(u64, &str, u64, &str, &str)],
    resource_id: u64,
    corpus_id: &str,
    corpus_version: u64,
    session_id: &str,
    source_fence_sha256: &str,
) -> Stage3CorpusRetirementLookup {
    if let Some((index, _)) = active.iter().enumerate().find(|(_, source)| {
        source.0 == resource_id
            && source.1 == corpus_id
            && source.2 == corpus_version
            && source.3 == session_id
            && source.4 == source_fence_sha256
    }) {
        Stage3CorpusRetirementLookup::Exact(index)
    } else if active.iter().any(|source| source.0 == resource_id) {
        Stage3CorpusRetirementLookup::Replaced
    } else {
        Stage3CorpusRetirementLookup::Absent
    }
}

#[tauri::command]
pub async fn resource_manager_mutation_plan(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    plans: State<'_, DesktopResourceMutationPlanState>,
    request: CommandEnvelope<ResourceManagerMutationPlanRequest>,
) -> Result<CommandResponseEnvelope<ResourceManagerMutationPlanPreview>, &'static str> {
    let trace = validate_request(&request, RESOURCE_MANAGER_MUTATION_PLAN_COMMAND)?;
    if request.payload.validate().is_err() {
        return failed(
            trace,
            request.command_id,
            "resource.mutation.request_invalid",
            ErrorCategory::Validation,
            Retryability::Never,
        );
    }
    let person_id = match identity.authenticated_person_id() {
        Ok(Some(person_id)) => person_id,
        Ok(None) => return authentication_required(trace, request.command_id),
        Err(_) => return identity_unavailable(trace, request.command_id),
    };
    let command_id = request.command_id;
    match plan_authenticated_resource_mutation(
        &app,
        &person_id,
        &command_id,
        request.payload,
        plans.inner().clone(),
    )
    .await
    {
        Ok(preview) => CommandResponseEnvelope::succeeded(trace, command_id, preview)
            .map_err(|_| "desktop.response_envelope_unavailable"),
        Err(error) => mutation_boundary_failure(trace, command_id, error),
    }
}

#[tauri::command]
pub async fn resource_manager_mutation_execute(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    plans: State<'_, DesktopResourceMutationPlanState>,
    request: CommandEnvelope<ResourceManagerMutationExecuteRequest>,
) -> Result<CommandResponseEnvelope<ResourceManagerMutationExecutionResult>, &'static str> {
    let trace = validate_request(&request, RESOURCE_MANAGER_MUTATION_EXECUTE_COMMAND)?;
    if request.payload.validate().is_err() {
        return failed(
            trace,
            request.command_id,
            "resource.mutation.execute_request_invalid",
            ErrorCategory::Validation,
            Retryability::Never,
        );
    }
    let person_id = match identity.authenticated_person_id() {
        Ok(Some(person_id)) => person_id,
        Ok(None) => return authentication_required(trace, request.command_id),
        Err(_) => return identity_unavailable(trace, request.command_id),
    };
    let command_id = request.command_id;
    match execute_authenticated_resource_mutation(
        &app,
        &person_id,
        request.payload,
        plans.inner().clone(),
    )
    .await
    {
        Ok(result) => CommandResponseEnvelope::succeeded(trace, command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable"),
        Err(error) => mutation_boundary_failure(trace, command_id, error),
    }
}

pub(crate) async fn plan_authenticated_resource_mutation(
    app: &AppHandle,
    person_id: &str,
    mutation_id: &str,
    payload: ResourceManagerMutationPlanRequest,
    plans: DesktopResourceMutationPlanState,
) -> Result<ResourceManagerMutationPlanPreview, &'static str> {
    payload
        .validate()
        .map_err(|_| "resource.mutation.request_invalid")?;
    let identities = authenticated_resource_store(app, person_id).await?;
    let planned_at_unix_ms = unix_time_ms()
        .map_err(|_| "resource.mutation.runtime_unavailable")?
        .max(1);
    let expires_at_unix_ms = planned_at_unix_ms
        .checked_add(RESOURCE_MANAGER_MUTATION_PLAN_TTL_MS)
        .ok_or("resource.mutation.runtime_unavailable")?;
    let person_id = person_id.to_owned();
    let mutation_id = mutation_id.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let catalog = identities
            .load_catalog(&person_id)
            .map_err(|_| "resource.mutation.storage_unavailable")?
            .ok_or("resource.mutation.catalog_unavailable")?;
        if catalog.scope.generation != payload.expected_catalog_revision {
            return Err("resource.mutation.catalog_changed");
        }

        let mut targets = Vec::with_capacity(payload.targets.len());
        for target in &payload.targets {
            let resource = catalog
                .resources
                .iter()
                .find(|resource| resource.resource_id == target.resource_id)
                .ok_or("resource.mutation.resource_missing")?;
            if resource.record_revision != target.expected_resource_revision {
                return Err("resource.mutation.source_changed");
            }
            targets.push(ResourceMutationTarget {
                resource_id: target.resource_id,
                expected_resource_revision: target.expected_resource_revision,
                expected_source_fence_sha256: catalog_resource_source_fence(resource)
                    .map_err(|_| "resource.mutation.storage_integrity")?,
            });
        }

        let mut reserved_resource_ids = Vec::new();
        let operation = match payload.operation {
            ResourceManagerMutationIntentOperation::Split { outputs } => {
                let mut allocated = Vec::with_capacity(outputs.len());
                for output in outputs {
                    let identity = match identities.reserve(planned_at_unix_ms) {
                        Ok(identity) => identity,
                        Err(_) => {
                            release_reserved_resource_ids(
                                identities.as_ref(),
                                &reserved_resource_ids,
                                planned_at_unix_ms,
                            );
                            return Err("resource.mutation.identity_allocation_unavailable");
                        }
                    };
                    reserved_resource_ids.push(identity.resource_id);
                    allocated.push(ResourceMutationSplitOutput {
                        new_resource_id: identity.resource_id,
                        container_name: output.container_name,
                        credential_file_name: format!("resource-{}.ycr", identity.resource_id),
                        item_ids: output.item_ids,
                    });
                }
                allocated.sort_by_key(|output| output.new_resource_id);
                ResourceMutationOperation::Split { outputs: allocated }
            }
            ResourceManagerMutationIntentOperation::Merge {
                destination_resource_id,
                source_placements,
            } => ResourceMutationOperation::Merge {
                destination_resource_id,
                source_placements,
            },
        };
        let request = ResourceMutationRequest {
            mutation_id,
            owner_id: person_id.clone(),
            operation,
            expected_catalog_revision: payload.expected_catalog_revision,
            targets,
            requested_at_unix_ms: planned_at_unix_ms,
        };
        let plan_result = (|| {
            request
                .validate()
                .map_err(|_| "resource.mutation.request_invalid")?;
            let inventories = ResourceControlPlaneLiveProjector::new(identities.as_ref().clone())
                .mutation_inventories_current(&request)
                .map_err(projection_error_code)?;
            plan_resource_mutation(&request, &inventories, planned_at_unix_ms)
                .map_err(|_| "resource.mutation.plan_invalid")
        })();
        let plan = match plan_result {
            Ok(plan) => plan,
            Err(error) => {
                release_reserved_resource_ids(
                    identities.as_ref(),
                    &reserved_resource_ids,
                    planned_at_unix_ms,
                );
                return Err(error);
            }
        };
        let preview = mutation_plan_preview(&plan, expires_at_unix_ms);
        let retired = match plans.cache(
            CachedResourceMutationPlan {
                owner_id: person_id,
                plan,
                store: identities.clone(),
                reserved_resource_ids: reserved_resource_ids.clone(),
                expires_at_unix_ms,
                execution_attempted: false,
            },
            planned_at_unix_ms,
        ) {
            Ok(retired) => retired,
            Err(error) => {
                release_reserved_resource_ids(
                    identities.as_ref(),
                    &reserved_resource_ids,
                    planned_at_unix_ms,
                );
                return Err(error);
            }
        };
        release_retired_mutation_plans(retired, planned_at_unix_ms);
        Ok(preview)
    })
    .await
    .map_err(|_| "resource.mutation.runtime_unavailable")?
}

pub(crate) async fn execute_authenticated_resource_mutation(
    app: &AppHandle,
    person_id: &str,
    payload: ResourceManagerMutationExecuteRequest,
    plans: DesktopResourceMutationPlanState,
) -> Result<ResourceManagerMutationExecutionResult, &'static str> {
    payload
        .validate()
        .map_err(|_| "resource.mutation.execute_request_invalid")?;
    let identities = authenticated_resource_store(app, person_id).await?;
    let manager = app.state::<DesktopResourceManagerState>().inner().clone();
    let workbench = app
        .state::<DesktopLlmWorkbenchState>()
        .inner()
        .runtime_bridge();
    let executed_at_unix_ms = unix_time_ms()
        .map_err(|_| "resource.mutation.runtime_unavailable")?
        .max(1);
    let person_id = person_id.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let (cached, retired) =
            plans.resolve_for_execute(&person_id, &payload.plan_sha256, executed_at_unix_ms)?;
        release_retired_mutation_plans(retired, executed_at_unix_ms);
        let cached = cached.ok_or("resource.mutation.plan_missing_or_expired")?;
        let _operation = match manager.begin_operation(person_id.clone()) {
            Ok(operation) => operation,
            Err(_) => {
                return Ok(mutation_execution_result(stopped_outcome(
                    &cached.plan,
                    Vec::new(),
                    None,
                    "resource.mutation.manager_busy",
                )));
            }
        };
        plans.mark_execution_attempted(&person_id, &cached.plan.plan_sha256)?;
        Ok(mutation_execution_result(
            execute_exact_resource_mutation_plan(
                &person_id,
                identities,
                manager,
                workbench,
                &cached.plan,
                executed_at_unix_ms,
            ),
        ))
    })
    .await
    .map_err(|_| "resource.mutation.runtime_unavailable")?
}

/// Synchronous adapter used by existing desktop resource commands that must
/// not retain a mutation bypass. It creates the same complete plan as the
/// public preview command and executes only that exact snapshot.
pub(crate) fn execute_current_resource_mutation(
    owner_id: &str,
    store: Arc<PostgresResourceIdentityStore>,
    manager: DesktopResourceManagerState,
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    request: &ResourceMutationRequest,
    now_unix_ms: u64,
) -> Result<ResourceMutationExecutionOutcome, &'static str> {
    let inventories = ResourceControlPlaneLiveProjector::new(store.as_ref().clone())
        .mutation_inventories_current(request)
        .map_err(projection_error_code)?;
    let plan = plan_resource_mutation(request, &inventories, now_unix_ms)
        .map_err(|_| "resource.mutation.plan_invalid")?;
    Ok(execute_exact_resource_mutation_plan(
        owner_id,
        store,
        manager,
        workbench,
        &plan,
        now_unix_ms,
    ))
}

pub(crate) fn execute_current_resource_mutation_pre_catalog(
    owner_id: &str,
    store: Arc<PostgresResourceIdentityStore>,
    manager: DesktopResourceManagerState,
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    request: &ResourceMutationRequest,
    now_unix_ms: u64,
) -> Result<(), &'static str> {
    let inventories = ResourceControlPlaneLiveProjector::new(store.as_ref().clone())
        .mutation_inventories_current(request)
        .map_err(projection_error_code)?;
    let plan = plan_resource_mutation(request, &inventories, now_unix_ms)
        .map_err(|_| "resource.mutation.plan_invalid")?;
    let mut port = DesktopMutationOwnerPort {
        owner_id: owner_id.to_owned(),
        store,
        manager,
        workbench,
        now_unix_ms,
        plan: Some(plan.clone()),
    };
    execute_resource_mutation_pre_catalog(&plan, &mut port)
        .map(|_| ())
        .map_err(|error| match error {
            ResourceMutationExecutionError::Owner { source, .. } => source,
            ResourceMutationExecutionError::Blocked(_) => "resource.mutation.blocked",
            ResourceMutationExecutionError::InvalidPlan(_) => "resource.mutation.plan_invalid",
            ResourceMutationExecutionError::InvalidReceipt { .. } => {
                "resource.mutation.owner_receipt_invalid"
            }
        })
}

fn execute_exact_resource_mutation_plan(
    owner_id: &str,
    store: Arc<PostgresResourceIdentityStore>,
    manager: DesktopResourceManagerState,
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    plan: &ResourceMutationPlan,
    now_unix_ms: u64,
) -> ResourceMutationExecutionOutcome {
    if owner_id != plan.owner_id {
        return stopped_outcome(plan, Vec::new(), None, "resource.mutation.owner_mismatch");
    }
    if matches!(
        &plan.operation,
        ResourceMutationOperation::Split { .. } | ResourceMutationOperation::Merge { .. }
    ) {
        match resource_identity_mutation_marker_matches(plan) {
            Ok(true) => {
                return resume_resource_identity_mutation(
                    owner_id,
                    store,
                    manager,
                    workbench,
                    plan,
                    now_unix_ms,
                );
            }
            Ok(false) => {}
            Err(error) => {
                return stopped_outcome(
                    plan,
                    Vec::new(),
                    None,
                    identity_file_error_code(error.kind()),
                );
            }
        }
    }
    let current_request = ResourceMutationRequest {
        mutation_id: plan.plan_id.clone(),
        owner_id: plan.owner_id.clone(),
        operation: plan.operation.clone(),
        expected_catalog_revision: plan.expected_catalog_revision,
        targets: plan.targets.clone(),
        requested_at_unix_ms: plan.planned_at_unix_ms,
    };
    let inventories = ResourceControlPlaneLiveProjector::new(store.as_ref().clone())
        .mutation_inventories_current(&current_request);
    let inventories = match inventories {
        Ok(inventories)
            if inventories == plan.affected_resources
                || resource_identity_mutation_replay_inventories_compatible(plan, &inventories) =>
        {
            inventories
        }
        Ok(_) => {
            return stopped_outcome(plan, Vec::new(), None, "resource.mutation.plan_stale");
        }
        Err(error) => {
            return stopped_outcome(plan, Vec::new(), None, projection_error_code(error));
        }
    };
    // Retain the exact read result through the execution call so this cannot
    // accidentally become a best-effort preview-only endpoint.
    debug_assert!(
        inventories == plan.affected_resources
            || resource_identity_mutation_replay_inventories_compatible(plan, &inventories)
    );
    let mut port = DesktopMutationOwnerPort {
        owner_id: owner_id.to_owned(),
        store,
        manager,
        workbench,
        now_unix_ms,
        plan: Some(plan.clone()),
    };
    match execute_resource_mutation_plan(plan, &mut port) {
        Ok(result) => ResourceMutationExecutionOutcome {
            plan_id: result.plan_id,
            plan_revision: result.plan_revision,
            plan_sha256: result.plan_sha256,
            completed: true,
            receipts: result.receipts,
            stopped_at_sequence: None,
            stopped_at_action: None,
            error_code: None,
        },
        Err(error) => outcome_from_execution_error(plan, error),
    }
}

fn resume_resource_identity_mutation(
    owner_id: &str,
    store: Arc<PostgresResourceIdentityStore>,
    manager: DesktopResourceManagerState,
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    plan: &ResourceMutationPlan,
    now_unix_ms: u64,
) -> ResourceMutationExecutionOutcome {
    let catalog = match store.load_catalog(owner_id) {
        Ok(Some(catalog)) => catalog,
        Ok(None) => {
            return stopped_outcome(plan, Vec::new(), None, "resource.mutation.catalog_changed");
        }
        Err(_) => {
            return stopped_outcome(
                plan,
                Vec::new(),
                None,
                "resource.mutation.catalog_storage_unavailable",
            );
        }
    };
    let mut port = DesktopMutationOwnerPort {
        owner_id: owner_id.to_owned(),
        store,
        manager,
        workbench,
        now_unix_ms,
        plan: Some(plan.clone()),
    };
    if resource_identity_mutation_catalog_applied(
        plan,
        catalog.scope.generation,
        &catalog.resources,
    ) {
        if let Err(error) = port.finalize_identity_shape_records(plan, &catalog.resources) {
            return stopped_outcome(plan, Vec::new(), None, error);
        }
        if cleanup_resource_identity_mutation_recovery(plan).is_err() {
            return stopped_outcome(
                plan,
                Vec::new(),
                None,
                "resource.mutation.filesystem_cleanup_pending",
            );
        }
        return recovered_identity_mutation_outcome(plan, now_unix_ms, None);
    }
    if catalog.scope.generation != plan.expected_catalog_revision {
        return stopped_outcome(plan, Vec::new(), None, "resource.mutation.catalog_changed");
    }
    let Some((sequence, action)) = plan.steps.last().and_then(|step| match &step.action {
        yichen_contracts::ResourceMutationOwnerAction::Catalog(action) => {
            Some((step.sequence, action.clone()))
        }
        _ => None,
    }) else {
        return stopped_outcome(plan, Vec::new(), None, "resource.mutation.plan_invalid");
    };
    match port.commit_catalog_cas(&action) {
        Ok(receipt) => recovered_identity_mutation_outcome(plan, now_unix_ms, Some(receipt)),
        Err(error) => stopped_outcome(plan, Vec::new(), Some(sequence), error),
    }
}

fn recovered_identity_mutation_outcome(
    plan: &ResourceMutationPlan,
    now_unix_ms: u64,
    catalog_receipt: Option<ResourceMutationOwnerReceipt>,
) -> ResourceMutationExecutionOutcome {
    let catalog_sequence = plan.steps.last().map(|step| step.sequence);
    let receipts = plan
        .steps
        .iter()
        .map(|step| yichen_contracts::ResourceMutationStepReceipt {
            sequence: step.sequence,
            receipt: if Some(step.sequence) == catalog_sequence {
                catalog_receipt.clone().unwrap_or_else(|| {
                    owner_receipt(
                        ResourceMutationOwnerDisposition::AlreadyApplied,
                        Some(plan.expected_catalog_revision.saturating_add(1)),
                        now_unix_ms,
                    )
                })
            } else {
                owner_receipt(
                    ResourceMutationOwnerDisposition::AlreadyApplied,
                    None,
                    now_unix_ms,
                )
            },
        })
        .collect();
    ResourceMutationExecutionOutcome {
        plan_id: plan.plan_id.clone(),
        plan_revision: plan.plan_revision,
        plan_sha256: plan.plan_sha256.clone(),
        completed: true,
        receipts,
        stopped_at_sequence: None,
        stopped_at_action: None,
        error_code: None,
    }
}

struct DesktopMutationOwnerPort {
    owner_id: String,
    store: Arc<PostgresResourceIdentityStore>,
    manager: DesktopResourceManagerState,
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    now_unix_ms: u64,
    plan: Option<ResourceMutationPlan>,
}

impl DesktopMutationOwnerPort {
    fn validate_split_identity_allocations(
        &self,
        plan: &ResourceMutationPlan,
        recovering: bool,
    ) -> Result<(), &'static str> {
        let ResourceMutationOperation::Split { outputs } = &plan.operation else {
            return Ok(());
        };
        for output in outputs {
            match self
                .store
                .get(output.new_resource_id)
                .map_err(|_| "resource.mutation.identity_store_unavailable")?
            {
                None => {}
                Some(record) if record.state == ResourceIdentityState::Reserved => {}
                Some(record) if record.state == ResourceIdentityState::Active && recovering => {}
                Some(_) => return Err("resource.mutation.identity_allocation_conflict"),
            }
        }
        Ok(())
    }

    fn prepare_split_identities(
        &self,
        plan: &ResourceMutationPlan,
        recovering: bool,
    ) -> Result<(), &'static str> {
        let ResourceMutationOperation::Split { outputs } = &plan.operation else {
            return Ok(());
        };
        for output in outputs {
            match self
                .store
                .get(output.new_resource_id)
                .map_err(|_| "resource.mutation.identity_store_unavailable")?
            {
                None => {
                    self.store
                        .ensure_active_identity(output.new_resource_id, self.now_unix_ms)
                        .map_err(|_| "resource.mutation.identity_allocation_conflict")?;
                }
                Some(record) if record.state == ResourceIdentityState::Reserved => {
                    self.store
                        .activate(output.new_resource_id, record.revision, self.now_unix_ms)
                        .map_err(|_| "resource.mutation.identity_allocation_conflict")?;
                }
                Some(record) if record.state == ResourceIdentityState::Active && recovering => {}
                Some(_) => return Err("resource.mutation.identity_allocation_conflict"),
            }
        }
        Ok(())
    }

    fn register_split_locations(
        &self,
        plan: &ResourceMutationPlan,
        resources: &[ResourceManagerResourceInfo],
    ) -> Result<(), &'static str> {
        let ResourceMutationOperation::Split { outputs } = &plan.operation else {
            return Ok(());
        };
        for output in outputs {
            let resource = resources
                .iter()
                .find(|resource| resource.resource_id == output.new_resource_id)
                .ok_or("resource.mutation.catalog_integrity")?;
            let location_key = resource
                .credential_absolute_path
                .replace('\\', "/")
                .to_lowercase();
            match self
                .store
                .location(output.new_resource_id)
                .map_err(|_| "resource.mutation.identity_store_unavailable")?
            {
                None => {
                    self.store
                        .register_location(
                            output.new_resource_id,
                            &location_key,
                            resource.credential_revision,
                            self.now_unix_ms,
                        )
                        .map_err(|_| "resource.mutation.identity_location_conflict")?;
                }
                Some(location) if location.location_key == location_key => {
                    if location.credential_revision != resource.credential_revision {
                        self.store
                            .touch_location(
                                output.new_resource_id,
                                &location_key,
                                resource.credential_revision,
                                self.now_unix_ms,
                            )
                            .map_err(|_| "resource.mutation.identity_location_conflict")?;
                    }
                }
                Some(_) => return Err("resource.mutation.identity_location_conflict"),
            }
        }
        Ok(())
    }

    fn finalize_identity_shape_records(
        &self,
        plan: &ResourceMutationPlan,
        resources: &[ResourceManagerResourceInfo],
    ) -> Result<(), &'static str> {
        match &plan.operation {
            ResourceMutationOperation::Split { .. } => {
                self.prepare_split_identities(plan, true)?;
                self.register_split_locations(plan, resources)
            }
            ResourceMutationOperation::Merge {
                source_placements, ..
            } => {
                for placement in source_placements {
                    let record = self
                        .store
                        .get(placement.source_resource_id)
                        .map_err(|_| "resource.mutation.identity_store_unavailable")?
                        .ok_or("resource.mutation.identity_retirement_conflict")?;
                    match record.state {
                        ResourceIdentityState::Active => {
                            self.store
                                .delete(
                                    placement.source_resource_id,
                                    record.revision,
                                    self.now_unix_ms,
                                )
                                .map_err(|_| "resource.mutation.identity_retirement_conflict")?;
                        }
                        ResourceIdentityState::Deleted => {}
                        ResourceIdentityState::Reserved | ResourceIdentityState::Abandoned => {
                            return Err("resource.mutation.identity_retirement_conflict");
                        }
                    }
                }
                Ok(())
            }
            ResourceMutationOperation::RemoveMissing
            | ResourceMutationOperation::Delete
            | ResourceMutationOperation::Reindex => Ok(()),
        }
    }

    fn commit_identity_shape_catalog(
        &self,
        current: &yichen_resource::ResourceManagerCatalogRecord,
        action: &ResourceMutationCatalogOwnerAction,
    ) -> Result<ResourceMutationOwnerReceipt, &'static str> {
        let plan = self
            .plan
            .as_ref()
            .filter(|plan| {
                plan.expected_catalog_revision == action.expected_catalog_revision
                    && plan.operation == action.operation
                    && plan.targets == action.targets
            })
            .ok_or("resource.mutation.plan_invalid")?;
        let recovering = resource_identity_mutation_marker_matches(plan)
            .map_err(|error| identity_file_error_code(error.kind()))?;
        self.validate_split_identity_allocations(plan, recovering)?;
        let target_ids = action
            .targets
            .iter()
            .map(|target| target.resource_id)
            .collect::<BTreeSet<_>>();
        let current_targets = current
            .resources
            .iter()
            .filter(|resource| target_ids.contains(&resource.resource_id))
            .cloned()
            .collect::<Vec<_>>();
        if current_targets.len() != target_ids.len() {
            return Err("resource.mutation.catalog_changed");
        }
        let file_outcome =
            apply_resource_identity_mutation_files(plan, &current_targets, self.now_unix_ms)
                .map_err(|error| identity_file_error_code(error.kind()))?;
        self.prepare_split_identities(plan, true)?;
        self.register_split_locations(plan, &file_outcome.replacement_resources)?;

        let mut resources = current
            .resources
            .iter()
            .filter(|resource| !target_ids.contains(&resource.resource_id))
            .cloned()
            .collect::<Vec<_>>();
        resources.extend(file_outcome.replacement_resources.iter().cloned());
        resources.sort_by(|left, right| left.entry_id.cmp(&right.entry_id));
        let scope = ResourceManagerScanScope {
            scan_scope_id: current.scope.scan_scope_id.clone(),
            root_display_name: current.scope.root_display_name.clone(),
            activated_at_unix_ms: current.scope.activated_at_unix_ms,
            generation: current
                .scope
                .generation
                .checked_add(1)
                .ok_or("resource.mutation.catalog_integrity")?,
        };
        let saved = self
            .store
            .save_catalog(
                &self.owner_id,
                action.expected_catalog_revision,
                &scope,
                &resources,
                self.now_unix_ms,
            )
            .map_err(|error| match error.kind() {
                ResourceIdentityErrorKind::RevisionConflict
                | ResourceIdentityErrorKind::CatalogConflict => "resource.mutation.catalog_changed",
                ResourceIdentityErrorKind::StorageUnavailable => {
                    "resource.mutation.catalog_storage_unavailable"
                }
                _ => "resource.mutation.catalog_integrity",
            })?;
        self.finalize_identity_shape_records(plan, &saved.resources)?;
        cleanup_resource_identity_mutation_files(&file_outcome)
            .map_err(|_| "resource.mutation.filesystem_cleanup_pending")?;
        Ok(owner_receipt(
            ResourceMutationOwnerDisposition::Applied,
            Some(saved.scope.generation),
            self.now_unix_ms,
        ))
    }
}

impl ResourceMutationOwnerPort for DesktopMutationOwnerPort {
    type Error = &'static str;

    fn apply_stage1_cas(
        &mut self,
        action: &ResourceMutationStage1OwnerAction,
    ) -> Result<ResourceMutationOwnerReceipt, Self::Error> {
        match action {
            ResourceMutationStage1OwnerAction::CancelRun {
                batch_id,
                expected_control_revision,
                ..
            } => {
                let cancellation_invocations = self
                    .store
                    .read_nonterminal_index_batch_llm_invocations(&self.owner_id, batch_id)
                    .map_err(|_| "resource.mutation.stage1_storage_unavailable")?;
                let request = ResourceManagerIndexControlRequest {
                    batch_id: batch_id.clone(),
                    expected_control_revision: *expected_control_revision,
                    action: ResourceManagerIndexControlAction::Cancel,
                };
                let receipt = match self.store.apply_structure_index_batch_control(
                    &self.owner_id,
                    &request,
                    self.now_unix_ms,
                ) {
                    Ok(result) => owner_receipt(
                        if result.disposition
                            == ResourceManagerIndexControlDisposition::AlreadyApplied
                        {
                            ResourceMutationOwnerDisposition::AlreadyApplied
                        } else {
                            ResourceMutationOwnerDisposition::Applied
                        },
                        Some(result.control.revision),
                        self.now_unix_ms,
                    ),
                    Err(error) if error.kind() == ResourceIdentityErrorKind::RevisionConflict => {
                        let current = self
                            .store
                            .read_index_batch_control(&self.owner_id, batch_id)
                            .map_err(|_| "resource.mutation.stage1_storage_unavailable")?
                            .ok_or("resource.mutation.stage1_subject_changed")?;
                        if current.revision == expected_control_revision.saturating_add(1)
                            && matches!(
                                current.state,
                                ResourceManagerIndexControlState::CancelRequested
                                    | ResourceManagerIndexControlState::Cancelled
                            )
                        {
                            owner_receipt(
                                ResourceMutationOwnerDisposition::AlreadyApplied,
                                Some(current.revision),
                                self.now_unix_ms,
                            )
                        } else {
                            return Err("resource.mutation.stage1_subject_changed");
                        }
                    }
                    Err(error) if error.invariant_code() == Some("resource.index_legacy_cancel_unconfirmed") => {
                        return Err("resource.index_legacy_cancel_unconfirmed");
                    }
                    Err(_) => return Err("resource.mutation.stage1_owner_failed"),
                };
                if let Ok(trace) = fresh_trace() {
                    let _ = cancel_index_batch_invocations(
                        self.workbench.clone(),
                        &self.owner_id,
                        &trace,
                        &cancellation_invocations,
                    );
                }
                let _ = self.manager.wake_index_worker();
                Ok(receipt)
            }
        }
    }

    fn apply_stage2_cas(
        &mut self,
        action: &ResourceMutationStage2OwnerAction,
    ) -> Result<ResourceMutationOwnerReceipt, Self::Error> {
        match action {
            ResourceMutationStage2OwnerAction::CancelSession {
                resource_id,
                session_id,
                item_id,
                expected_revision,
                source_fence_sha256,
                ..
            } => {
                let session_id = session_id.to_string();
                let before = self
                    .store
                    .load_stage2_session(
                        &self.owner_id,
                        session_id
                            .parse::<u64>()
                            .map_err(|_| "resource.mutation.stage2_subject_invalid")?,
                    )
                    .map_err(|_| "resource.mutation.stage2_storage_unavailable")?
                    .ok_or("resource.mutation.stage2_subject_changed")?;
                if before.resource_id != *resource_id
                    || before.item_id != *item_id
                    || yichen_resource::resource_control_plane_live::stage2_session_source_fence(
                        &before,
                    )
                    .map_err(|_| "resource.mutation.stage2_subject_changed")?
                        != *source_fence_sha256
                {
                    return Err("resource.mutation.stage2_subject_changed");
                }
                if before.revision != *expected_revision {
                    if before.revision > *expected_revision
                        && matches!(
                            before.state,
                            yichen_contracts::ResourceStage2SessionState::Cancelling
                                | yichen_contracts::ResourceStage2SessionState::Cancelled
                                | yichen_contracts::ResourceStage2SessionState::Frozen
                        )
                    {
                        return Ok(owner_receipt(
                            ResourceMutationOwnerDisposition::AlreadyApplied,
                            Some(before.revision),
                            self.now_unix_ms,
                        ));
                    }
                    return Err("resource.mutation.stage2_subject_changed");
                }
                let runtime = self
                    .manager
                    .stage2_direct_runtime(
                        &self.owner_id,
                        Arc::clone(&self.store),
                        self.workbench.clone(),
                    )
                    .map_err(|_| "resource.mutation.stage2_runtime_unavailable")?;
                runtime.request_cancellation_at_revision(
                    &self.owner_id,
                    &session_id,
                    *expected_revision,
                )?;
                let current = self
                    .store
                    .load_stage2_session(
                        &self.owner_id,
                        session_id
                            .parse::<u64>()
                            .map_err(|_| "resource.mutation.stage2_subject_invalid")?,
                    )
                    .map_err(|_| "resource.mutation.stage2_storage_unavailable")?
                    .ok_or("resource.mutation.stage2_subject_changed")?;
                runtime.schedule_until_terminal(self.owner_id.clone(), session_id)?;
                Ok(owner_receipt(
                    if current.revision == *expected_revision {
                        ResourceMutationOwnerDisposition::AlreadyApplied
                    } else {
                        ResourceMutationOwnerDisposition::Applied
                    },
                    Some(current.revision),
                    self.now_unix_ms,
                ))
            }
            ResourceMutationStage2OwnerAction::MarkReviewStale {
                review_id,
                session_id,
                expected_revision,
                source_fence_sha256,
                reason_code,
                ..
            } => {
                self.store
                    .mark_stage2_review_stale_at_revision(
                        &self.owner_id,
                        *session_id,
                        *expected_revision,
                        source_fence_sha256,
                        &self.owner_id,
                        reason_code,
                        None,
                        self.now_unix_ms,
                    )
                    .map_err(|_| "resource.mutation.stage2_review_changed")?;
                let header = self
                    .store
                    .load_resource_review_header(&self.owner_id, review_id)
                    .map_err(|_| "resource.mutation.stage2_storage_unavailable")?
                    .ok_or("resource.mutation.stage2_review_changed")?;
                Ok(owner_receipt(
                    ResourceMutationOwnerDisposition::Applied,
                    Some(header.revision),
                    self.now_unix_ms,
                ))
            }
        }
    }

    fn apply_stage3_cas(
        &mut self,
        action: &ResourceMutationStage3OwnerAction,
    ) -> Result<ResourceMutationOwnerReceipt, Self::Error> {
        match action {
            ResourceMutationStage3OwnerAction::CancelSession {
                resource_id,
                session_id,
                expected_revision,
                source_fence_sha256,
            } => {
                let before = self
                    .store
                    .load_stage3_session(&self.owner_id, session_id)
                    .map_err(|_| "resource.mutation.stage3_session_changed")?;
                if before.resource_id != *resource_id
                    || before.source.source_fence_sha256 != *source_fence_sha256
                {
                    return Err("resource.mutation.stage3_session_changed");
                }
                if before.revision != *expected_revision {
                    if before.revision > *expected_revision
                        && matches!(
                            before.state,
                            yichen_contracts::ResourceStage3SessionState::Cancelled
                                | yichen_contracts::ResourceStage3SessionState::Stale
                        )
                    {
                        return Ok(owner_receipt(
                            ResourceMutationOwnerDisposition::AlreadyApplied,
                            Some(before.revision),
                            self.now_unix_ms,
                        ));
                    }
                    return Err("resource.mutation.stage3_session_changed");
                }
                let service = Stage3KnowledgeBaseService::new(self.store.as_ref().clone());
                let session = service
                    .cancel_session(
                        &self.owner_id,
                        session_id,
                        *expected_revision,
                        self.now_unix_ms,
                    )
                    .map_err(|_| "resource.mutation.stage3_session_changed")?;
                self.manager
                    .wait_for_stage3_session_idle_for_mutation(&self.owner_id, session_id)?;
                cancel_stage3_workbench_lanes(
                    &self.manager,
                    &self.workbench,
                    &self.owner_id,
                    session_id,
                );
                Ok(owner_receipt(
                    ResourceMutationOwnerDisposition::Applied,
                    Some(session.revision),
                    self.now_unix_ms,
                ))
            }
            ResourceMutationStage3OwnerAction::MarkReviewStale {
                review_id,
                expected_revision,
                source_fence_sha256,
                reason_code,
                ..
            } => {
                let header = self
                    .store
                    .mark_stage3_review_stale_at_revision(
                        &self.owner_id,
                        review_id,
                        *expected_revision,
                        source_fence_sha256,
                        &self.owner_id,
                        reason_code,
                        None,
                        self.now_unix_ms,
                    )
                    .map_err(|_| "resource.mutation.stage3_review_changed")?;
                Ok(owner_receipt(
                    ResourceMutationOwnerDisposition::Applied,
                    Some(header.revision),
                    self.now_unix_ms,
                ))
            }
            ResourceMutationStage3OwnerAction::RetireActiveCorpus {
                resource_id,
                corpus_id,
                corpus_version,
                session_id,
                source_fence_sha256,
            } => {
                let active_sources = self
                    .store
                    .list_stage3_active_corpus_sources(&self.owner_id, None)
                    .map_err(|_| "resource.mutation.stage3_storage_unavailable")?;
                let active_identities = active_sources
                    .iter()
                    .map(|source| {
                        (
                            source.resource_id,
                            source.corpus_id.as_str(),
                            source.corpus_version,
                            source.session.session_id.as_str(),
                            source.source_fence_sha256.as_str(),
                        )
                    })
                    .collect::<Vec<_>>();
                let source = match classify_stage3_corpus_retirement(
                    &active_identities,
                    *resource_id,
                    corpus_id,
                    *corpus_version,
                    session_id,
                    source_fence_sha256,
                ) {
                    Stage3CorpusRetirementLookup::Exact(index) => &active_sources[index],
                    // Absence is idempotent only when the target resource has no
                    // active head. A different head means publication won the
                    // race after planning; committing the catalog mutation
                    // would otherwise leave a queryable replacement behind.
                    Stage3CorpusRetirementLookup::Absent => {
                        return Ok(owner_receipt(
                            ResourceMutationOwnerDisposition::AlreadyApplied,
                            Some(*corpus_version),
                            self.now_unix_ms,
                        ));
                    }
                    Stage3CorpusRetirementLookup::Replaced => {
                        return Err("resource.mutation.stage3_corpus_changed");
                    }
                };
                if !self
                    .store
                    .retire_stage3_test_corpus_head(source)
                    .map_err(|_| "resource.mutation.stage3_corpus_changed")?
                {
                    return Err("resource.mutation.stage3_corpus_changed");
                }
                Ok(owner_receipt(
                    ResourceMutationOwnerDisposition::Applied,
                    Some(*corpus_version),
                    self.now_unix_ms,
                ))
            }
        }
    }

    fn commit_catalog_cas(
        &mut self,
        action: &ResourceMutationCatalogOwnerAction,
    ) -> Result<ResourceMutationOwnerReceipt, Self::Error> {
        let current = self
            .store
            .load_catalog(&self.owner_id)
            .map_err(|_| "resource.mutation.catalog_storage_unavailable")?
            .ok_or("resource.mutation.catalog_changed")?;
        if current.scope.generation != action.expected_catalog_revision {
            return Err("resource.mutation.catalog_changed");
        }
        for target in &action.targets {
            let resource = current
                .resources
                .iter()
                .find(|resource| resource.resource_id == target.resource_id)
                .ok_or("resource.mutation.catalog_changed")?;
            if resource.record_revision != target.expected_resource_revision
                || catalog_resource_source_fence(resource)
                    .map_err(|_| "resource.mutation.catalog_integrity")?
                    != target.expected_source_fence_sha256
            {
                return Err("resource.mutation.catalog_changed");
            }
        }

        if matches!(
            &action.operation,
            ResourceMutationOperation::Split { .. } | ResourceMutationOperation::Merge { .. }
        ) {
            return self.commit_identity_shape_catalog(&current, action);
        }

        let target_ids = action
            .targets
            .iter()
            .map(|target| target.resource_id)
            .collect::<BTreeSet<_>>();
        let mut resources = current.resources.clone();
        match &action.operation {
            ResourceMutationOperation::RemoveMissing => {
                if resources.iter().any(|resource| {
                    target_ids.contains(&resource.resource_id)
                        && (!resource
                            .source_issue
                            .is_some_and(|issue| issue.is_missing())
                            || !resource_manager_source_is_missing(resource))
                }) {
                    return Err("resource.mutation.remove_missing_source_restored");
                }
                resources.retain(|resource| !target_ids.contains(&resource.resource_id));
            }
            ResourceMutationOperation::Delete => {
                resources.retain(|resource| !target_ids.contains(&resource.resource_id));
            }
            ResourceMutationOperation::Reindex => {
                for resource in resources
                    .iter_mut()
                    .filter(|resource| target_ids.contains(&resource.resource_id))
                {
                    if resource.status == ResourceManagerIndexStatus::Unavailable {
                        return Err("resource.mutation.reindex_source_unavailable");
                    }
                    resource.record_revision = resource
                        .record_revision
                        .checked_add(1)
                        .ok_or("resource.mutation.catalog_integrity")?;
                    resource.status = ResourceManagerIndexStatus::UpdatePending;
                    resource.update_detected = Some(true);
                    resource.index_execution = ResourceManagerIndexExecution {
                        last_feedback_code: Some("resource.reindex_pending".to_owned()),
                        ..Default::default()
                    };
                    resource
                        .validate()
                        .map_err(|_| "resource.mutation.catalog_integrity")?;
                }
            }
            ResourceMutationOperation::Split { .. } | ResourceMutationOperation::Merge { .. } => {
                unreachable!("identity shape mutations returned above")
            }
        }
        let scope = ResourceManagerScanScope {
            scan_scope_id: current.scope.scan_scope_id,
            root_display_name: current.scope.root_display_name,
            activated_at_unix_ms: current.scope.activated_at_unix_ms,
            generation: current
                .scope
                .generation
                .checked_add(1)
                .ok_or("resource.mutation.catalog_integrity")?,
        };
        let saved = self
            .store
            .save_catalog(
                &self.owner_id,
                action.expected_catalog_revision,
                &scope,
                &resources,
                self.now_unix_ms,
            )
            .map_err(|error| match error.kind() {
                ResourceIdentityErrorKind::RevisionConflict
                | ResourceIdentityErrorKind::CatalogConflict => "resource.mutation.catalog_changed",
                ResourceIdentityErrorKind::StorageUnavailable => {
                    "resource.mutation.catalog_storage_unavailable"
                }
                _ => "resource.mutation.catalog_integrity",
            })?;
        Ok(owner_receipt(
            ResourceMutationOwnerDisposition::Applied,
            Some(saved.scope.generation),
            self.now_unix_ms,
        ))
    }
}

fn owner_receipt(
    disposition: ResourceMutationOwnerDisposition,
    resulting_revision: Option<u64>,
    applied_at_unix_ms: u64,
) -> ResourceMutationOwnerReceipt {
    ResourceMutationOwnerReceipt {
        disposition,
        resulting_revision,
        applied_at_unix_ms,
    }
}

fn outcome_from_execution_error(
    plan: &ResourceMutationPlan,
    error: ResourceMutationExecutionError<&'static str>,
) -> ResourceMutationExecutionOutcome {
    match error {
        ResourceMutationExecutionError::Owner {
            sequence,
            completed,
            source,
        } => stopped_outcome(plan, completed, Some(sequence), source),
        ResourceMutationExecutionError::InvalidReceipt {
            sequence,
            completed,
        } => stopped_outcome(
            plan,
            completed,
            Some(sequence),
            "resource.mutation.owner_receipt_invalid",
        ),
        ResourceMutationExecutionError::Blocked(_) => {
            stopped_outcome(plan, Vec::new(), None, "resource.mutation.blocked")
        }
        ResourceMutationExecutionError::InvalidPlan(_) => {
            stopped_outcome(plan, Vec::new(), None, "resource.mutation.plan_invalid")
        }
    }
}

fn release_reserved_resource_ids(
    store: &PostgresResourceIdentityStore,
    resource_ids: &[u64],
    now_unix_ms: u64,
) {
    for resource_id in resource_ids {
        let Ok(Some(record)) = store.get(*resource_id) else {
            continue;
        };
        if record.state == ResourceIdentityState::Reserved {
            let _ = store.abandon(record.resource_id, record.revision, now_unix_ms);
        }
    }
}

fn release_retired_mutation_plans(retired: Vec<CachedResourceMutationPlan>, now_unix_ms: u64) {
    for entry in retired {
        if !entry.execution_attempted {
            release_reserved_resource_ids(
                entry.store.as_ref(),
                &entry.reserved_resource_ids,
                now_unix_ms,
            );
        }
    }
}

fn mutation_plan_preview(
    plan: &ResourceMutationPlan,
    expires_at_unix_ms: u64,
) -> ResourceManagerMutationPlanPreview {
    let impacts = plan
        .affected_resources
        .iter()
        .map(|impact| {
            let mut stage1_subject_count = 0_u32;
            let mut stage2_subject_count = 0_u32;
            let mut stage3_subject_count = 0_u32;
            for subject in &impact.subjects {
                match subject {
                    ResourceMutationAffectedSubject::Stage1Run { .. }
                    | ResourceMutationAffectedSubject::Stage1Review { .. } => {
                        stage1_subject_count = stage1_subject_count.saturating_add(1);
                    }
                    ResourceMutationAffectedSubject::Stage2Session { .. }
                    | ResourceMutationAffectedSubject::Stage2Review { .. }
                    | ResourceMutationAffectedSubject::Stage2Publication { .. } => {
                        stage2_subject_count = stage2_subject_count.saturating_add(1);
                    }
                    ResourceMutationAffectedSubject::Stage3Session { .. }
                    | ResourceMutationAffectedSubject::Stage3Review { .. }
                    | ResourceMutationAffectedSubject::Stage3ActiveCorpus { .. } => {
                        stage3_subject_count = stage3_subject_count.saturating_add(1);
                    }
                }
            }
            ResourceManagerMutationImpactSummary {
                resource_id: impact.resource_id,
                package_name: impact.identity.package_name.clone(),
                resource_revision: impact.observed_resource_revision,
                item_count: u32::try_from(impact.identity.items.len()).unwrap_or(u32::MAX),
                stage1_subject_count,
                stage2_subject_count,
                stage3_subject_count,
            }
        })
        .collect();
    ResourceManagerMutationPlanPreview {
        plan_sha256: plan.plan_sha256.clone(),
        operation: plan.operation.clone(),
        impacts,
        blockers: plan.blockers.clone(),
        executable: plan.executable(),
        expires_at_unix_ms,
    }
}

fn mutation_execution_result(
    outcome: ResourceMutationExecutionOutcome,
) -> ResourceManagerMutationExecutionResult {
    ResourceManagerMutationExecutionResult {
        plan_sha256: outcome.plan_sha256,
        completed: outcome.completed,
        applied_step_count: u32::try_from(outcome.receipts.len()).unwrap_or(u32::MAX),
        stopped_at_sequence: outcome.stopped_at_sequence,
        error_code: outcome.error_code,
    }
}

fn stopped_outcome(
    plan: &ResourceMutationPlan,
    receipts: Vec<yichen_contracts::ResourceMutationStepReceipt>,
    stopped_at_sequence: Option<u32>,
    error_code: &'static str,
) -> ResourceMutationExecutionOutcome {
    ResourceMutationExecutionOutcome {
        plan_id: plan.plan_id.clone(),
        plan_revision: plan.plan_revision,
        plan_sha256: plan.plan_sha256.clone(),
        completed: false,
        receipts,
        stopped_at_action: stopped_at_sequence.and_then(|sequence| {
            plan.steps
                .iter()
                .find(|step| step.sequence == sequence)
                .map(|step| step.action.clone())
        }),
        stopped_at_sequence,
        error_code: Some(error_code.to_owned()),
    }
}

fn projection_error_code(error: ResourceControlPlaneError) -> &'static str {
    match error.kind() {
        ResourceControlPlaneErrorKind::InvalidInput => "resource.mutation.request_invalid",
        ResourceControlPlaneErrorKind::RevisionConflict => "resource.mutation.source_changed",
        ResourceControlPlaneErrorKind::StorageUnavailable => {
            "resource.mutation.storage_unavailable"
        }
        ResourceControlPlaneErrorKind::StorageIntegrity => "resource.mutation.storage_integrity",
    }
}

const fn identity_file_error_code(kind: ResourceIdentityMutationFileErrorKind) -> &'static str {
    match kind {
        ResourceIdentityMutationFileErrorKind::InvalidPlan => "resource.mutation.plan_invalid",
        ResourceIdentityMutationFileErrorKind::SourceChanged => {
            "resource.mutation.filesystem_source_changed"
        }
        ResourceIdentityMutationFileErrorKind::Conflict => "resource.mutation.filesystem_conflict",
        ResourceIdentityMutationFileErrorKind::Io => "resource.mutation.filesystem_unavailable",
        ResourceIdentityMutationFileErrorKind::Integrity => {
            "resource.mutation.filesystem_integrity"
        }
    }
}

fn mutation_boundary_failure<T>(
    trace: yichen_contracts::TraceContext,
    command_id: String,
    error: &'static str,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let (category, retryability) = match error {
        "resource.mutation.request_invalid" | "resource.mutation.execute_request_invalid" => {
            (ErrorCategory::Validation, Retryability::Never)
        }
        "resource.mutation.catalog_changed"
        | "resource.mutation.resource_missing"
        | "resource.mutation.source_changed"
        | "resource.mutation.plan_missing_or_expired"
        | "resource.mutation.manager_busy" => {
            (ErrorCategory::Conflict, Retryability::AfterCondition)
        }
        "resource.mutation.plan_invalid" | "resource.mutation.storage_integrity" => {
            (ErrorCategory::Integrity, Retryability::Never)
        }
        _ => (
            ErrorCategory::DependencyUnavailable,
            Retryability::AfterCondition,
        ),
    };
    failed(trace, command_id, error, category, retryability)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_names_are_stable_and_distinct() {
        assert_eq!(
            RESOURCE_MANAGER_MUTATION_PLAN_COMMAND,
            "resource.manager_mutation_plan"
        );
        assert_eq!(
            RESOURCE_MANAGER_MUTATION_EXECUTE_COMMAND,
            "resource.manager_mutation_execute"
        );
        assert_ne!(
            RESOURCE_MANAGER_MUTATION_PLAN_COMMAND,
            RESOURCE_MANAGER_MUTATION_EXECUTE_COMMAND
        );
    }

    #[test]
    fn stage3_retirement_distinguishes_absent_exact_and_replaced_heads() {
        let old_fence = "a".repeat(64);
        let new_fence = "b".repeat(64);
        let old = [(7, "corpus-7", 1, "session-old", old_fence.as_str())];
        let replacement = [(7, "corpus-7", 2, "session-new", new_fence.as_str())];

        assert_eq!(
            classify_stage3_corpus_retirement(&old, 7, "corpus-7", 1, "session-old", &old_fence,),
            Stage3CorpusRetirementLookup::Exact(0)
        );
        assert_eq!(
            classify_stage3_corpus_retirement(
                &replacement,
                7,
                "corpus-7",
                1,
                "session-old",
                &old_fence,
            ),
            Stage3CorpusRetirementLookup::Replaced
        );
        assert_eq!(
            classify_stage3_corpus_retirement(
                &replacement,
                8,
                "corpus-8",
                1,
                "session-old",
                &old_fence,
            ),
            Stage3CorpusRetirementLookup::Absent
        );
    }

    #[test]
    fn stopped_outcome_keeps_the_exact_owner_action() {
        let action = yichen_contracts::ResourceMutationOwnerAction::Catalog(
            ResourceMutationCatalogOwnerAction {
                operation: ResourceMutationOperation::Delete,
                expected_catalog_revision: 3,
                targets: vec![yichen_contracts::ResourceMutationTarget {
                    resource_id: 7,
                    expected_resource_revision: 2,
                    expected_source_fence_sha256: "a".repeat(64),
                }],
            },
        );
        let plan = ResourceMutationPlan {
            plan_id: "plan-1".to_owned(),
            plan_revision: 1,
            owner_id: "owner-1".to_owned(),
            operation: ResourceMutationOperation::Delete,
            expected_catalog_revision: 3,
            targets: Vec::new(),
            affected_resources: Vec::new(),
            blockers: Vec::new(),
            steps: vec![yichen_contracts::ResourceMutationPlanStep {
                sequence: 1,
                action: action.clone(),
            }],
            planned_at_unix_ms: 1,
            plan_sha256: "b".repeat(64),
        };

        let outcome = stopped_outcome(&plan, Vec::new(), Some(1), "resource.mutation.test_failure");
        assert_eq!(outcome.stopped_at_sequence, Some(1));
        assert_eq!(outcome.stopped_at_action, Some(action));
        assert_eq!(
            outcome.error_code.as_deref(),
            Some("resource.mutation.test_failure")
        );
    }
}
