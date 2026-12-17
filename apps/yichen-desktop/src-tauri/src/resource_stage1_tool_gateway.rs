//! Private host-side dispatch for the fixed Stage 1 resource-index tools.
//!
//! The Workbench only sends a model-visible `ResourceStage1ToolRequest`. This
//! module owns the protected context for one already-authorized public run and
//! attaches it after checking the run and tool identity. It must only be
//! registered as an exact managed-sidecar background handler; no caller may
//! use it as a general desktop tool gateway.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    LlmWorkbenchToolExecutionAuthority, RESOURCE_STAGE1_MAX_CANDIDATES_PER_WRITE,
    RESOURCE_STAGE1_MAX_REFERENCE_ITEMS, RESOURCE_STRUCTURE_TASK_ENGINE_ID, ResourceStage1BoundaryReadAction,
    ResourceStage1BoundaryState, ResourceStage1BoundaryWriteAction, ResourceStage1CandidateDraft,
    ResourceStage1CandidateValue, ResourceStage1FactCompleteness, ResourceStage1FactSource,
    ResourceStage1FactSourceKind, ResourceStage1FactState, ResourceStage1FactWriteAction,
    ResourceStage1PendingResourceRelation, ResourceStage1PendingResourceTargetKind,
    ResourceStage1PendingResourceVersionState, ResourceStage1RunBindingState,
    ResourceStage1ToolAction, ResourceStage1ToolContext, ResourceStage1ToolName,
    ResourceStage1ToolRequest, ResourceStage1ToolResult, ResourceStage1ToolResultDisposition,
    ResourceStage1ToolValidationIssue, ResourceStage1TrustedToolCall, SidecarHostRequest,
    pdi_relay_canonical_sha256,
};
use yichen_resource::resource_boundary_index::{
    ResourceBoundaryEntryKind, ResourceBoundaryShallowEntry,
    ResourceStage1BoundarySnapshot as ScannedStage1BoundarySnapshot,
    scan_resource_boundary_stage1_snapshot, verify_resource_boundary_stage1_preview_fence,
};
use yichen_resource::stage1_direct::{Stage1DirectToolService, Stage1PendingRepository};
use yichen_resource::{
    PostgresResourceIdentityStore, ResourceIdentityError, ResourceIdentityErrorKind,
};

pub(crate) const RESOURCE_STAGE1_HOST_TOOL_OPERATION: &str = "resource.stage1.tool";
pub(crate) const LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION: &str =
    "llm.workbench.tool_packages.call";

const INVALID_OPERATION: &str = "resource.stage1_host.invalid_operation";
const INVALID_REQUEST: &str = "resource.stage1_host.invalid_request";
const RUN_MISMATCH: &str = "resource.stage1_host.run_mismatch";
const TOOL_MISMATCH: &str = "resource.stage1_host.tool_mismatch";
const STAGE_MISMATCH: &str = "resource.stage1_host.stage_mismatch";
const STORAGE_REJECTED: &str = "resource.stage1_host.storage_rejected";
const STORAGE_UNAVAILABLE: &str = "resource.stage1_host.storage_unavailable";
const SERIALIZATION_FAILED: &str = "resource.stage1_host.serialization_failed";
const CLOCK_UNAVAILABLE: &str = "resource.stage1_host.clock_unavailable";
const BOUNDARY_INVALID_PATH: &str = "resource.stage1.boundary.invalid_relative_path";
const BOUNDARY_PATH_NOT_FOUND: &str = "resource.stage1.boundary.path_not_found";
const BOUNDARY_PATH_NOT_DIRECTORY: &str = "resource.stage1.boundary.path_not_directory";
const BOUNDARY_SELECTION_EMPTY: &str = "resource.stage1.boundary.selection_empty";
const BOUNDARY_SELECTION_DUPLICATE: &str = "resource.stage1.boundary.selection_duplicate";
const BOUNDARY_SELECTION_OVERLAP: &str = "resource.stage1.boundary.selection_parent_child_overlap";
const BOUNDARY_SELECTION_LIMIT: &str = "resource.stage1.boundary.selection_exceeds_internal_limit";
const BOUNDARY_SOURCE_CHANGED: &str = "resource.stage1.boundary.source_changed";
const BOUNDARY_DRAFT_CONFLICT: &str = "resource.stage1.boundary.draft_conflict";
const BOUNDARY_PAGE_INVALID: &str = "resource.stage1.boundary.page_invalid";
const RESOURCE_STRUCTURE_HOST_ROUTE_PREFIX: &str = "llm-workbench-resource-structure:";
const RESOURCE_STRUCTURE_PACKAGE_ID: &str = "resource_index.structure";
const RESOURCE_STRUCTURE_PACKAGE_VERSION: u64 = 1;
const RESOURCE_STRUCTURE_PACKAGE_DIGEST: &str =
    "69c14243e124c37384cbb57a364304a3f02a75982274d742ecb783bf4d66b63d";
const RESOURCE_STRUCTURE_MAX_TOOL_TIMEOUT_MS: u64 = 3_600_000;
const RESOURCE_STRUCTURE_TOOL_DEADLINE_EXCEEDED: &str = "resource.structure.tool_deadline_exceeded";

const BUSINESS_DIRECTORY_PAGE_SIZE: usize = 30;
const BUSINESS_STRUCTURE_MAX_ITEMS: usize = 4_095;

fn stage1_tool_debug(event: &str, detail: impl std::fmt::Debug) {
    if std::env::var_os("YICHEN_RESOURCE_INDEX_DEBUG").is_some() {
        eprintln!("[resource-stage1-tool] {event}: {detail:?}");
    }
}

/// Host-only scanner inputs for a single direct Stage 1 resource. These are
/// installed by the executor/runtime, never serialized into the Workbench
/// prompt or exposed through the model tool contract.
#[derive(Clone)]
pub(crate) struct ResourceStage1BoundaryScanContext {
    pub package_root: PathBuf,
    pub ignored_root_entry_names: Vec<String>,
    /// Host-only parent-batch authority. Tool arguments cannot enable this.
    pub allow_empty_structure: bool,
}

/// The exact protected context was created by the resource runtime for one
/// public Workbench run. It stays in Rust memory and is never serialized into
/// a prompt, a public run API payload, or a host response.
#[derive(Clone)]
pub(crate) struct ResourceStage1HostToolDispatcher {
    store: Arc<PostgresResourceIdentityStore>,
    context: Option<ResourceStage1ToolContext>,
    boundary_scan: ResourceStage1BoundaryScanContext,
    structure_directory_snapshots:
        Arc<Mutex<BTreeMap<(String, String), Arc<ScannedStage1BoundarySnapshot>>>>,
    structure_dispatch: Arc<Mutex<ResourceStructureDispatch>>,
}

#[derive(Default)]
struct ResourceStructureDispatch {
    task: Option<ResourceStructureDispatchTask>,
    attempt_receipts: BTreeMap<String, ResourceStructureAttemptReceipt>,
}

#[derive(PartialEq, Eq)]
struct ResourceStructureDispatchTask {
    public_execution_ref: String,
    execution_id: String,
    current_owner_epoch: String,
}

struct ResourceStructureAttemptReceipt {
    idempotency_key: String,
    handler_ref: String,
    execution_id: String,
    generation: u64,
    step_id: String,
    controller_request_sha256: String,
    execute_request_sha256: String,
    response: Value,
}

enum ResourceStage1HostDispatchCall {
    Trusted(ResourceStage1TrustedToolCall),
    BusinessBoundary {
        context: ResourceStage1ToolContext,
        action: ResourceStage1BusinessBoundaryAction,
    },
}

enum ResourceStage1BusinessBoundaryAction {
    ReadDirectory { relative_path: String },
    ReadDirectoryFullPage { relative_path: String, page: u32 },
    CompleteStructure { selected_paths: Vec<String> },
}

impl ResourceStage1HostToolDispatcher {
    /// Builds a dispatcher for one exact public Workbench run.
    ///
    /// A malformed protected context is rejected before a sidecar route can be
    /// registered, rather than being deferred to a model-originated request.
    pub(crate) fn new(
        store: Arc<PostgresResourceIdentityStore>,
        context: ResourceStage1ToolContext,
        boundary_scan: ResourceStage1BoundaryScanContext,
    ) -> Result<Self, &'static str> {
        context.validate().map_err(|_| INVALID_REQUEST)?;
        Ok(Self {
            store,
            context: Some(context),
            boundary_scan,
            structure_directory_snapshots: Arc::new(Mutex::new(BTreeMap::new())),
            structure_dispatch: Arc::default(),
        })
    }

    /// Builds the restart-safe dispatcher used after `llm.run.get|cancel`
    /// rebinds a durable private Workbench context to the current host route.
    pub(crate) fn recoverable(
        store: Arc<PostgresResourceIdentityStore>,
        boundary_scan: ResourceStage1BoundaryScanContext,
    ) -> Self {
        Self {
            store,
            context: None,
            boundary_scan,
            structure_directory_snapshots: Arc::new(Mutex::new(BTreeMap::new())),
            structure_dispatch: Arc::default(),
        }
    }

    /// Dispatches a sidecar host request using the local clock.
    pub(crate) fn dispatch(&self, host_request: &SidecarHostRequest) -> Result<Value, String> {
        self.dispatch_with_clock(host_request, &mut || {
            crate::ipc::unix_time_ms().map_err(|_| CLOCK_UNAVAILABLE.to_owned())
        })
    }

    /// Dispatches the exact Workbench V2 resource-structure package route.
    /// No protected context, owner, or host capability is accepted from the
    /// Workbench payload; all domain authority comes from this dispatcher.
    pub(crate) fn dispatch_structure_task(
        &self,
        host_request: &SidecarHostRequest,
    ) -> Result<Value, String> {
        let now_unix_ms = crate::ipc::unix_time_ms().map_err(|_| CLOCK_UNAVAILABLE.to_owned())?;
        self.dispatch_structure_task_at(host_request, now_unix_ms, &mut || {
            crate::ipc::unix_time_ms().map_err(|_| CLOCK_UNAVAILABLE.to_owned())
        })
    }

    fn dispatch_structure_task_at(
        &self,
        host_request: &SidecarHostRequest,
        now_unix_ms: u64,
        clock: &mut impl FnMut() -> Result<u64, String>,
    ) -> Result<Value, String> {
        let context = self
            .context
            .as_ref()
            .ok_or_else(|| INVALID_REQUEST.to_owned())?;
        if now_unix_ms >= context.expires_at_unix_ms {
            return Err(STORAGE_REJECTED.to_owned());
        }
        let payload = ResourceStructureHostAttemptPayload::deserialize(&host_request.payload)
            .map_err(|_| INVALID_REQUEST.to_owned())?;
        validate_resource_structure_host_attempt(host_request, context, &payload)?;

        let deadline_unix_ms = now_unix_ms
            .saturating_add(payload.request.timeout_ms)
            .min(context.expires_at_unix_ms);
        let mut deadline_clock = || {
            let now = clock()?;
            if now >= deadline_unix_ms {
                return Err(RESOURCE_STRUCTURE_TOOL_DEADLINE_EXCEEDED.to_owned());
            }
            Ok(now)
        };
        let mut dispatch = self
            .structure_dispatch
            .lock()
            .map_err(|_| STORAGE_UNAVAILABLE.to_owned())?;
        let now_unix_ms = deadline_clock()?;
        let task = ResourceStructureDispatchTask {
            public_execution_ref: payload.public_execution_ref.clone(),
            execution_id: payload.request.execution_id.clone(),
            current_owner_epoch: payload.request.current_owner_epoch.clone(),
        };
        if dispatch.task.as_ref().is_some_and(|bound| bound != &task) {
            return Err(INVALID_REQUEST.to_owned());
        }
        self.store
            .bind_resource_structure_task_execution(
                &context.owner_id,
                &payload.external_task_ref,
                &payload.public_execution_ref,
                now_unix_ms,
            )
            .map_err(|error| map_business_storage_error(error, "bind_task_execution"))?;
        // Only the registered live Workbench route can supply the epoch. It
        // fences continuity within this dispatcher, not standalone authority.
        dispatch.task.get_or_insert(task);

        let receipt_key = payload.request.attempt_ref.clone();
        let receipt = dispatch.attempt_receipts.get(&receipt_key);
        if payload.request.operation != ResourceStructureAttemptOperation::Execute {
            return match receipt {
                Some(receipt) if resource_structure_attempt_matches(receipt, &payload.request) => {
                    Ok(receipt.response.clone())
                }
                Some(_) => Err(INVALID_REQUEST.to_owned()),
                None => Ok(serde_json::json!({"state": "absent"})),
            };
        }

        if let Some(receipt) = receipt {
            if !resource_structure_attempt_matches(receipt, &payload.request)
                || receipt.execute_request_sha256 != payload.request.request_sha256
            {
                return Err(INVALID_REQUEST.to_owned());
            }
            return Ok(receipt.response.clone());
        }
        let action = resource_structure_action_from_request(&payload.request)?;
        let business = match self.execute_business_boundary_action(
            context.clone(),
            action,
            now_unix_ms,
            &mut deadline_clock,
        ) {
            Ok(result) => resource_structure_success_response(result),
            Err(error) => resource_structure_error_response(&error),
        };
        let completed = serde_json::json!({
            "state": "completed",
            "response": business,
            "attachments": [],
        });
        dispatch.attempt_receipts.insert(
            receipt_key,
            ResourceStructureAttemptReceipt {
                idempotency_key: payload.request.idempotency_key,
                handler_ref: payload.request.handler_ref,
                execution_id: payload.request.execution_id,
                generation: payload.request.generation,
                step_id: payload.request.step_id,
                controller_request_sha256: payload.request.controller_request_sha256,
                execute_request_sha256: payload.request.request_sha256,
                response: completed.clone(),
            },
        );
        Ok(completed)
    }

    /// Same as [`Self::dispatch`], with an injected clock for deterministic
    /// adapter tests. The model never controls this value.
    #[allow(dead_code)]
    pub(crate) fn dispatch_at(
        &self,
        host_request: &SidecarHostRequest,
        now_unix_ms: u64,
    ) -> Result<Value, String> {
        self.dispatch_with_clock(host_request, &mut || Ok(now_unix_ms))
    }

    fn dispatch_with_clock(
        &self,
        host_request: &SidecarHostRequest,
        clock: &mut impl FnMut() -> Result<u64, String>,
    ) -> Result<Value, String> {
        let now_unix_ms = clock()?;
        let call = if host_request.operation == LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION {
            trusted_package_tool_call_from_host_request(
                self.context.as_ref(),
                host_request,
                now_unix_ms,
            )
            .map_err(|error| {
                stage1_tool_debug("trusted_request_rejected", error);
                error.to_owned()
            })?
        } else {
            ResourceStage1HostDispatchCall::Trusted(
                trusted_call_from_host_request(self.context.as_ref(), host_request).map_err(
                    |error| {
                        stage1_tool_debug("trusted_request_rejected", error);
                        error.to_owned()
                    },
                )?,
            )
        };
        match call {
            ResourceStage1HostDispatchCall::Trusted(call) => {
                self.execute_trusted_tool_call(call, now_unix_ms, clock)
            }
            ResourceStage1HostDispatchCall::BusinessBoundary { context, action } => {
                self.execute_business_boundary_action(context, action, now_unix_ms, clock)
            }
        }
    }

    fn execute_business_boundary_action(
        &self,
        context: ResourceStage1ToolContext,
        action: ResourceStage1BusinessBoundaryAction,
        now_unix_ms: u64,
        clock: &mut impl FnMut() -> Result<u64, String>,
    ) -> Result<Value, String> {
        if context.stage != yichen_contracts::ResourceStage1RunBindingStage::Boundary {
            return Err(STAGE_MISMATCH.to_owned());
        }
        match action {
            ResourceStage1BusinessBoundaryAction::ReadDirectory { relative_path } => {
                self.read_business_directory(&context, &relative_path, None)
            }
            ResourceStage1BusinessBoundaryAction::ReadDirectoryFullPage {
                relative_path,
                page,
            } => self.read_business_directory(&context, &relative_path, Some(page)),
            ResourceStage1BusinessBoundaryAction::CompleteStructure { selected_paths } => {
                self.complete_business_structure(&context, &selected_paths, now_unix_ms, clock)
            }
        }
    }

    fn read_business_directory(
        &self,
        context: &ResourceStage1ToolContext,
        relative_path: &str,
        page: Option<u32>,
    ) -> Result<Value, String> {
        validate_business_relative_path(relative_path, true)?;
        let cache_key = (context.public_run_id.clone(), relative_path.to_owned());
        let cached = self
            .structure_directory_snapshots
            .lock()
            .map_err(|_| STORAGE_UNAVAILABLE.to_owned())?
            .get(&cache_key)
            .cloned();
        if let Some(scan) = cached {
            self.verify_business_source_fence(context)?;
            return business_directory_result(&scan, page);
        }
        let scan = if relative_path == "." {
            let root = self.scan_business_directory(".")?;
            if root.preview.source_fence_sha256 != context.source_fence_sha256 {
                return Err(BOUNDARY_SOURCE_CHANGED.to_owned());
            }
            root
        } else {
            self.verify_business_source_fence(context)?;
            let scan = self.scan_business_directory(relative_path)?;
            self.verify_business_source_fence(context)?;
            scan
        };
        let scan = Arc::new(scan);
        self.structure_directory_snapshots
            .lock()
            .map_err(|_| STORAGE_UNAVAILABLE.to_owned())?
            .entry(cache_key)
            .or_insert_with(|| Arc::clone(&scan));
        business_directory_result(&scan, page)
    }

    fn complete_business_structure(
        &self,
        context: &ResourceStage1ToolContext,
        selected_paths: &[String],
        now_unix_ms: u64,
        clock: &mut impl FnMut() -> Result<u64, String>,
    ) -> Result<Value, String> {
        validate_business_selected_paths(selected_paths, self.boundary_scan.allow_empty_structure)?;
        let mut selected_paths = selected_paths.to_vec();
        selected_paths.sort();
        self.verify_business_source_fence(context)?;
        let snapshot = self.load_business_tool_snapshot(context)?;
        let root_snapshot_id = snapshot
            .boundary_context
            .get("snapshot_id")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| STORAGE_REJECTED.to_owned())?
            .to_owned();
        let draft_revision = snapshot.binding.semantic_revision;
        if matches!(
            snapshot.binding.state,
            ResourceStage1RunBindingState::AgentFinalized
                | ResourceStage1RunBindingState::Confirmed
        ) {
            let replayed =
                completed_business_structure_replay(&snapshot, &selected_paths, draft_revision)?;
            self.verify_business_source_fence(context)?;
            return Ok(replayed);
        }
        let mut directory_scans = BTreeMap::<String, ScannedStage1BoundarySnapshot>::new();
        let mut directory_snapshot_ids = BTreeMap::<String, String>::new();
        directory_scans.insert(".".to_owned(), self.scan_business_directory(".")?);
        directory_snapshot_ids.insert(".".to_owned(), root_snapshot_id.clone());
        validate_business_empty_selection_source(
            &selected_paths,
            directory_scans
                .get(".")
                .is_some_and(|scan| !scan.entries.is_empty()),
        )?;

        let required_ancestors = business_selected_ancestor_directories(&selected_paths);
        for relative_path in required_ancestors {
            let parent_path = business_parent_path(&relative_path);
            let parent_scan = directory_scans
                .get(parent_path)
                .ok_or_else(|| STORAGE_REJECTED.to_owned())?;
            let parent_snapshot_id = directory_snapshot_ids
                .get(parent_path)
                .ok_or_else(|| STORAGE_REJECTED.to_owned())?;
            let observed = business_observed_entry(parent_scan, &relative_path)?;
            if observed.entry.kind != ResourceBoundaryEntryKind::Directory {
                return Err(format!("{BOUNDARY_PATH_NOT_DIRECTORY}: {relative_path}"));
            }
            let node_ref = business_boundary_node_ref(
                parent_snapshot_id,
                &observed.group_id,
                &observed.entry,
            )?;
            self.store
                .materialize_stage1_boundary_directory_snapshot_for_tool(
                    context,
                    &node_ref,
                    &self.boundary_scan.package_root,
                    &self.boundary_scan.ignored_root_entry_names,
                    now_unix_ms,
                )
                .map_err(|error| map_business_storage_error(error, "materialize_directory"))?;
            directory_snapshot_ids.insert(relative_path.clone(), node_ref);
            directory_scans.insert(
                relative_path.clone(),
                self.scan_business_directory(&relative_path)?,
            );
        }
        self.verify_business_source_fence(context)?;

        let mut selected_nodes = Vec::with_capacity(selected_paths.len());
        for relative_path in &selected_paths {
            let parent_path = business_parent_path(relative_path);
            let scan = directory_scans
                .get(parent_path)
                .ok_or_else(|| STORAGE_REJECTED.to_owned())?;
            let snapshot_id = directory_snapshot_ids
                .get(parent_path)
                .ok_or_else(|| STORAGE_REJECTED.to_owned())?;
            let observed = business_observed_entry(scan, relative_path)?;
            let node_ref = business_boundary_node_ref(snapshot_id, &observed.group_id, &observed.entry)?;
            selected_nodes.push((node_ref, &observed.entry));
        }

        // The V2 task writes the selected roster, not a classification of
        // every sibling. Only the historical Boundary engine needs exclusions.
        let mut excluded_refs = Vec::new();
        if snapshot.session.engine_id != RESOURCE_STRUCTURE_TASK_ENGINE_ID {
            for (directory_path, scan) in &directory_scans {
                let snapshot_id = directory_snapshot_ids
                    .get(directory_path)
                    .ok_or_else(|| STORAGE_REJECTED.to_owned())?;
                for observed in &scan.entries {
                    if selected_paths.binary_search(&observed.entry.relative_path).is_err() {
                        excluded_refs.push(business_boundary_node_ref(
                            snapshot_id,
                            &observed.group_id,
                            &observed.entry,
                        )?);
                    }
                }
            }
        }
        let mut candidates = business_structure_candidates(
            &root_snapshot_id,
            directory_scans
                .get(".")
                .map(|scan| scan.preview.package_name.as_str())
                .ok_or_else(|| STORAGE_REJECTED.to_owned())?,
            &selected_nodes,
            &excluded_refs,
        )?;

        let expected_candidate_ids = candidates
            .iter()
            .map(|candidate| {
                business_candidate_id(
                    &snapshot.session.session_id,
                    snapshot.session.generation,
                    draft_revision,
                    &candidate.local_key,
                )
            })
            .collect::<BTreeSet<_>>();
        if snapshot.candidates.iter().any(|candidate| {
            candidate.draft_revision == draft_revision
                && candidate.version_state != ResourceStage1PendingResourceVersionState::Superseded
                && !expected_candidate_ids.contains(&candidate.candidate_id)
        }) {
            return Err(format!(
                "{BOUNDARY_DRAFT_CONFLICT}: existing draft does not match selected_paths"
            ));
        }

        let mut candidate_batches = candidates
            .chunks_mut(RESOURCE_STAGE1_MAX_CANDIDATES_PER_WRITE)
            .peekable();
        while let Some(batch) = candidate_batches.next() {
            let current = self.load_business_tool_snapshot(context)?;
            let action = ResourceStage1BoundaryWriteAction::UpsertCandidateBatch {
                draft_revision,
                candidates: batch.to_vec(),
            };
            self.execute_internal_business_boundary_write(
                context,
                current.current_revision,
                action,
                clock,
            )?;
            if candidate_batches.peek().is_some() {
                let current = self.load_business_tool_snapshot(context)?;
                if !current.candidates.iter().any(|candidate| {
                    candidate.draft_revision == draft_revision
                        && candidate.version_state
                            == ResourceStage1PendingResourceVersionState::Draft
                        && candidate.target_kind == ResourceStage1PendingResourceTargetKind::Package
                }) {
                    return Err(format!(
                        "{BOUNDARY_DRAFT_CONFLICT}: package candidate was not retained between internal batches"
                    ));
                }
            }
        }
        // Candidate batching may take long enough for the package to change.
        // Recheck the frozen source immediately before the one write that
        // seals the domain proposal; publication performs its own later fence.
        self.verify_business_source_fence(context)?;
        let current = self.load_business_tool_snapshot(context)?;
        let result = self.execute_internal_business_boundary_write(
            context,
            current.current_revision,
            ResourceStage1BoundaryWriteAction::Finalize { draft_revision },
            clock,
        )?;
        if !matches!(
            result.disposition,
            ResourceStage1ToolResultDisposition::Applied
                | ResourceStage1ToolResultDisposition::Replayed
        ) {
            return Err(business_tool_result_error(&result));
        }
        Ok(serde_json::json!({
            "accepted": true,
            "disposition": "applied",
            "resource_item_count": selected_paths.len(),
            "selected_paths": selected_paths,
        }))
    }

    fn execute_internal_business_boundary_write(
        &self,
        context: &ResourceStage1ToolContext,
        base_revision: u64,
        action: ResourceStage1BoundaryWriteAction,
        clock: &mut impl FnMut() -> Result<u64, String>,
    ) -> Result<ResourceStage1ToolResult, String> {
        let request = ResourceStage1ToolRequest {
            base_revision,
            action: ResourceStage1ToolAction::BoundaryWrite(action),
        };
        let mut trusted_context = context.clone();
        trusted_context.idempotency_key = stage1_host_request_idempotency_key(
            &context.idempotency_key,
            ResourceStage1ToolName::BoundaryWrite,
            &request,
        )?;
        let call = ResourceStage1TrustedToolCall {
            context: trusted_context,
            request,
        };
        let commit_now_unix_ms = clock()?;
        if commit_now_unix_ms >= call.context.expires_at_unix_ms {
            return Err(STORAGE_REJECTED.to_owned());
        }
        let result = Stage1DirectToolService::new(self.store.as_ref())
            .execute(&call, commit_now_unix_ms)
            .map_err(|error| map_storage_error(&call, error))?;
        if !matches!(
            result.disposition,
            ResourceStage1ToolResultDisposition::Applied
                | ResourceStage1ToolResultDisposition::Replayed
        ) {
            return Err(business_tool_result_error(&result));
        }
        Ok(result)
    }

    fn load_business_tool_snapshot(
        &self,
        context: &ResourceStage1ToolContext,
    ) -> Result<yichen_resource::stage1_direct::Stage1PendingToolSnapshot, String> {
        self.store
            .load_tool_snapshot(context)
            .map_err(|error| map_business_storage_error(error, "load_snapshot"))?
            .ok_or_else(|| STORAGE_REJECTED.to_owned())
    }

    fn scan_business_directory(
        &self,
        relative_path: &str,
    ) -> Result<ScannedStage1BoundarySnapshot, String> {
        scan_resource_boundary_stage1_snapshot(
            &self.boundary_scan.package_root,
            Path::new(relative_path),
            &self.boundary_scan.ignored_root_entry_names,
        )
        .map_err(|_| format!("{BOUNDARY_PATH_NOT_FOUND}: {relative_path}"))
    }

    fn verify_business_source_fence(
        &self,
        context: &ResourceStage1ToolContext,
    ) -> Result<(), String> {
        verify_resource_boundary_stage1_preview_fence(
            &self.boundary_scan.package_root,
            Path::new("."),
            &self.boundary_scan.ignored_root_entry_names,
            &context.source_fence_sha256,
        )
        .map(|_| ())
        .map_err(|_| BOUNDARY_SOURCE_CHANGED.to_owned())
    }

    fn execute_trusted_tool_call(
        &self,
        call: ResourceStage1TrustedToolCall,
        now_unix_ms: u64,
        clock: &mut impl FnMut() -> Result<u64, String>,
    ) -> Result<Value, String> {
        if let Err(error) = self.materialize_requested_child_boundary_snapshot(&call, now_unix_ms) {
            stage1_tool_debug(
                "boundary_materialization_failed",
                (
                    boundary_read_action_kind(&call),
                    error.kind(),
                    error.invariant_code(),
                    error.field_path(),
                    error.is_model_correctable(),
                ),
            );
            if let Some(result) = recoverable_tool_rejection(&call, &error) {
                return serde_json::to_value(result).map_err(|_| SERIALIZATION_FAILED.to_owned());
            }
            return Err(map_storage_error(&call, error));
        }
        let commit_now_unix_ms = clock()?;
        if commit_now_unix_ms >= call.context.expires_at_unix_ms {
            return Err(STORAGE_REJECTED.to_owned());
        }
        let result = match Stage1DirectToolService::new(self.store.as_ref())
            .execute(&call, commit_now_unix_ms)
        {
            Ok(result) => result,
            Err(error) => {
                stage1_tool_debug(
                    "tool_storage_failed",
                    (
                        stage1_action_kind(&call),
                        error.kind(),
                        error.invariant_code(),
                        error.field_path(),
                        error.is_model_correctable(),
                    ),
                );
                if let Some(result) = recoverable_tool_rejection(&call, &error) {
                    result
                } else {
                    return Err(map_storage_error(&call, error));
                }
            }
        };
        if matches!(
            call.request.action,
            ResourceStage1ToolAction::FactWrite(
                ResourceStage1FactWriteAction::SubmitFactRow { .. }
            )
        ) {
            return Ok(stage1_fact_write_business_result(result));
        }
        serde_json::to_value(result).map_err(|_| SERIALIZATION_FAILED.to_owned())
    }

    fn materialize_requested_child_boundary_snapshot(
        &self,
        call: &ResourceStage1TrustedToolCall,
        now_unix_ms: u64,
    ) -> Result<(), ResourceIdentityError> {
        let ResourceStage1ToolAction::BoundaryRead(
            ResourceStage1BoundaryReadAction::InspectDirectory { node_ref, .. },
        ) = &call.request.action
        else {
            return Ok(());
        };
        self.store
            .materialize_stage1_boundary_directory_snapshot_for_tool(
                &call.context,
                node_ref,
                &self.boundary_scan.package_root,
                &self.boundary_scan.ignored_root_entry_names,
                now_unix_ms,
            )
    }
}

fn resource_structure_attempt_matches(
    receipt: &ResourceStructureAttemptReceipt,
    request: &ResourceStructureGenericPackageRequest,
) -> bool {
    receipt.idempotency_key == request.idempotency_key
        && receipt.handler_ref == request.handler_ref
        && receipt.execution_id == request.execution_id
        && receipt.generation == request.generation
        && receipt.step_id == request.step_id
        && receipt.controller_request_sha256 == request.controller_request_sha256
}

fn stage1_fact_write_business_result(result: ResourceStage1ToolResult) -> Value {
    let accepted = matches!(
        result.disposition,
        ResourceStage1ToolResultDisposition::Applied
            | ResourceStage1ToolResultDisposition::Replayed
    );
    // Transport success only means the host handled the request. Preserve the
    // business disposition so Workbench can distinguish a completed write
    // from a correctable validation or revision rejection.
    serde_json::json!({
        "accepted": accepted,
        "disposition": result.disposition,
        "issues": result.issues,
    })
}

fn business_observed_entry<'a>(
    scan: &'a ScannedStage1BoundarySnapshot,
    relative_path: &str,
) -> Result<&'a yichen_resource::resource_boundary_index::ResourceStage1BoundarySnapshotEntry, String> {
    scan.entries
        .binary_search_by(|candidate| candidate.entry.relative_path.as_str().cmp(relative_path))
        .map(|index| &scan.entries[index])
        .map_err(|_| format!("{BOUNDARY_PATH_NOT_FOUND}: {relative_path}"))
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum BusinessDirectoryEntryKind {
    File,
    Directory,
}

#[derive(Serialize)]
struct BusinessDirectoryEntry {
    name: String,
    relative_path: String,
    kind: BusinessDirectoryEntryKind,
    size_bytes: Option<u64>,
}

#[derive(Serialize)]
struct BusinessFileExtensionCount {
    extension: String,
    count: u64,
}

fn business_directory_result(
    scan: &ScannedStage1BoundarySnapshot,
    page: Option<u32>,
) -> Result<Value, String> {
    let total = scan.entries.len();
    let (visible, page_number, page_count, has_next_page, compressed) = match page {
        Some(page) => {
            if page == 0 {
                return Err(BOUNDARY_PAGE_INVALID.to_owned());
            }
            let page_count = if total == 0 {
                1
            } else {
                total.div_ceil(BUSINESS_DIRECTORY_PAGE_SIZE)
            };
            let page_index = usize::try_from(page - 1).map_err(|_| BOUNDARY_PAGE_INVALID)?;
            if page_index >= page_count {
                return Err(format!(
                    "{BOUNDARY_PAGE_INVALID}: page {page} exceeds page_count {page_count}"
                ));
            }
            let start = page_index
                .checked_mul(BUSINESS_DIRECTORY_PAGE_SIZE)
                .ok_or(BOUNDARY_PAGE_INVALID)?;
            let end = start
                .saturating_add(BUSINESS_DIRECTORY_PAGE_SIZE)
                .min(total);
            (
                scan.entries[start..end].iter().collect::<Vec<_>>(),
                Some(page),
                Some(page_count),
                Some(end < total),
                false,
            )
        }
        None if total > 5 => {
            let mut visible = scan.entries[..3].iter().collect::<Vec<_>>();
            visible.extend(scan.entries[total - 2..].iter());
            (visible, None, None, None, true)
        }
        None => (
            scan.entries.iter().collect::<Vec<_>>(),
            None,
            None,
            None,
            false,
        ),
    };
    let entries = visible
        .into_iter()
        .map(|observed| BusinessDirectoryEntry {
            name: observed.entry.name.clone(),
            relative_path: observed.entry.relative_path.clone(),
            kind: match observed.entry.kind {
                ResourceBoundaryEntryKind::File => BusinessDirectoryEntryKind::File,
                ResourceBoundaryEntryKind::Directory => BusinessDirectoryEntryKind::Directory,
            },
            size_bytes: observed.entry.size_bytes,
        })
        .collect::<Vec<_>>();
    let mut extension_counts = BTreeMap::<String, u64>::new();
    let mut directory_count = 0_u64;
    for observed in &scan.entries {
        match observed.entry.kind {
            ResourceBoundaryEntryKind::Directory => directory_count += 1,
            ResourceBoundaryEntryKind::File => {
                let extension = Path::new(&observed.entry.name)
                    .extension()
                    .and_then(|value| value.to_str())
                    .filter(|value| !value.trim().is_empty())
                    .map_or_else(|| "(无后缀)".to_owned(), |value| value.to_ascii_lowercase());
                *extension_counts.entry(extension).or_default() += 1;
            }
        }
    }
    let file_extension_counts = extension_counts
        .into_iter()
        .map(|(extension, count)| BusinessFileExtensionCount { extension, count })
        .collect::<Vec<_>>();
    Ok(serde_json::json!({
        "relative_path": scan.preview.boundary_relative_path,
        "entries": entries,
        "total_entry_count": total,
        "omitted_entry_count": total.saturating_sub(entries.len()),
        "directory_count": directory_count,
        "file_extension_counts": file_extension_counts,
        "compressed": compressed,
        "page": page_number,
        "page_size": page.map(|_| BUSINESS_DIRECTORY_PAGE_SIZE),
        "page_count": page_count,
        "has_next_page": has_next_page,
    }))
}

fn validate_business_relative_path(relative_path: &str, allow_root: bool) -> Result<(), String> {
    if relative_path == "." {
        return if allow_root {
            Ok(())
        } else {
            Err(format!(
                "{BOUNDARY_INVALID_PATH}: package root is not a resource item"
            ))
        };
    }
    if relative_path.is_empty()
        || relative_path.len() > 4_096
        || relative_path.starts_with('/')
        || relative_path.ends_with('/')
        || relative_path.contains('\\')
        || relative_path.contains(':')
        || relative_path.contains('\0')
        || relative_path
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(format!("{BOUNDARY_INVALID_PATH}: {relative_path}"));
    }
    Ok(())
}

fn validate_business_selected_paths(
    selected_paths: &[String],
    allow_empty_structure: bool,
) -> Result<(), String> {
    if selected_paths.is_empty() && !allow_empty_structure {
        return Err(BOUNDARY_SELECTION_EMPTY.to_owned());
    }
    if selected_paths.len() > BUSINESS_STRUCTURE_MAX_ITEMS {
        return Err(format!(
            "{BOUNDARY_SELECTION_LIMIT}: at most {BUSINESS_STRUCTURE_MAX_ITEMS} resource items"
        ));
    }
    for relative_path in selected_paths {
        validate_business_relative_path(relative_path, false)?;
    }
    let mut paths = BTreeSet::new();
    for relative_path in selected_paths {
        if !paths.insert(relative_path.as_str()) {
            return Err(format!("{BOUNDARY_SELECTION_DUPLICATE}: {relative_path}"));
        }
    }
    for relative_path in selected_paths {
        for (length, _) in relative_path.match_indices('/') {
            let parent = &relative_path[..length];
            if paths.contains(parent) {
                return Err(format!(
                    "{BOUNDARY_SELECTION_OVERLAP}: {parent} contains {relative_path}"
                ));
            }
        }
    }
    Ok(())
}

fn validate_business_empty_selection_source(
    selected_paths: &[String],
    has_visible_source_entries: bool,
) -> Result<(), String> {
    if selected_paths.is_empty() && has_visible_source_entries {
        return Err(format!(
            "{BOUNDARY_SELECTION_EMPTY}: visible source entries remain in the package"
        ));
    }
    Ok(())
}

fn business_selected_ancestor_directories(selected_paths: &[String]) -> Vec<String> {
    let mut ancestors = BTreeSet::new();
    for relative_path in selected_paths {
        let segments = relative_path.split('/').collect::<Vec<_>>();
        for depth in 1..segments.len() {
            ancestors.insert(segments[..depth].join("/"));
        }
    }
    let mut ancestors = ancestors.into_iter().collect::<Vec<_>>();
    ancestors.sort_by(|left, right| {
        left.matches('/')
            .count()
            .cmp(&right.matches('/').count())
            .then_with(|| left.cmp(right))
    });
    ancestors
}

fn business_parent_path(relative_path: &str) -> &str {
    relative_path
        .rsplit_once('/')
        .map_or(".", |(parent, _)| parent)
}

fn business_boundary_node_ref(
    snapshot_id: &str,
    group_id: &str,
    entry: &ResourceBoundaryShallowEntry,
) -> Result<String, String> {
    let encoded = serde_json::to_vec(&(
        "resource_stage1_boundary_entry_node_v1",
        snapshot_id,
        group_id,
        &entry.relative_path,
    ))
    .map_err(|_| SERIALIZATION_FAILED.to_owned())?;
    Ok(format!("node_{:x}", Sha256::digest(encoded)))
}

fn business_candidate_id(
    session_id: &str,
    generation: u64,
    draft_revision: u64,
    local_key: &str,
) -> String {
    let encoded = serde_json::to_vec(&(
        "resource_stage1_candidate",
        session_id,
        generation,
        draft_revision,
        local_key,
    ))
    .expect("business candidate identity serializes");
    format!("candidate_{:x}", Sha256::digest(encoded))
}

fn completed_business_structure_replay(
    snapshot: &yichen_resource::stage1_direct::Stage1PendingToolSnapshot,
    selected_paths: &[String],
    draft_revision: u64,
) -> Result<Value, String> {
    let mut expected_ids = BTreeSet::new();
    expected_ids.insert(business_candidate_id(
        &snapshot.session.session_id,
        snapshot.session.generation,
        draft_revision,
        "package",
    ));
    for relative_path in selected_paths {
        let local_key = format!("item_{:x}", Sha256::digest(relative_path.as_bytes()));
        expected_ids.insert(business_candidate_id(
            &snapshot.session.session_id,
            snapshot.session.generation,
            draft_revision,
            &local_key,
        ));
    }
    let finalized_ids = snapshot
        .candidates
        .iter()
        .filter(|candidate| {
            candidate.draft_revision == draft_revision
                && candidate.writer_run_id == snapshot.binding.public_run_id
                && matches!(
                    candidate.version_state,
                    ResourceStage1PendingResourceVersionState::AgentFinalized
                        | ResourceStage1PendingResourceVersionState::Confirmed
                )
        })
        .map(|candidate| candidate.candidate_id.clone())
        .collect::<BTreeSet<_>>();
    if finalized_ids != expected_ids {
        return Err(format!(
            "{BOUNDARY_DRAFT_CONFLICT}: finalized candidate does not match selected_paths"
        ));
    }
    Ok(serde_json::json!({
        "accepted": true,
        "disposition": "replayed",
        "resource_item_count": selected_paths.len(),
        "selected_paths": selected_paths,
    }))
}

fn business_structure_candidates(
    root_snapshot_id: &str,
    package_name: &str,
    selected_nodes: &[(String, &ResourceBoundaryShallowEntry)],
    excluded_refs: &[String],
) -> Result<Vec<ResourceStage1CandidateDraft>, String> {
    let candidate_count = selected_nodes.len().saturating_add(1);
    let exclusion_capacity = candidate_count.saturating_mul(RESOURCE_STAGE1_MAX_REFERENCE_ITEMS);
    if excluded_refs.len() > exclusion_capacity {
        return Err(format!(
            "{BOUNDARY_SELECTION_LIMIT}: {} unselected entries exceed host adapter capacity {exclusion_capacity}",
            excluded_refs.len()
        ));
    }
    let mut candidates = Vec::with_capacity(candidate_count);
    candidates.push(ResourceStage1CandidateDraft {
        local_key: "package".to_owned(),
        candidate_value: ResourceStage1CandidateValue {
            target_kind: ResourceStage1PendingResourceTargetKind::Package,
            parent_candidate_ref: None,
            mechanical_label: package_name.to_owned(),
            relation: ResourceStage1PendingResourceRelation::Standalone,
            containing_group: None,
            source_node_refs: vec![root_snapshot_id.to_owned()],
            component_refs: Vec::new(),
            attachment_refs: Vec::new(),
            excluded_refs: Vec::new(),
            snapshot_selectors: Vec::new(),
            boundary_state: ResourceStage1BoundaryState::Ready,
            boundary_note: None,
        },
    });
    for (node_ref, entry) in selected_nodes {
        let local_key = format!("item_{:x}", Sha256::digest(entry.relative_path.as_bytes()));
        candidates.push(ResourceStage1CandidateDraft {
            local_key,
            candidate_value: ResourceStage1CandidateValue {
                target_kind: ResourceStage1PendingResourceTargetKind::Item,
                parent_candidate_ref: Some("package".to_owned()),
                mechanical_label: entry.name.clone(),
                relation: ResourceStage1PendingResourceRelation::Primary,
                containing_group: None,
                source_node_refs: vec![node_ref.clone()],
                component_refs: Vec::new(),
                attachment_refs: Vec::new(),
                excluded_refs: Vec::new(),
                snapshot_selectors: Vec::new(),
                boundary_state: ResourceStage1BoundaryState::Ready,
                boundary_note: None,
            },
        });
    }
    for (index, excluded) in excluded_refs.iter().enumerate() {
        candidates[index % candidate_count]
            .candidate_value
            .excluded_refs
            .push(excluded.clone());
    }
    Ok(candidates)
}

fn business_tool_result_error(result: &ResourceStage1ToolResult) -> String {
    let issue = result.issues.first();
    format!(
        "resource.stage1.boundary.internal_write_rejected: {}{}",
        issue.map_or("unknown", |value| value.code.as_str()),
        issue
            .and_then(|value| value.path.as_deref())
            .map_or_else(String::new, |path| format!(" at {path}"))
    )
}

fn map_business_storage_error(error: ResourceIdentityError, action: &str) -> String {
    let base = match error.kind() {
        ResourceIdentityErrorKind::StorageUnavailable
        | ResourceIdentityErrorKind::StorageIntegrity => STORAGE_UNAVAILABLE,
        _ => STORAGE_REJECTED,
    };
    format!("{base}.business_boundary.{action}.{:?}", error.kind()).to_ascii_lowercase()
}

fn boundary_read_action_kind(call: &ResourceStage1TrustedToolCall) -> &'static str {
    match &call.request.action {
        ResourceStage1ToolAction::BoundaryRead(ResourceStage1BoundaryReadAction::Context) => {
            "context"
        }
        ResourceStage1ToolAction::BoundaryRead(
            ResourceStage1BoundaryReadAction::InspectDirectory { .. },
        ) => "inspect_directory",
        ResourceStage1ToolAction::BoundaryRead(
            ResourceStage1BoundaryReadAction::InspectGroupPage { .. },
        ) => "inspect_group_page",
        _ => "not_boundary_read",
    }
}

fn stage1_action_kind(call: &ResourceStage1TrustedToolCall) -> &'static str {
    match &call.request.action {
        ResourceStage1ToolAction::BoundaryRead(_) => "boundary_read",
        ResourceStage1ToolAction::BoundaryWrite(_) => "boundary_write",
        ResourceStage1ToolAction::FactRead(_) => "fact_read",
        ResourceStage1ToolAction::FactWrite(_) => "fact_write",
        ResourceStage1ToolAction::VerificationRead(_) => "verification_read",
        ResourceStage1ToolAction::VerificationWrite(_) => "verification_write",
    }
}

fn recoverable_tool_rejection(
    call: &ResourceStage1TrustedToolCall,
    error: &ResourceIdentityError,
) -> Option<ResourceStage1ToolResult> {
    if error.is_model_correctable() {
        return Some(ResourceStage1ToolResult {
            tool: call.request.tool_name(),
            disposition: ResourceStage1ToolResultDisposition::ValidationFailed,
            current_revision: call.request.base_revision,
            receipt: None,
            issues: vec![ResourceStage1ToolValidationIssue {
                code: error
                    .invariant_code()
                    .unwrap_or("stage1_model_validation_failed")
                    .to_owned(),
                message: "提交内容未满足当前 Stage 1 边界约束；请按 code 和 path 修正参数，并基于最新 context 重试。"
                    .to_owned(),
                path: error.field_path().map(str::to_owned),
                blocking_component: None,
                expected_value: None,
                repair_hint_code: None,
            }],
            read_page: None,
        });
    }
    recoverable_boundary_read_rejection(call, error.kind())
}

/// Model-provided selectors and cursors are semantic input, not persisted
/// storage records. A stale or invented value must be returned to the agent as
/// a correctable validation result instead of terminating the host run.
fn recoverable_boundary_read_rejection(
    call: &ResourceStage1TrustedToolCall,
    error_kind: ResourceIdentityErrorKind,
) -> Option<ResourceStage1ToolResult> {
    if error_kind != ResourceIdentityErrorKind::BindingConflict
        || !matches!(
            &call.request.action,
            ResourceStage1ToolAction::BoundaryRead(
                ResourceStage1BoundaryReadAction::InspectDirectory { .. }
                    | ResourceStage1BoundaryReadAction::InspectGroupPage { .. }
            )
        )
    {
        return None;
    }
    Some(ResourceStage1ToolResult {
        tool: call.request.tool_name(),
        disposition: ResourceStage1ToolResultDisposition::ValidationFailed,
        current_revision: call.request.base_revision,
        receipt: None,
        issues: vec![ResourceStage1ToolValidationIssue {
            code: "invalid_boundary_selector_or_cursor".to_owned(),
            message: "目录、分组引用或分页游标无效；请重新读取 context，并只使用工具最新返回的 node_ref、group_id 和 next_cursor。".to_owned(),
            path: Some("action".to_owned()),
            blocking_component: None,
            expected_value: None,
            repair_hint_code: None,
        }],
        read_page: None,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceStage1HostToolPayload {
    run_id: String,
    tool: ResourceStage1ToolName,
    request: ResourceStage1ToolRequest,
    #[serde(default)]
    protected_context: Option<ResourceStage1ToolContext>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ResourceStructureAttemptOperation {
    Query,
    Execute,
    Reconcile,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceStructureGenericPackageRequest {
    schema_version: String,
    operation: ResourceStructureAttemptOperation,
    package_id: String,
    package_version: u64,
    package_digest: String,
    handler_ref: String,
    host_operation: String,
    attempt_ref: String,
    idempotency_key: String,
    effect_receipt_ref: Option<String>,
    current_owner_epoch: String,
    arguments: Value,
    execution_id: String,
    generation: u64,
    step_id: String,
    controller_request_sha256: String,
    timeout_ms: u64,
    request_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceStructureHostAttemptPayload {
    kind: String,
    request: ResourceStructureGenericPackageRequest,
    public_execution_ref: String,
    external_task_ref: String,
}

fn validate_resource_structure_host_attempt(
    host_request: &SidecarHostRequest,
    context: &ResourceStage1ToolContext,
    payload: &ResourceStructureHostAttemptPayload,
) -> Result<(), String> {
    let expected_route = format!(
        "{RESOURCE_STRUCTURE_HOST_ROUTE_PREFIX}{}",
        payload.external_task_ref
    );
    let request = &payload.request;
    let execute = request.operation == ResourceStructureAttemptOperation::Execute;
    if host_request.operation != LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION
        || host_request.parent_request_id != expected_route
        || payload.kind != "attempt"
        || payload.external_task_ref != context.public_run_id
        || !valid_public_task_ref(&payload.public_execution_ref)
        || request.schema_version != "1.0"
        || request.package_id != RESOURCE_STRUCTURE_PACKAGE_ID
        || request.package_version != RESOURCE_STRUCTURE_PACKAGE_VERSION
        || request.package_digest != RESOURCE_STRUCTURE_PACKAGE_DIGEST
        || request.host_operation != LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION
        || !matches!(
            request.handler_ref.as_str(),
            "resource.structure.read_directory"
                | "resource.structure.read_directory_full_page"
                | "resource.structure.complete_structure"
        )
        || request.attempt_ref.is_empty()
        || request.idempotency_key.is_empty()
        || request.execution_id.is_empty()
        || request.generation == 0
        || request.step_id.is_empty()
        || !(1..=RESOURCE_STRUCTURE_MAX_TOOL_TIMEOUT_MS).contains(&request.timeout_ms)
        || !valid_lower_sha256(&request.controller_request_sha256)
        || !valid_lower_sha256(&request.request_sha256)
        || !(1..=192).contains(&request.current_owner_epoch.chars().count())
        || request.effect_receipt_ref.is_some()
        || request
            .arguments
            .as_object()
            .is_none_or(|value| !execute && !value.is_empty())
    {
        return Err(INVALID_REQUEST.to_owned());
    }
    let mut unsigned_request = host_request.payload["request"].clone();
    unsigned_request
        .as_object_mut()
        .ok_or(INVALID_REQUEST)?
        .remove("request_sha256");
    // The three argument contracts use only JSON objects, strings, lists and
    // an optional integer page; their sorted UTF-8 encoding matches Workbench.
    let digest = pdi_relay_canonical_sha256(&unsigned_request)
        .map_err(|_| INVALID_REQUEST.to_owned())?;
    if digest != request.request_sha256 {
        return Err(INVALID_REQUEST.to_owned());
    }
    Ok(())
}

fn valid_lower_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn valid_public_task_ref(value: &str) -> bool {
    value.strip_prefix("task:").is_some_and(valid_lower_sha256)
}

fn resource_structure_action_from_request(
    request: &ResourceStructureGenericPackageRequest,
) -> Result<ResourceStage1BusinessBoundaryAction, String> {
    match request.handler_ref.as_str() {
        "resource.structure.read_directory" => {
            let arguments: ResourceStage1ReadDirectoryArguments =
                serde_json::from_value(request.arguments.clone())
                    .map_err(|_| INVALID_REQUEST.to_owned())?;
            Ok(ResourceStage1BusinessBoundaryAction::ReadDirectory {
                relative_path: arguments.relative_path,
            })
        }
        "resource.structure.read_directory_full_page" => {
            let arguments: ResourceStage1ReadDirectoryFullPageArguments =
                serde_json::from_value(request.arguments.clone())
                    .map_err(|_| INVALID_REQUEST.to_owned())?;
            Ok(
                ResourceStage1BusinessBoundaryAction::ReadDirectoryFullPage {
                    relative_path: arguments.relative_path,
                    page: arguments.page,
                },
            )
        }
        "resource.structure.complete_structure" => {
            let arguments: ResourceStage1CompleteStructureArguments =
                serde_json::from_value(request.arguments.clone())
                    .map_err(|_| INVALID_REQUEST.to_owned())?;
            Ok(ResourceStage1BusinessBoundaryAction::CompleteStructure {
                selected_paths: arguments.selected_paths,
            })
        }
        _ => Err(TOOL_MISMATCH.to_owned()),
    }
}

fn resource_structure_success_response(mut result: Value) -> Value {
    let Some(result) = result.as_object_mut() else {
        return serde_json::json!({
            "outcome": {"status": "failed", "error": {
                "code": SERIALIZATION_FAILED,
                "message": "Resource structure result was not an object.",
                "retryable": false,
            }},
            "disposition": "resource_structure_operation_failed",
        });
    };
    result.insert(
        "outcome".to_owned(),
        serde_json::json!({"status": "succeeded"}),
    );
    result
        .entry("disposition".to_owned())
        .or_insert_with(|| Value::String("applied".to_owned()));
    Value::Object(result.clone())
}

fn resource_structure_error_response(error: &str) -> Value {
    let (disposition, code, field_path) = if error.starts_with(BOUNDARY_DRAFT_CONFLICT)
        || error.starts_with(BOUNDARY_SOURCE_CHANGED)
    {
        ("revision_conflict", error_code(error), None)
    } else if error.starts_with(BOUNDARY_INVALID_PATH) {
        (
            "validation_failed",
            BOUNDARY_INVALID_PATH,
            Some("relative_path"),
        )
    } else if error.starts_with(BOUNDARY_PAGE_INVALID) {
        ("validation_failed", BOUNDARY_PAGE_INVALID, Some("page"))
    } else if error.starts_with(BOUNDARY_SELECTION_EMPTY)
        || error.starts_with(BOUNDARY_SELECTION_DUPLICATE)
        || error.starts_with(BOUNDARY_SELECTION_OVERLAP)
        || error.starts_with(BOUNDARY_SELECTION_LIMIT)
    {
        (
            "validation_failed",
            error_code(error),
            Some("selected_paths"),
        )
    } else if error.starts_with(BOUNDARY_PATH_NOT_FOUND)
        || error.starts_with(BOUNDARY_PATH_NOT_DIRECTORY)
    {
        (
            "validation_failed",
            error_code(error),
            Some("relative_path"),
        )
    } else {
        return serde_json::json!({
            "outcome": {"status": "failed", "error": {
                "code": error_code(error),
                "message": error,
                "retryable": error.starts_with(STORAGE_UNAVAILABLE),
            }},
            "disposition": "resource_structure_operation_failed",
        });
    };
    serde_json::json!({
        "outcome": {"status": "succeeded"},
        "accepted": false,
        "disposition": disposition,
        "issues": [{
            "code": code,
            "message": error,
            "field_path": field_path,
            "correctable": true,
        }],
    })
}

fn error_code(error: &str) -> &str {
    error.split_once(':').map_or(error, |(code, _)| code)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LlmWorkbenchToolPackageCallPayload {
    handler_ref: String,
    arguments: Value,
    execution_authority: LlmWorkbenchToolExecutionAuthority,
    #[serde(default)]
    protected_context: Option<ResourceStage1ToolContext>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceStage1ReadDirectoryArguments {
    relative_path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceStage1ReadDirectoryFullPageArguments {
    relative_path: String,
    page: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceStage1CompleteStructureArguments {
    selected_paths: Vec<String>,
}

const STAGE1_NO_VALUE_SENTINEL: &str = "暂无";
const STAGE1_NO_SOURCE_SENTINEL: &str = "暂无";
const STAGE1_LEGACY_NO_SOURCE_SENTINEL: &str = "无来源";

fn trusted_package_tool_call_from_host_request(
    expected_context: Option<&ResourceStage1ToolContext>,
    host_request: &SidecarHostRequest,
    now_unix_ms: u64,
) -> Result<ResourceStage1HostDispatchCall, &'static str> {
    if host_request.operation != LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION {
        return Err(INVALID_OPERATION);
    }
    let payload: LlmWorkbenchToolPackageCallPayload =
        serde_json::from_value(host_request.payload.clone()).map_err(|_| INVALID_REQUEST)?;
    payload
        .execution_authority
        .validate(now_unix_ms)
        .map_err(|_| INVALID_REQUEST)?;
    let context = match (expected_context, payload.protected_context.as_ref()) {
        (Some(expected), Some(protected)) if expected != protected => return Err(INVALID_REQUEST),
        (Some(expected), _) => expected,
        (None, Some(protected)) => protected,
        (None, None) => return Err(INVALID_REQUEST),
    };
    context.validate().map_err(|_| INVALID_REQUEST)?;
    let mut trusted_context = context.clone();
    trusted_context.expires_at_unix_ms = trusted_context
        .expires_at_unix_ms
        .min(payload.execution_authority.expires_at_unix_ms);
    let boundary_action = match payload.handler_ref.as_str() {
        "resource.stage1.read_directory" => {
            let arguments: ResourceStage1ReadDirectoryArguments =
                serde_json::from_value(payload.arguments.clone()).map_err(|_| INVALID_REQUEST)?;
            Some(ResourceStage1BusinessBoundaryAction::ReadDirectory {
                relative_path: arguments.relative_path,
            })
        }
        "resource.stage1.read_directory_full_page" => {
            let arguments: ResourceStage1ReadDirectoryFullPageArguments =
                serde_json::from_value(payload.arguments.clone()).map_err(|_| INVALID_REQUEST)?;
            Some(
                ResourceStage1BusinessBoundaryAction::ReadDirectoryFullPage {
                    relative_path: arguments.relative_path,
                    page: arguments.page,
                },
            )
        }
        "resource.stage1.complete_structure" => {
            let arguments: ResourceStage1CompleteStructureArguments =
                serde_json::from_value(payload.arguments.clone()).map_err(|_| INVALID_REQUEST)?;
            Some(ResourceStage1BusinessBoundaryAction::CompleteStructure {
                selected_paths: arguments.selected_paths,
            })
        }
        _ => None,
    };
    if let Some(action) = boundary_action {
        if context.stage != yichen_contracts::ResourceStage1RunBindingStage::Boundary {
            return Err(STAGE_MISMATCH);
        }
        return Ok(ResourceStage1HostDispatchCall::BusinessBoundary {
            context: trusted_context,
            action,
        });
    }
    let tool_name = stage1_tool_name_from_handler_ref(&payload.handler_ref)?;
    let request = stage1_request_from_model_arguments(tool_name, &payload.arguments)?;
    if context.stage != request.action.binding_stage() {
        return Err(STAGE_MISMATCH);
    }
    trusted_context.idempotency_key =
        stage1_host_request_idempotency_key(&context.idempotency_key, tool_name, &request)?;
    Ok(ResourceStage1HostDispatchCall::Trusted(
        ResourceStage1TrustedToolCall {
            context: trusted_context,
            request,
        },
    ))
}

fn stage1_tool_name_from_handler_ref(
    handler_ref: &str,
) -> Result<ResourceStage1ToolName, &'static str> {
    let suffix = handler_ref
        .strip_prefix("resource.stage1.")
        .ok_or(TOOL_MISMATCH)?;
    match suffix {
        "fact_read" => Ok(ResourceStage1ToolName::FactRead),
        "fact_write" => Ok(ResourceStage1ToolName::FactWrite),
        "submit_fact_row" => Ok(ResourceStage1ToolName::FactWrite),
        "verification_read" => Ok(ResourceStage1ToolName::VerificationRead),
        "verification_write" => Ok(ResourceStage1ToolName::VerificationWrite),
        _ => Err(TOOL_MISMATCH),
    }
}

fn stage1_request_from_model_arguments(
    tool_name: ResourceStage1ToolName,
    arguments: &Value,
) -> Result<ResourceStage1ToolRequest, &'static str> {
    if tool_name == ResourceStage1ToolName::FactWrite && arguments.get("cells").is_some() {
        let cells = stage1_fact_cells_from_model(arguments)?;
        let original_title = cells
            .iter()
            .find(|cell| cell.field_id == "identity.original_title")
            .and_then(|cell| cell.candidate_value.clone());
        let classification = arguments
            .get("classification")
            .and_then(Value::as_object)
            .ok_or(INVALID_REQUEST)?;
        let classification_id = classification
            .get("value")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .ok_or(INVALID_REQUEST)?;
        let classification_dirty = classification
            .get("dirty")
            .and_then(Value::as_u64)
            .ok_or(INVALID_REQUEST)?;
        let classification_sources = stage1_sources_from_model(
            classification.get("source").unwrap_or(&Value::Null),
            classification_dirty == 0,
            false,
        )?;
        if classification_sources.is_empty() {
            return Err(INVALID_REQUEST);
        }
        let classification_state = match classification_dirty {
            0 => "known",
            3 => "conflict",
            _ => return Err(INVALID_REQUEST),
        };
        let identity_state = if original_title.is_some() {
            "confirmed"
        } else {
            "unresolved"
        };
        let identity_candidate =
            original_title.map(|title| serde_json::json!({"original_title": title}));
        let action = ResourceStage1FactWriteAction::SubmitFactRow {
            identity_state: serde_json::from_value(Value::String(identity_state.to_owned()))
                .map_err(|_| INVALID_REQUEST)?,
            identity_candidate,
            fields: cells,
            classification_state: serde_json::from_value(Value::String(
                classification_state.to_owned(),
            ))
            .map_err(|_| INVALID_REQUEST)?,
            classification_id: Some(classification_id.to_owned()),
        };
        return Ok(ResourceStage1ToolRequest {
            base_revision: 1,
            action: ResourceStage1ToolAction::FactWrite(action),
        });
    }
    if tool_name == ResourceStage1ToolName::FactWrite && arguments.get("fields").is_some() {
        let fields = arguments
            .get("fields")
            .and_then(Value::as_array)
            .ok_or(INVALID_REQUEST)?;
        let original_title = fields
            .iter()
            .find(|field| {
                field.get("field_id").and_then(Value::as_str) == Some("identity.original_title")
            })
            .and_then(|field| field.get("candidate_value"))
            .filter(|value| !value.is_null())
            .cloned();
        let identity_state = if original_title.is_some() {
            "confirmed"
        } else {
            "unresolved"
        };
        let identity_candidate =
            original_title.map(|title| serde_json::json!({"original_title": title}));
        let action: ResourceStage1FactWriteAction = serde_json::from_value(serde_json::json!({
            "kind": "submit_fact_row",
            "identity_state": identity_state,
            "identity_candidate": identity_candidate,
            "fields": arguments.get("fields"),
            "classification_state": arguments.get("classification_state"),
            "classification_id": arguments.get("classification_id"),
        }))
        .map_err(|_| INVALID_REQUEST)?;
        return Ok(ResourceStage1ToolRequest {
            // Internal compatibility member. SubmitFactRow ignores this
            // model-hidden placeholder and compares against the loaded row.
            base_revision: 1,
            action: ResourceStage1ToolAction::FactWrite(action),
        });
    }
    let Some(base_revision) = arguments.get("base_revision").and_then(Value::as_u64) else {
        return Err(INVALID_REQUEST);
    };
    let Some(action) = arguments.get("action").cloned() else {
        return Err(INVALID_REQUEST);
    };
    let tool = serde_json::to_value(tool_name).map_err(|_| SERIALIZATION_FAILED)?;
    let request: ResourceStage1ToolRequest = serde_json::from_value(serde_json::json!({
        "base_revision": base_revision,
        "action": {"tool": tool, "action": action},
    }))
    .map_err(|_| INVALID_REQUEST)?;
    if request.action.tool_name() != tool_name {
        return Err(TOOL_MISMATCH);
    }
    Ok(request)
}

fn stage1_fact_cells_from_model(
    arguments: &Value,
) -> Result<Vec<yichen_contracts::ResourceStage1FactFieldResearchInput>, &'static str> {
    let cells = arguments
        .get("cells")
        .and_then(Value::as_array)
        .ok_or(INVALID_REQUEST)?;
    cells
        .iter()
        .map(|cell| {
            let cell = cell.as_object().ok_or(INVALID_REQUEST)?;
            let field_id = cell
                .get("field_id")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .ok_or(INVALID_REQUEST)?;
            let dirty = cell
                .get("dirty")
                .and_then(Value::as_u64)
                .ok_or(INVALID_REQUEST)?;
            let value = match cell.get("value") {
                Some(Value::String(value)) if value == STAGE1_NO_VALUE_SENTINEL => match dirty {
                    2 | 3 => None,
                    _ => return Err(INVALID_REQUEST),
                },
                Some(value) if value.is_null() => None,
                Some(value) => Some(value.clone()),
                None => return Err(INVALID_REQUEST),
            };
            let sources = stage1_sources_from_model(
                cell.get("source").unwrap_or(&Value::Null),
                dirty == 0,
                dirty == 2,
            )?;
            let (state, completeness, note) = match dirty {
                0 if value.is_some() && !sources.is_empty() => (
                    ResourceStage1FactState::Known,
                    ResourceStage1FactCompleteness::Complete,
                    None,
                ),
                2 if value.is_none() => (
                    ResourceStage1FactState::Unresolved,
                    ResourceStage1FactCompleteness::Unknown,
                    Some("暂无".to_owned()),
                ),
                3 if value.is_some() && !sources.is_empty() => (
                    ResourceStage1FactState::Conflict,
                    ResourceStage1FactCompleteness::Partial,
                    Some("不确定".to_owned()),
                ),
                3 if value.is_none() => (
                    ResourceStage1FactState::Unresolved,
                    ResourceStage1FactCompleteness::Unknown,
                    Some("不确定".to_owned()),
                ),
                _ => return Err(INVALID_REQUEST),
            };
            Ok(yichen_contracts::ResourceStage1FactFieldResearchInput {
                field_id: field_id.to_owned(),
                state,
                candidate_value: value,
                candidate_sources: sources,
                completeness,
                research_note: note,
            })
        })
        .collect()
}

fn stage1_sources_from_model(
    value: &Value,
    forbid_llm: bool,
    allow_no_source_sentinel: bool,
) -> Result<Vec<ResourceStage1FactSource>, &'static str> {
    let locators = match value {
        Value::Null => Vec::new(),
        Value::String(value)
            if allow_no_source_sentinel
                && (value == STAGE1_NO_SOURCE_SENTINEL
                    || value == STAGE1_LEGACY_NO_SOURCE_SENTINEL) =>
        {
            Vec::new()
        }
        Value::String(value)
            if value == STAGE1_NO_SOURCE_SENTINEL || value == STAGE1_LEGACY_NO_SOURCE_SENTINEL =>
        {
            return Err(INVALID_REQUEST);
        }
        Value::String(value) => vec![value.as_str()],
        Value::Array(values) => values
            .iter()
            .map(Value::as_str)
            .collect::<Option<Vec<_>>>()
            .ok_or(INVALID_REQUEST)?,
        _ => return Err(INVALID_REQUEST),
    };
    let mut sources = Vec::with_capacity(locators.len());
    for locator in locators {
        let locator = locator.trim();
        let (kind, title, support_summary) = if locator == "LLM" {
            if forbid_llm {
                return Err(INVALID_REQUEST);
            }
            (
                ResourceStage1FactSourceKind::Llm,
                "LLM".to_owned(),
                "模型已有知识".to_owned(),
            )
        } else if locator.starts_with("https://") || locator.starts_with("http://") {
            (
                ResourceStage1FactSourceKind::Reference,
                locator.to_owned(),
                "支持当前候选值的网络来源".to_owned(),
            )
        } else {
            return Err(INVALID_REQUEST);
        };
        sources.push(ResourceStage1FactSource {
            kind,
            locator: locator.to_owned(),
            title,
            support_summary,
        });
    }
    Ok(sources)
}

fn trusted_call_from_host_request(
    expected_context: Option<&ResourceStage1ToolContext>,
    host_request: &SidecarHostRequest,
) -> Result<ResourceStage1TrustedToolCall, &'static str> {
    if host_request.operation != RESOURCE_STAGE1_HOST_TOOL_OPERATION {
        return Err(INVALID_OPERATION);
    }
    let payload: ResourceStage1HostToolPayload =
        serde_json::from_value(host_request.payload.clone()).map_err(|_| INVALID_REQUEST)?;
    let context = match (expected_context, payload.protected_context.as_ref()) {
        (Some(expected), Some(protected)) if expected != protected => return Err(INVALID_REQUEST),
        (Some(expected), _) => expected,
        (None, Some(protected)) => protected,
        (None, None) => return Err(INVALID_REQUEST),
    };
    context.validate().map_err(|_| INVALID_REQUEST)?;
    if payload.run_id != context.public_run_id {
        return Err(RUN_MISMATCH);
    }
    if payload.tool != payload.request.tool_name() {
        return Err(TOOL_MISMATCH);
    }
    if context.stage != payload.request.action.binding_stage() {
        return Err(STAGE_MISMATCH);
    }
    let request = payload.request;
    let mut trusted_context = context.clone();
    trusted_context.idempotency_key =
        stage1_host_request_idempotency_key(&context.idempotency_key, payload.tool, &request)?;
    Ok(ResourceStage1TrustedToolCall {
        context: trusted_context,
        request,
    })
}

/// Splits one protected binding seed into deterministic, host-derived receipt
/// keys. The Workbench keeps the protected context fixed for its whole long
/// task, while a binding may legitimately perform multiple different writes.
/// Equal model requests replay one receipt; any changed action or payload gets
/// a distinct key without exposing a model-controlled idempotency namespace.
fn stage1_host_request_idempotency_key(
    protected_seed: &str,
    tool: ResourceStage1ToolName,
    request: &ResourceStage1ToolRequest,
) -> Result<String, &'static str> {
    let encoded = serde_json::to_vec(request).map_err(|_| SERIALIZATION_FAILED)?;
    let mut hasher = Sha256::new();
    hasher.update(b"resource.stage1.host_tool.idempotency.v1\0");
    hasher.update(protected_seed.as_bytes());
    hasher.update(b"\0");
    hasher.update(
        serde_json::to_string(&tool)
            .map_err(|_| SERIALIZATION_FAILED)?
            .as_bytes(),
    );
    hasher.update(b"\0");
    hasher.update(encoded);
    Ok(format!("stage1req_{:x}", hasher.finalize()))
}

fn map_storage_error(call: &ResourceStage1TrustedToolCall, error: ResourceIdentityError) -> String {
    let base = match error.kind() {
        ResourceIdentityErrorKind::StorageUnavailable
        | ResourceIdentityErrorKind::StorageIntegrity => STORAGE_UNAVAILABLE,
        ResourceIdentityErrorKind::InvalidRecord
        | ResourceIdentityErrorKind::RevisionConflict
        | ResourceIdentityErrorKind::BindingConflict
        | ResourceIdentityErrorKind::ReviewPending
        | ResourceIdentityErrorKind::LocationConflict
        | ResourceIdentityErrorKind::CatalogConflict
        | ResourceIdentityErrorKind::BatchConflict => STORAGE_REJECTED,
    };
    let mut code = format!("{base}.{:?}", error.kind()).to_ascii_lowercase();
    code.push_str(".a.");
    code.push_str(stage1_action_kind(call));
    if let Some(invariant_code) = error.invariant_code() {
        code.push_str(".i.");
        code.push_str(invariant_code);
        if let Some(field_path) = error.field_path().and_then(|path| path.rsplit('.').next()) {
            code.push_str(".f.");
            code.push_str(field_path);
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use yichen_contracts::{
        ResourceStage1BoundaryReadAction, ResourceStage1RunBindingStage, ResourceStage1ToolAction,
    };

    use super::*;

    fn context() -> ResourceStage1ToolContext {
        ResourceStage1ToolContext {
            owner_id: "person_1".to_owned(),
            session_id: "session_1".to_owned(),
            generation: 1,
            binding_id: "binding_1".to_owned(),
            public_run_id: "run_1".to_owned(),
            target_id: "target_1".to_owned(),
            stage: ResourceStage1RunBindingStage::Boundary,
            private_token: "opaque-private-token".to_owned(),
            source_fence_sha256: "a".repeat(64),
            idempotency_key: "idempotency_1".to_owned(),
            expires_at_unix_ms: 1_000,
        }
    }

    fn boundary_request() -> ResourceStage1ToolRequest {
        ResourceStage1ToolRequest {
            base_revision: 1,
            action: ResourceStage1ToolAction::BoundaryRead(
                ResourceStage1BoundaryReadAction::Context,
            ),
        }
    }

    fn host_request(payload: Value) -> SidecarHostRequest {
        SidecarHostRequest {
            protocol_version: yichen_contracts::SIDECAR_PROTOCOL_VERSION,
            parent_request_id: "sidecar_request_1".to_owned(),
            gateway_request_id: "gateway_request_1".to_owned(),
            operation: RESOURCE_STAGE1_HOST_TOOL_OPERATION.to_owned(),
            payload,
        }
    }

    fn package_host_request(payload: Value) -> SidecarHostRequest {
        SidecarHostRequest {
            protocol_version: yichen_contracts::SIDECAR_PROTOCOL_VERSION,
            parent_request_id: "sidecar_request_1".to_owned(),
            gateway_request_id: "gateway_request_1".to_owned(),
            operation: LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION.to_owned(),
            payload,
        }
    }

    #[test]
    fn generic_package_call_exposes_only_the_business_boundary_action() {
        let context = context();
        let call = trusted_package_tool_call_from_host_request(
            None,
            &package_host_request(json!({
                "handler_ref": "resource.stage1.read_directory",
                "arguments": {
                    "relative_path": ".",
                },
                "protected_context": context,
                "execution_authority": {
                    "authority_id": "tool-authority-1",
                    "expires_at_unix_ms": 900,
                },
            })),
            10,
        )
        .expect("generic package call should be accepted");
        let ResourceStage1HostDispatchCall::BusinessBoundary { context, action } = call else {
            panic!("business boundary handler must not expose the legacy tool request")
        };
        assert_eq!(context.public_run_id, "run_1");
        assert_eq!(context.expires_at_unix_ms, 900);
        let ResourceStage1BusinessBoundaryAction::ReadDirectory { relative_path } = action else {
            panic!("read_directory must keep its business argument")
        };
        assert_eq!(relative_path, ".");
    }

    #[test]
    fn generic_package_call_rejects_expired_execution_authority() {
        let rejected = trusted_package_tool_call_from_host_request(
            None,
            &package_host_request(json!({
                "handler_ref": "resource.stage1.read_directory",
                "arguments": {
                    "relative_path": ".",
                },
                "protected_context": context(),
                "execution_authority": {
                    "authority_id": "tool-authority-expired",
                    "expires_at_unix_ms": 20,
                },
            })),
            20,
        );
        let Err(rejected) = rejected else {
            panic!("expired authority must not reach storage");
        };
        assert_eq!(rejected, INVALID_REQUEST);
    }

    #[test]
    fn business_structure_rejects_non_force_empty_duplicate_and_parent_child_selection() {
        assert!(validate_business_selected_paths(&[], false).is_err());
        validate_business_selected_paths(&[], true)
            .expect("trusted force authority may clear the formal roster");
        assert!(
            validate_business_selected_paths(&["a".to_owned(), "a".to_owned()], false).is_err()
        );
        assert!(
            validate_business_selected_paths(
                &["漫画".to_owned(), "漫画/第一卷".to_owned()],
                false,
            )
            .is_err()
        );
        validate_business_selected_paths(
            &["官方漫画/甘比尔湾.zip".to_owned(), "同人图".to_owned()],
            false,
        )
        .expect("input order is not part of the business contract");
        let non_adjacent_overlap = ["a", "a-keep.txt", "a/b.txt"].map(str::to_owned);
        assert!(validate_business_selected_paths(&non_adjacent_overlap, false)
            .unwrap_err()
            .starts_with(BOUNDARY_SELECTION_OVERLAP));
    }

    #[test]
    fn force_empty_structure_requires_an_empty_visible_source_roster() {
        validate_business_empty_selection_source(&[], false)
            .expect("only the ignored credential remains");
        assert!(validate_business_empty_selection_source(&[], true).is_err());
        validate_business_empty_selection_source(&["resource.txt".to_owned()], true)
            .expect("non-empty choices use the normal path validation");
    }

    #[test]
    fn business_structure_expands_only_selected_path_ancestors() {
        let ancestors = business_selected_ancestor_directories(&[
            "官方漫画/吹雪加油/第1卷.pdf".to_owned(),
            "官方小说/阳炎拔锚.doc".to_owned(),
        ]);
        assert_eq!(
            ancestors,
            vec![
                "官方小说".to_owned(),
                "官方漫画".to_owned(),
                "官方漫画/吹雪加油".to_owned(),
            ]
        );
    }

    #[test]
    fn dirty_three_classification_keeps_the_selected_dynamic_candidate() {
        let request = stage1_request_from_model_arguments(
            ResourceStage1ToolName::FactWrite,
            &json!({
                "cells": [{
                    "field_id": "identity.original_title",
                    "value": "艦隊これくしょん",
                    "dirty": 3,
                    "source": "LLM"
                }],
                "classification": {
                    "value": "official_game",
                    "dirty": 3,
                    "source": "LLM"
                }
            }),
        )
        .expect("dirty 3 is an approvable uncertain candidate");
        let ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::SubmitFactRow {
            classification_state,
            classification_id,
            ..
        }) = request.action
        else {
            panic!("new fact adapter must submit one complete row")
        };
        assert_eq!(
            classification_state,
            yichen_contracts::ResourceStage1ClassificationState::Conflict
        );
        assert_eq!(classification_id.as_deref(), Some("official_game"));
    }

    #[test]
    fn fact_wire_sentinels_lower_only_at_the_stage1_host_boundary() {
        let request = stage1_request_from_model_arguments(
            ResourceStage1ToolName::FactWrite,
            &json!({
                "cells": [
                    {
                        "field_id": "identity.original_title",
                        "value": "示例作品",
                        "dirty": 3,
                        "source": "LLM"
                    },
                    {
                        "field_id": "identity.edition_or_version",
                        "value": "暂无",
                        "dirty": 2,
                        "source": "暂无"
                    }
                ],
                "classification": {
                    "value": "resource.document",
                    "dirty": 3,
                    "source": "LLM"
                }
            }),
        )
        .expect("the model-facing sentinels must lower before the internal contract");
        let ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::SubmitFactRow {
            fields,
            ..
        }) = request.action
        else {
            panic!("new fact adapter must submit one complete row")
        };
        let unavailable = fields
            .iter()
            .find(|field| field.field_id == "identity.edition_or_version")
            .expect("unavailable field");
        assert_eq!(unavailable.state, ResourceStage1FactState::Unresolved);
        assert!(unavailable.candidate_value.is_none());
        assert!(unavailable.candidate_sources.is_empty());
        assert_eq!(unavailable.research_note.as_deref(), Some("暂无"));
    }

    #[test]
    fn frozen_v4_no_source_sentinel_remains_accepted() {
        let request = stage1_request_from_model_arguments(
            ResourceStage1ToolName::FactWrite,
            &json!({
                "cells": [{
                    "field_id": "identity.edition_or_version",
                    "value": "暂无",
                    "dirty": 2,
                    "source": "无来源"
                }],
                "classification": {
                    "value": "resource.document",
                    "dirty": 3,
                    "source": "LLM"
                }
            }),
        )
        .expect("frozen Stage 1 v4 source sentinel remains lowerable");
        let ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::SubmitFactRow {
            fields,
            ..
        }) = request.action
        else {
            panic!("legacy wire must still lower to the current internal action")
        };
        assert!(fields[0].candidate_value.is_none());
        assert!(fields[0].candidate_sources.is_empty());
    }

    #[test]
    fn frozen_v3_json_null_fact_wire_remains_accepted() {
        let request = stage1_request_from_model_arguments(
            ResourceStage1ToolName::FactWrite,
            &json!({
                "cells": [{
                    "field_id": "identity.edition_or_version",
                    "value": null,
                    "dirty": 2,
                    "source": null
                }],
                "classification": {
                    "value": "resource.document",
                    "dirty": 3,
                    "source": "LLM"
                }
            }),
        )
        .expect("frozen Stage 1 v3 runs must keep their old wire contract");
        let ResourceStage1ToolAction::FactWrite(ResourceStage1FactWriteAction::SubmitFactRow {
            fields,
            ..
        }) = request.action
        else {
            panic!("legacy wire must still lower to the current internal action")
        };
        assert!(fields[0].candidate_value.is_none());
        assert!(fields[0].candidate_sources.is_empty());
    }

    #[test]
    fn fact_wire_sentinels_are_rejected_outside_their_declared_states() {
        for arguments in [
            json!({
                "cells": [{
                    "field_id": "identity.original_title",
                    "value": "暂无",
                    "dirty": 0,
                    "source": "https://example.test/source"
                }],
                "classification": {
                    "value": "resource.document",
                    "dirty": 3,
                    "source": "LLM"
                }
            }),
            json!({
                "cells": [{
                    "field_id": "identity.original_title",
                    "value": "候选作品",
                    "dirty": 3,
                    "source": "无来源"
                }],
                "classification": {
                    "value": "resource.document",
                    "dirty": 3,
                    "source": "LLM"
                }
            }),
            json!({
                "cells": [{
                    "field_id": "identity.original_title",
                    "value": "候选作品",
                    "dirty": 3,
                    "source": "LLM"
                }],
                "classification": {
                    "value": "resource.document",
                    "dirty": 3,
                    "source": "无来源"
                }
            }),
        ] {
            assert!(
                stage1_request_from_model_arguments(ResourceStage1ToolName::FactWrite, &arguments)
                    .is_err()
            );
        }
    }

    #[test]
    fn injects_the_exact_protected_context_after_validating_model_payload() {
        let context = context();
        let request = boundary_request();
        let call = trusted_call_from_host_request(
            Some(&context),
            &host_request(json!({
                "run_id": "run_1",
                "tool": "boundary_read",
                "request": request,
            })),
        )
        .expect("model payload should be accepted");

        let mut expected_context = context.clone();
        expected_context.idempotency_key = stage1_host_request_idempotency_key(
            &context.idempotency_key,
            ResourceStage1ToolName::BoundaryRead,
            &boundary_request(),
        )
        .expect("request key");
        assert!(call.context == expected_context);
        assert_eq!(call.request, boundary_request());
    }

    #[test]
    fn recovered_route_accepts_only_the_sidecar_protected_context() {
        let protected_context = context();
        let call = trusted_call_from_host_request(
            None,
            &host_request(json!({
                "run_id": "run_1",
                "tool": "boundary_read",
                "request": boundary_request(),
                "protected_context": protected_context,
            })),
        )
        .expect("the persisted sidecar context should restore the trusted call");
        assert_ne!(call.context.idempotency_key, context().idempotency_key);

        let missing = trusted_call_from_host_request(
            None,
            &host_request(json!({
                "run_id": "run_1",
                "tool": "boundary_read",
                "request": boundary_request(),
            })),
        )
        .err()
        .expect("a recovered route cannot invent a protected context");
        assert_eq!(missing, INVALID_REQUEST);
    }

    #[test]
    fn rejects_any_attempt_to_select_another_run_or_tool() {
        let context = context();
        let request = boundary_request();
        let run_error = trusted_call_from_host_request(
            Some(&context),
            &host_request(json!({
                "run_id": "run_other",
                "tool": "boundary_read",
                "request": request,
            })),
        )
        .err()
        .expect("another public run must not reuse this protected context");
        assert_eq!(run_error, RUN_MISMATCH);

        let tool_error = trusted_call_from_host_request(
            Some(&context),
            &host_request(json!({
                "run_id": "run_1",
                "tool": "fact_read",
                "request": boundary_request(),
            })),
        )
        .err()
        .expect("declared tool must match the fixed action shape");
        assert_eq!(tool_error, TOOL_MISMATCH);
    }

    #[test]
    fn rejects_a_tool_from_another_stage_before_it_reaches_storage() {
        let context = context();
        let fact_request = ResourceStage1ToolRequest {
            base_revision: 1,
            action: ResourceStage1ToolAction::FactRead(
                yichen_contracts::ResourceStage1FactReadAction::Context,
            ),
        };
        let stage_error = trusted_call_from_host_request(
            Some(&context),
            &host_request(json!({
                "run_id": "run_1",
                "tool": "fact_read",
                "request": fact_request,
            })),
        )
        .err()
        .expect("the boundary context cannot invoke a research tool");
        assert_eq!(stage_error, STAGE_MISMATCH);
    }

    #[test]
    fn rejects_unknown_payload_fields_and_non_stage1_operations() {
        let context = context();
        let invalid_payload = trusted_call_from_host_request(
            Some(&context),
            &host_request(json!({
                "run_id": "run_1",
                "tool": "boundary_read",
                "request": boundary_request(),
                "private_token": "model-supplied-token",
            })),
        )
        .err()
        .expect("the model cannot supply protected context fields");
        assert_eq!(invalid_payload, INVALID_REQUEST);

        let mut request = host_request(json!({}));
        request.operation = "xingshi.cognition.context".to_owned();
        let operation_error = trusted_call_from_host_request(Some(&context), &request)
            .err()
            .expect("non-Stage-1 operation must be rejected");
        assert_eq!(operation_error, INVALID_OPERATION);
    }

    #[test]
    fn derives_stable_per_request_keys_from_one_protected_binding_seed() {
        let seed = context().idempotency_key;
        let request = boundary_request();
        let replay = stage1_host_request_idempotency_key(
            &seed,
            ResourceStage1ToolName::BoundaryRead,
            &request,
        )
        .expect("first request key");
        let same_request = stage1_host_request_idempotency_key(
            &seed,
            ResourceStage1ToolName::BoundaryRead,
            &request,
        )
        .expect("replayed request key");
        let mut next_request = request.clone();
        next_request.base_revision += 1;
        let changed_request = stage1_host_request_idempotency_key(
            &seed,
            ResourceStage1ToolName::BoundaryRead,
            &next_request,
        )
        .expect("changed request key");
        let changed_tool =
            stage1_host_request_idempotency_key(&seed, ResourceStage1ToolName::FactRead, &request)
                .expect("changed tool key");

        assert_eq!(replay, same_request);
        assert_ne!(replay, changed_request);
        assert_ne!(replay, changed_tool);
        assert!(replay.starts_with("stage1req_"));
    }

    #[test]
    fn fact_write_projection_preserves_business_disposition_for_workbench_repair() {
        let issue = ResourceStage1ToolValidationIssue {
            code: "fact_value_invalid".to_owned(),
            message: "repair the reported cell".to_owned(),
            path: Some("cells.0.value".to_owned()),
            blocking_component: Some("tool_arguments".to_owned()),
            expected_value: None,
            repair_hint_code: Some("repair_validation_failure".to_owned()),
        };
        let rejected = stage1_fact_write_business_result(ResourceStage1ToolResult {
            tool: ResourceStage1ToolName::FactWrite,
            disposition: ResourceStage1ToolResultDisposition::ValidationFailed,
            current_revision: 3,
            receipt: None,
            issues: vec![issue.clone()],
            read_page: None,
        });

        assert_eq!(rejected["accepted"], json!(false));
        assert_eq!(rejected["disposition"], json!("validation_failed"));
        assert_eq!(rejected["issues"][0]["code"], json!(issue.code));
        assert_eq!(
            rejected["issues"][0]["path"],
            json!(issue.path.expect("issue path"))
        );

        let applied = stage1_fact_write_business_result(ResourceStage1ToolResult {
            tool: ResourceStage1ToolName::FactWrite,
            disposition: ResourceStage1ToolResultDisposition::Applied,
            current_revision: 4,
            receipt: None,
            issues: Vec::new(),
            read_page: None,
        });
        assert_eq!(applied["accepted"], json!(true));
        assert_eq!(applied["disposition"], json!("applied"));
    }

    #[test]
    fn invalid_model_boundary_selector_is_returned_as_a_correctable_result() {
        let call = ResourceStage1TrustedToolCall {
            context: context(),
            request: ResourceStage1ToolRequest {
                base_revision: 3,
                action: ResourceStage1ToolAction::BoundaryRead(
                    ResourceStage1BoundaryReadAction::InspectDirectory {
                        node_ref: "stale_node_ref".to_owned(),
                        cursor: None,
                        page_size: 128,
                    },
                ),
            },
        };

        assert!(
            recoverable_boundary_read_rejection(&call, ResourceIdentityErrorKind::InvalidRecord)
                .is_none(),
            "storage invariants must remain host failures"
        );

        let result =
            recoverable_boundary_read_rejection(&call, ResourceIdentityErrorKind::BindingConflict)
                .expect("model selector errors must stay inside the tool session");

        assert_eq!(
            result.disposition,
            ResourceStage1ToolResultDisposition::ValidationFailed
        );
        assert_eq!(result.current_revision, 3);
        assert_eq!(result.issues[0].code, "invalid_boundary_selector_or_cursor");
        result.validate().expect("correctable result contract");
    }

    #[test]
    fn context_or_storage_integrity_failures_remain_host_failures() {
        let call = ResourceStage1TrustedToolCall {
            context: context(),
            request: boundary_request(),
        };

        assert!(
            recoverable_boundary_read_rejection(&call, ResourceIdentityErrorKind::BindingConflict)
                .is_none()
        );
        assert!(
            recoverable_boundary_read_rejection(&call, ResourceIdentityErrorKind::StorageIntegrity)
                .is_none()
        );
    }

    fn structure_attempt_request(operation: &str, handler_ref: &str, arguments: Value) -> Value {
        let mut payload = json!({
            "kind": "attempt",
            "request": {
                "schema_version": "1.0",
                "operation": operation,
                "package_id": RESOURCE_STRUCTURE_PACKAGE_ID,
                "package_version": RESOURCE_STRUCTURE_PACKAGE_VERSION,
                "package_digest": RESOURCE_STRUCTURE_PACKAGE_DIGEST,
                "handler_ref": handler_ref,
                "host_operation": LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION,
                "attempt_ref": "attempt-resource-structure-1",
                "idempotency_key": "resource-structure-idempotency-1",
                "effect_receipt_ref": null,
                "current_owner_epoch": "0123456789abcdef0123456789abcdef",
                "arguments": arguments,
                "execution_id": "execution-resource-structure-1",
                "generation": 1,
                "step_id": "step-resource-structure-1",
                "controller_request_sha256": "a".repeat(64),
                "timeout_ms": 120_000,
            },
            "public_execution_ref": format!("task:{}", "c".repeat(64)),
            "external_task_ref": "run_1",
        });
        sign_structure_request(&mut payload["request"]);
        payload
    }

    fn sign_structure_request(request: &mut Value) {
        request.as_object_mut().unwrap().remove("request_sha256");
        request["request_sha256"] = json!(pdi_relay_canonical_sha256(request).unwrap());
    }

    fn structure_host_request(payload: Value) -> SidecarHostRequest {
        SidecarHostRequest {
            protocol_version: yichen_contracts::SIDECAR_PROTOCOL_VERSION,
            parent_request_id: "llm-workbench-resource-structure:run_1".to_owned(),
            gateway_request_id: "gateway-resource-structure-1".to_owned(),
            operation: LLM_WORKBENCH_TOOL_PACKAGES_CALL_OPERATION.to_owned(),
            payload,
        }
    }

    #[test]
    fn structure_v2_attempt_accepts_only_exact_task_route_and_three_handlers() {
        let request = structure_host_request(structure_attempt_request(
            "execute",
            "resource.structure.read_directory",
            json!({"relative_path": "."}),
        ));
        let payload: ResourceStructureHostAttemptPayload =
            serde_json::from_value(request.payload.clone()).expect("valid payload");
        validate_resource_structure_host_attempt(&request, &context(), &payload)
            .expect("exact task route must be accepted");
        let ResourceStage1BusinessBoundaryAction::ReadDirectory { relative_path } =
            resource_structure_action_from_request(&payload.request).expect("known handler")
        else {
            panic!("read handler must remain a directory action")
        };
        assert_eq!(relative_path, ".");

        let mut wrong_route = request.clone();
        wrong_route.parent_request_id = "llm-workbench-resource-structure:other".to_owned();
        assert!(
            validate_resource_structure_host_attempt(&wrong_route, &context(), &payload).is_err()
        );

        let unknown = structure_host_request(structure_attempt_request(
            "execute",
            "resource.stage1.submit_fact_row",
            json!({}),
        ));
        let unknown_payload: ResourceStructureHostAttemptPayload =
            serde_json::from_value(unknown.payload.clone()).expect("shape remains valid");
        assert!(
            validate_resource_structure_host_attempt(&unknown, &context(), &unknown_payload)
                .is_err()
        );
    }

    #[test]
    fn structure_query_and_reconcile_use_the_standard_empty_argument_shape() {
        for operation in ["query", "reconcile"] {
            let request = structure_host_request(structure_attempt_request(
                operation,
                "resource.structure.complete_structure",
                json!({}),
            ));
            let payload: ResourceStructureHostAttemptPayload =
                serde_json::from_value(request.payload.clone()).expect("valid payload");
            validate_resource_structure_host_attempt(&request, &context(), &payload)
                .expect("standard observation operation must be accepted");

            let request = structure_host_request(structure_attempt_request(
                operation,
                "resource.structure.complete_structure",
                json!({"selected_paths": ["documents"]}),
            ));
            let payload = ResourceStructureHostAttemptPayload::deserialize(&request.payload)
                .expect("shape remains valid");
            assert!(validate_resource_structure_host_attempt(&request, &context(), &payload).is_err());
        }
    }

    #[test]
    fn structure_current_attempt_rejects_legacy_mixed_or_tampered_wire() {
        let fixture = structure_attempt_request(
            "execute",
            "resource.structure.complete_structure",
            json!({"selected_paths": ["documents"]}),
        );
        let mut legacy = fixture.clone();
        legacy["request"].as_object_mut().unwrap().remove("current_owner_epoch");
        legacy["request"]["effect_receipt_ref"] = json!("legacy-effect-receipt");
        sign_structure_request(&mut legacy["request"]);
        assert!(ResourceStructureHostAttemptPayload::deserialize(&legacy).is_err());

        for (field, value, resign) in [
            ("current_owner_epoch", json!(""), true),
            ("current_owner_epoch", json!("a".repeat(193)), true),
            ("current_owner_epoch", json!("different-owner-epoch"), false),
            ("effect_receipt_ref", json!("legacy-effect-receipt"), true),
            ("timeout_ms", json!(0), true),
            ("timeout_ms", json!(RESOURCE_STRUCTURE_MAX_TOOL_TIMEOUT_MS + 1), true),
            ("arguments", json!({"selected_paths": ["other"]}), false),
        ] {
            let mut tampered = fixture.clone();
            tampered["request"][field] = value;
            if resign {
                sign_structure_request(&mut tampered["request"]);
            }
            let request = structure_host_request(tampered);
            let payload = ResourceStructureHostAttemptPayload::deserialize(&request.payload)
                .expect("shape remains valid");
            assert!(
                validate_resource_structure_host_attempt(&request, &context(), &payload).is_err(),
                "unexpected acceptance of {field}",
            );
        }
    }

    #[test]
    fn structure_domain_choice_errors_are_structured_model_feedback() {
        let response = resource_structure_error_response(
            "resource.stage1.boundary.selection_parent_child_overlap: a contains a/b",
        );
        assert_eq!(response["outcome"]["status"], json!("succeeded"));
        assert_eq!(response["accepted"], json!(false));
        assert_eq!(response["disposition"], json!("validation_failed"));
        assert_eq!(response["issues"][0]["field_path"], json!("selected_paths"));
        assert_eq!(response["issues"][0]["correctable"], json!(true));

        let changed = resource_structure_error_response(BOUNDARY_SOURCE_CHANGED);
        assert_eq!(changed["disposition"], json!("revision_conflict"));
        assert_eq!(changed["outcome"]["status"], json!("succeeded"));
    }

    #[test]
    fn structure_success_is_a_business_result_not_a_task_terminal_signal() {
        let response = resource_structure_success_response(json!({
            "accepted": true,
            "resource_item_count": 1,
            "selected_paths": ["documents"],
        }));
        assert_eq!(response["outcome"]["status"], json!("succeeded"));
        assert_eq!(response["disposition"], json!("applied"));
        assert!(response.get("terminal_disposition").is_none());
        assert!(response.get("lifecycle_state").is_none());
    }
}
