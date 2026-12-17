//! Private desktop adapter for the Stage 1 direct A/B/C chain.
//!
//! This module has no public Tauri command. It is the narrow runtime bridge
//! selected by the resource executor for a direct Stage 1 batch, between the
//! pure resource state machine, its durable Postgres rows, and the existing
//! public Workbench `llm.run.*` port. Model text never enters this module.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use yichen_contracts::{
    LLM_WORKBENCH_RUN_GET_OPERATION, LLM_WORKBENCH_RUN_MAX_LIST_LIMIT, LlmWorkbenchRunListRequest,
    LlmWorkbenchRunReference, LlmWorkbenchRunSnapshot, LlmWorkbenchRunState,
    ResourceManagerIndexControlState, ResourceStage1RunBinding, ResourceStage1RunBindingStage,
    ResourceStage1RunBindingState,
};
use yichen_resource::resource_boundary_index::{
    ResourceBoundaryIndexErrorKind, scan_resource_boundary_stage1_snapshot,
    verify_resource_boundary_stage1_preview_fence,
};
use yichen_resource::stage1_direct::{
    Stage1DirectBindingFactoryInput, Stage1DirectScheduleAction, Stage1DirectScheduleSnapshot,
    Stage1SessionCommand, Stage1SessionLifecycle, Stage1WorkbenchRunDisposition,
    Stage1WorkbenchRunObservation, build_stage1_direct_target_summary,
    next_stage1_direct_schedule_action, plan_stage1_direct_workbench_run,
    prepare_stage1_direct_binding, validate_stage1_direct_binding_for_workbench_plan,
};
use yichen_resource::workbench_cancel_outbox::{
    WorkbenchCancelEnqueueRequest, WorkbenchCancelTargetKind,
};
use yichen_resource::{
    AbandonPreparedStage1DirectBindingForRecoveryRequest, PostgresResourceIdentityStore,
    ReconcileStage1DirectWorkbenchForIndexRunRequest, ResourceIdentityErrorKind,
    Stage1DirectBindingRevisionHead, Stage1DirectRuntimeSnapshot,
    Stage1DirectSessionIndexRunLookup, SubmitStage1DirectBindingForIndexRunRequest,
};

use crate::ipc;
use crate::auth::DesktopIdentityState;
use crate::llm_workbench::{
    DesktopLlmWorkbenchRuntimeBridge, LlmWorkbenchBackgroundHostRequestHandler,
    LlmWorkbenchBackgroundHostRoute, NativeWorkbenchSession,
};
use crate::resource_stage1_tool_gateway::{
    ResourceStage1BoundaryScanContext, ResourceStage1HostToolDispatcher,
};

mod structure_task;
pub(crate) use structure_task::structure_prompt_preview;

fn stage1_direct_debug(event: &str, detail: impl std::fmt::Debug) {
    if std::env::var_os("YICHEN_RESOURCE_INDEX_DEBUG").is_some() {
        eprintln!("[resource-stage1-direct] {event}: {detail:?}");
    }
}

const RUNTIME_CLOCK_UNAVAILABLE: &str = "resource.stage1_direct.runtime_clock_unavailable";
const RUNTIME_GATE_UNAVAILABLE: &str = "resource.stage1_direct.runtime_gate_unavailable";
const RUNTIME_STORAGE_UNAVAILABLE: &str = "resource.stage1_direct.runtime_storage_unavailable";
const RUNTIME_STATE_INVALID: &str = "resource.stage1_direct.runtime_state_invalid";
const RUNTIME_RANDOM_UNAVAILABLE: &str = "resource.stage1_direct.runtime_random_unavailable";
const RUNTIME_BOUNDARY_UNAVAILABLE: &str = "resource.stage1_direct.runtime_boundary_unavailable";
pub(crate) const RESOURCE_STAGE1_TASK_TIMEOUT_CODE: &str = "resource.stage1.task_timeout";

const STAGE1_DIRECT_AUTHORITY_TTL_MS: u64 = 24 * 60 * 60 * 1_000;
const STAGE1_WORKBENCH_CONTROL_TIMEOUT: Duration = Duration::from_secs(2);

/// Trusted input from the future resource executor. It is deliberately not
/// serializable and has no user-supplied run or session identifier.
pub(crate) struct ResourceStage1DirectRuntimeRequest {
    pub owner_id: String,
    pub workspace_id: String,
    pub batch_id: String,
    pub parent_run_id: String,
    pub resource_id: u64,
    pub generation: u64,
    pub runtime_session_id: String,
    pub parent_worker_id: String,
    pub stage1_started_at_unix_ms: u64,
    pub task_timeout_seconds: u64,
    pub package_root: PathBuf,
    pub ignored_root_entry_names: Vec<String>,
    /// Structure-only batches stop after the boundary determination commits
    /// the formal structure; facts run in a later batch.
    pub stage1_structure_only: bool,
    /// Trusted parent-batch policy. This never crosses the Workbench prompt or
    /// tool arguments; the host uses it only to authorize an empty structure.
    pub force_structure_rebuild: bool,
}

impl ResourceStage1DirectRuntimeRequest {
    fn lookup(&self) -> Stage1DirectSessionIndexRunLookup<'_> {
        Stage1DirectSessionIndexRunLookup {
            owner_id: &self.owner_id,
            batch_id: &self.batch_id,
            parent_run_id: &self.parent_run_id,
            resource_id: self.resource_id,
            generation: self.generation,
            expected_runtime_session_id: Some(&self.runtime_session_id),
            expected_worker_id: Some(&self.parent_worker_id),
            expected_stage1_started_at_unix_ms: Some(self.stage1_started_at_unix_ms),
        }
    }

    fn gate_key(&self) -> String {
        format!(
            "{}:{}:{}:{}:{}",
            self.owner_id, self.batch_id, self.parent_run_id, self.resource_id, self.generation
        )
    }
}

/// One safe result from a single scheduler pass. Waiting is a normal state for
/// Planning/Running/Reviewing Workbench tasks and is never a retry signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResourceStage1DirectRuntimeOutcome {
    NoSession,
    Deferred,
    Waiting,
    Paused,
    Advanced,
    Cancelled,
    SourceChanged,
    Failed,
    TimedOut,
}

/// A prepared binding owns the private submission material only until its
/// first Workbench submit. Once submitted, the persistent Workbench host owns
/// that protected context and this registry retains only route metadata.
#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
enum Stage1DirectAuthority {
    Prepared {
        context: yichen_contracts::ResourceStage1ToolContext,
        plan: yichen_contracts::LlmWorkbenchRunSubmitRequest,
        prompt_sha256: String,
        input_sha256: String,
    },
    Routed {
        session_id: String,
        route: LlmWorkbenchBackgroundHostRoute,
        sidecar_process_id: u32,
    },
}

struct Stage1DirectExecutionGate<'a> {
    gates: &'a Mutex<BTreeSet<String>>,
    key: String,
}

impl Drop for Stage1DirectExecutionGate<'_> {
    fn drop(&mut self) {
        if let Ok(mut gates) = self.gates.lock() {
            gates.remove(&self.key);
        }
    }
}

enum Stage1AuthorityAvailability {
    Available,
    Recoverable,
    MissingPreparedAuthority,
    WorkbenchUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage1AuthorityKind {
    Prepared,
    Routed,
    Missing,
}

impl Stage1DirectAuthority {
    fn session_id(&self) -> &str {
        match self {
            Self::Prepared { context, .. } => &context.session_id,
            Self::Routed { session_id, .. } => session_id,
        }
    }

    fn kind(&self) -> Stage1AuthorityKind {
        match self {
            Self::Prepared { .. } => Stage1AuthorityKind::Prepared,
            Self::Routed { .. } => Stage1AuthorityKind::Routed,
        }
    }
}

/// Authority and dispatch witnesses survive connection replacement, not logout.
#[derive(Default)]
pub(crate) struct Stage1DirectSessionState {
    authorities: Mutex<BTreeMap<String, Stage1DirectAuthority>>,
    execution_gates: Mutex<BTreeSet<String>>,
    live_structure_sessions: Mutex<BTreeMap<String, NativeWorkbenchSession>>,
    structure_report_scan_offset: AtomicUsize,
}

/// A single pass must read and advance through the same store as its claim.
pub(crate) struct ResourceStage1DirectRuntime {
    store: Arc<PostgresResourceIdentityStore>,
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    state: Arc<Stage1DirectSessionState>,
}

impl ResourceStage1DirectRuntime {
    pub(crate) fn new(
        store: Arc<PostgresResourceIdentityStore>,
        workbench: DesktopLlmWorkbenchRuntimeBridge,
        state: Arc<Stage1DirectSessionState>,
    ) -> Self {
        Self { store, workbench, state }
    }

    #[cfg(test)]
    pub(crate) fn hold_gate_for_test(&self, request: &ResourceStage1DirectRuntimeRequest) -> impl Drop + '_ {
        self.try_acquire_execution_gate(request.gate_key()).unwrap().expect("free test gate")
    }

    /// Runs one bounded scheduler action. The future executor may call this
    /// after its normal activity refresh; no timer or nested polling loop is
    /// introduced here.
    pub(crate) fn run_once(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        identity: &DesktopIdentityState,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        if request.stage1_structure_only {
            return self.run_structure_task_once(request, identity);
        }
        if !crate::resource_manager::LOCAL_INDEX_STAGE1_FACTS_ENABLED {
            return Err(crate::resource_manager::INDEX_LEGACY_EXECUTION_DISABLED);
        }
        // A durable parent cancellation wins before either the watchdog or
        // the local execution gate. A provider submit/get can retain that
        // gate, but it must never keep the local resource session visible as
        // `Cancelling` after the user has already revoked its authority.
        let lookup = request.lookup();
        let Some(preflight) = self
            .store
            .load_stage1_direct_runtime_snapshot_for_index_run(lookup)
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?
        else {
            return Ok(ResourceStage1DirectRuntimeOutcome::NoSession);
        };
        let preflight_now_unix_ms = current_runtime_now(&preflight)?;
        if preflight.parent_control_state == ResourceManagerIndexControlState::CancelRequested
            || preflight.session.status == yichen_contracts::ResourceStage1SessionStatus::Cancelling
        {
            let cancelled_runtime =
                self.synchronize_parent_control(request, preflight.clone(), preflight_now_unix_ms)?;
            if let Some(outcome) =
                self.local_parent_cancellation_outcome(request, &cancelled_runtime)?
            {
                return Ok(outcome);
            }
        }
        if stage1_task_deadline_expired(
            &preflight.session,
            request.task_timeout_seconds,
            preflight_now_unix_ms,
        ) {
            return self.expire_timed_out_session(request, &preflight, preflight_now_unix_ms);
        }
        let Some(_gate) = self.try_acquire_execution_gate(request.gate_key())? else {
            return Ok(ResourceStage1DirectRuntimeOutcome::Deferred);
        };
        let Some(runtime) = self
            .store
            .load_stage1_direct_runtime_snapshot_for_index_run(request.lookup())
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?
        else {
            return Ok(ResourceStage1DirectRuntimeOutcome::NoSession);
        };
        let now_unix_ms = current_runtime_now(&runtime)?;
        let runtime = self.synchronize_parent_control(request, runtime, now_unix_ms)?;
        if let Some(outcome) = self.local_parent_cancellation_outcome(request, &runtime)? {
            return Ok(outcome);
        }
        if stage1_task_deadline_expired(
            &runtime.session,
            request.task_timeout_seconds,
            current_runtime_now(&runtime)?,
        ) {
            return self.expire_timed_out_session(
                request,
                &runtime,
                current_runtime_now(&runtime)?,
            );
        }
        if runtime.parent_control_state == ResourceManagerIndexControlState::PauseRequested
            && runtime.session.status == yichen_contracts::ResourceStage1SessionStatus::Paused
        {
            if let Some(binding) = paused_session_binding_to_poll(&runtime) {
                return self.poll_binding(
                    request,
                    &runtime,
                    &binding.binding_id,
                    &binding.public_run_id,
                    current_runtime_now(&runtime)?,
                );
            }
            return self.acknowledge_parent_pause(request, &runtime);
        }
        let action = next_stage1_direct_schedule_action(Stage1DirectScheduleSnapshot {
            session: &runtime.session,
            bindings: &runtime.bindings,
            targets: &runtime.targets,
            fields: &runtime.fields,
        })
        .map_err(|_| RUNTIME_STATE_INVALID)?;

        if !matches!(
            action,
            Stage1DirectScheduleAction::AbandonPreparedBinding { .. }
        ) {
            match self.live_authority_availability(&runtime)? {
                Stage1AuthorityAvailability::Available
                | Stage1AuthorityAvailability::Recoverable => {}
                Stage1AuthorityAvailability::MissingPreparedAuthority => {
                    return self.abandon_recovered_prepared_binding(request, &runtime, now_unix_ms);
                }
                Stage1AuthorityAvailability::WorkbenchUnavailable => {
                    return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
                }
            }
        }

        if !runtime.parent_accepts_new_work && action_requires_parent_admission(&action) {
            return Ok(ResourceStage1DirectRuntimeOutcome::Paused);
        }

        match action {
            Stage1DirectScheduleAction::StartBoundarySession => self.transition_session(
                request,
                &runtime,
                now_unix_ms,
                Stage1SessionCommand::StartBoundary,
            ),
            Stage1DirectScheduleAction::CreateBoundaryBinding => self.create_and_submit(
                request,
                &runtime,
                ResourceStage1RunBindingStage::Boundary,
                None,
                now_unix_ms,
            ),
            Stage1DirectScheduleAction::BeginResearchSession => self.transition_session(
                request,
                &runtime,
                now_unix_ms,
                Stage1SessionCommand::BeginResearch,
            ),
            Stage1DirectScheduleAction::BeginVerificationWave => self.transition_session(
                request,
                &runtime,
                now_unix_ms,
                Stage1SessionCommand::BeginVerificationWave {
                    all_research_targets_ready: true,
                },
            ),
            Stage1DirectScheduleAction::OpenReview => self.transition_session(
                request,
                &runtime,
                now_unix_ms,
                Stage1SessionCommand::OpenFactReview {
                    all_targets_ready: true,
                },
            ),
            Stage1DirectScheduleAction::StartResearch { target_id } => self.create_and_submit(
                request,
                &runtime,
                ResourceStage1RunBindingStage::Research,
                Some(&target_id),
                now_unix_ms,
            ),
            Stage1DirectScheduleAction::StartVerification { target_id } => self.create_and_submit(
                request,
                &runtime,
                ResourceStage1RunBindingStage::Verification,
                Some(&target_id),
                now_unix_ms,
            ),
            Stage1DirectScheduleAction::SubmitBinding { binding_id, .. } => {
                self.submit_prepared_binding(request, &runtime, &binding_id, now_unix_ms)
            }
            Stage1DirectScheduleAction::PollBinding {
                binding_id,
                public_run_id,
            } => self.poll_binding(request, &runtime, &binding_id, &public_run_id, now_unix_ms),
            Stage1DirectScheduleAction::CancelBinding {
                binding_id,
                public_run_id,
            } => self.cancel_binding(request, &runtime, &binding_id, &public_run_id, now_unix_ms),
            Stage1DirectScheduleAction::AbandonPreparedBinding { binding_id } => {
                let _ = binding_id;
                self.finish_local_cancellation_without_route(request, &runtime)
            }
            Stage1DirectScheduleAction::FinalizeCancellation => {
                self.finish_local_cancellation_without_route(request, &runtime)
            }
            Stage1DirectScheduleAction::AwaitPaused => {
                Ok(ResourceStage1DirectRuntimeOutcome::Paused)
            }
            Stage1DirectScheduleAction::AwaitStructureReview
            | Stage1DirectScheduleAction::AwaitCancellation
            | Stage1DirectScheduleAction::AwaitReview
            | Stage1DirectScheduleAction::AwaitHandoff => {
                Ok(ResourceStage1DirectRuntimeOutcome::Waiting)
            }
            Stage1DirectScheduleAction::AwaitTerminal => {
                self.release_session_authorities(
                    &runtime.session.owner_id,
                    &runtime.session.session_id,
                );
                terminal_session_outcome(
                    runtime.session.status,
                    runtime.session.last_error_code.as_deref(),
                )
                .ok_or(RUNTIME_STATE_INVALID)
            }
        }
    }

    pub(crate) fn cancel_retired_direct_session_once(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        let Some(runtime) = self
            .store
            .load_stage1_direct_runtime_snapshot_for_index_run(request.lookup())
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?
        else {
            return Ok(ResourceStage1DirectRuntimeOutcome::NoSession);
        };
        if runtime.parent_control_state != ResourceManagerIndexControlState::CancelRequested {
            return Err(RUNTIME_STATE_INVALID);
        }
        let now = current_runtime_now(&runtime)?;
        let runtime = self.synchronize_parent_control(request, runtime, now)?;
        self.local_parent_cancellation_outcome(request, &runtime)?
            .ok_or(RUNTIME_STATE_INVALID)
    }

    fn create_and_submit(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        stage: ResourceStage1RunBindingStage,
        target_id: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        if stage == ResourceStage1RunBindingStage::Boundary {
            let scan = scan_resource_boundary_stage1_snapshot(
                &request.package_root,
                Path::new("."),
                &request.ignored_root_entry_names,
            )
            .map_err(|_| RUNTIME_BOUNDARY_UNAVAILABLE)?;
            if scan.preview.source_fence_sha256 != runtime.session.source_fence_sha256 {
                return self.transition_session(
                    request,
                    runtime,
                    now_unix_ms,
                    Stage1SessionCommand::MarkSourceChanged,
                );
            }
            let snapshot_id = format!(
                "stage1_boundary_{}",
                ipc::random_hex(12).map_err(|_| RUNTIME_RANDOM_UNAVAILABLE)?
            );
            self.store
                .create_stage1_boundary_snapshot_from_scan(
                    &runtime.session.owner_id,
                    &runtime.session.session_id,
                    runtime.session.generation,
                    &snapshot_id,
                    &runtime.session.source_fence_sha256,
                    &scan,
                    now_unix_ms,
                )
                .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        }

        let target = target_id
            .map(|target_id| {
                runtime
                    .targets
                    .iter()
                    .find(|target| target.target_id == target_id)
                    .ok_or(RUNTIME_STATE_INVALID)
            })
            .transpose()?;
        let public_run_id = format!(
            "stage1_run_{}",
            ipc::random_hex(16).map_err(|_| RUNTIME_RANDOM_UNAVAILABLE)?
        );
        let target_summary = match (stage, target) {
            (ResourceStage1RunBindingStage::Boundary, None) => None,
            (
                ResourceStage1RunBindingStage::Research
                | ResourceStage1RunBindingStage::Verification,
                Some(target),
            ) => {
                let package_name = runtime
                    .package_name
                    .as_deref()
                    .ok_or(RUNTIME_STATE_INVALID)?;
                let candidate = runtime
                    .candidates
                    .iter()
                    .find(|candidate| {
                        candidate.candidate_id == target.target_id
                            && candidate.draft_revision == target.source_draft_revision
                    })
                    .ok_or(RUNTIME_STATE_INVALID)?;
                Some(
                    build_stage1_direct_target_summary(package_name, candidate, target)
                        .map_err(|_| RUNTIME_STATE_INVALID)?,
                )
            }
            _ => return Err(RUNTIME_STATE_INVALID),
        };
        let plan = plan_stage1_direct_workbench_run(
            yichen_resource::stage1_direct::Stage1DirectWorkbenchRunInput {
                session: &runtime.session,
                binding_stage: stage,
                public_run_id: &public_run_id,
                route: runtime
                    .resolved_route
                    .as_ref()
                    .ok_or(RUNTIME_STATE_INVALID)?,
                max_output_tokens: runtime.default_max_output_tokens,
                target,
                target_summary: target_summary.as_deref(),
            },
        )
        .map_err(|_| RUNTIME_STATE_INVALID)?;
        let binding_id = format!(
            "stage1_binding_{}",
            ipc::random_hex(16).map_err(|_| RUNTIME_RANDOM_UNAVAILABLE)?
        );
        let internal_job_id = format!(
            "stage1_job_{}",
            ipc::random_hex(16).map_err(|_| RUNTIME_RANDOM_UNAVAILABLE)?
        );
        let private_token = ipc::random_hex(32).map_err(|_| RUNTIME_RANDOM_UNAVAILABLE)?;
        let idempotency_key = format!(
            "stage1_tool_{}",
            ipc::random_hex(16).map_err(|_| RUNTIME_RANDOM_UNAVAILABLE)?
        );
        let expires_at_unix_ms = now_unix_ms
            .checked_add(STAGE1_DIRECT_AUTHORITY_TTL_MS)
            .ok_or(RUNTIME_STATE_INVALID)?;
        let semantic_revision =
            next_semantic_revision(&runtime.binding_revision_heads, stage, target_id)?;
        let prepared = prepare_stage1_direct_binding(Stage1DirectBindingFactoryInput {
            session: &runtime.session,
            stage,
            target,
            binding_id: &binding_id,
            public_run_id: &public_run_id,
            internal_job_id: &internal_job_id,
            semantic_revision,
            input_sha256: &plan.input_sha256,
            prompt_sha256: &plan.prompt_sha256,
            private_token: &private_token,
            idempotency_key: &idempotency_key,
            created_at_unix_ms: now_unix_ms,
            updated_at_unix_ms: now_unix_ms,
            expires_at_unix_ms,
        })
        .map_err(|_| RUNTIME_STATE_INVALID)?;
        let (binding, context) = prepared.into_binding_and_tool_context();
        validate_stage1_direct_binding_for_workbench_plan(&binding, &plan)
            .map_err(|_| RUNTIME_STATE_INVALID)?;
        self.store
            .create_stage1_run_binding(&binding)
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        self.insert_prepared_authority(
            &binding.binding_id,
            Stage1DirectAuthority::Prepared {
                context,
                plan: plan.request,
                prompt_sha256: plan.prompt_sha256,
                input_sha256: plan.input_sha256,
            },
        )?;
        // The insert is durable before an external submission. Reloading here
        // matters: the snapshot passed to this function predates the new
        // binding, and a parent pause/cancel may have committed meanwhile.
        let refreshed = self.load_runtime(request)?;
        self.submit_prepared_binding(
            request,
            &refreshed,
            &binding.binding_id,
            current_runtime_now(&refreshed)?,
        )
    }

    fn synchronize_parent_control(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: Stage1DirectRuntimeSnapshot,
        now_unix_ms: u64,
    ) -> Result<Stage1DirectRuntimeSnapshot, &'static str> {
        let Some(command) =
            parent_control_session_command(runtime.parent_control_state, runtime.session.status)
        else {
            return Ok(runtime);
        };
        // Parent controls are durable first. Mirror only their session-level
        // consequence here, then reload the same locked parent/session view
        // before scheduling any binding action. This makes a cancel produce
        // `CancelBinding` work instead of being mistaken for an ordinary
        // admission pause.
        let _ = self.transition_session(request, &runtime, now_unix_ms, command)?;
        self.load_runtime(request)
    }

    fn acknowledge_parent_pause(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        let acknowledged = self
            .store
            .acknowledge_stage1_direct_pause_for_claimed_run(
                request.lookup(),
                runtime.session.state_revision,
                current_runtime_now(runtime)?,
            )
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        Ok(if acknowledged {
            ResourceStage1DirectRuntimeOutcome::Paused
        } else {
            // A potentially dispatched binding may have crossed the durable
            // boundary. Leave the pause request pending until it is safe.
            ResourceStage1DirectRuntimeOutcome::Waiting
        })
    }

    fn submit_prepared_binding(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        binding_id: &str,
        now_unix_ms: u64,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        let binding = runtime
            .bindings
            .iter()
            .find(|binding| binding.binding_id == binding_id)
            .ok_or(RUNTIME_STATE_INVALID)?;
        if binding.state != ResourceStage1RunBindingState::Prepared {
            return Err(RUNTIME_STATE_INVALID);
        }
        let Stage1DirectAuthority::Prepared {
            plan,
            prompt_sha256,
            input_sha256,
            ..
        } = self
            .authority_for(binding_id)?
            .ok_or(RUNTIME_STATE_INVALID)?
        else {
            return Err(RUNTIME_STATE_INVALID);
        };
        validate_stage1_direct_binding_for_workbench_plan(
            binding,
            &yichen_resource::stage1_direct::Stage1DirectWorkbenchRunPlan {
                request: plan,
                prompt_sha256,
                input_sha256,
            },
        )
        .map_err(|_| RUNTIME_STATE_INVALID)?;
        match self.store.submit_stage1_direct_binding_for_index_run(
            SubmitStage1DirectBindingForIndexRunRequest {
                lookup: request.lookup(),
                binding_id,
                updated_at_unix_ms: now_unix_ms,
            },
        ) {
            Ok(_) => {}
            Err(error) => {
                let refreshed = self.load_runtime(request)?;
                let still_prepared = refreshed.bindings.iter().any(|candidate| {
                    candidate.binding_id == binding_id
                        && candidate.state == ResourceStage1RunBindingState::Prepared
                });
                if refreshed.session.status
                    == yichen_contracts::ResourceStage1SessionStatus::Cancelling
                    && still_prepared
                {
                    return self.finish_local_cancellation_without_route(request, &refreshed);
                }
                match refreshed.session.status {
                    yichen_contracts::ResourceStage1SessionStatus::Cancelled => {
                        self.release_session_authorities(
                            &refreshed.session.owner_id,
                            &refreshed.session.session_id,
                        );
                        return Ok(ResourceStage1DirectRuntimeOutcome::Cancelled);
                    }
                    yichen_contracts::ResourceStage1SessionStatus::Failed => {
                        self.release_session_authorities(
                            &refreshed.session.owner_id,
                            &refreshed.session.session_id,
                        );
                        return terminal_session_outcome(
                            refreshed.session.status,
                            refreshed.session.last_error_code.as_deref(),
                        )
                        .ok_or(RUNTIME_STATE_INVALID);
                    }
                    yichen_contracts::ResourceStage1SessionStatus::SourceChanged => {
                        self.release_session_authorities(
                            &refreshed.session.owner_id,
                            &refreshed.session.session_id,
                        );
                        return Ok(ResourceStage1DirectRuntimeOutcome::SourceChanged);
                    }
                    _ => {}
                }
                if error.kind() != ResourceIdentityErrorKind::RevisionConflict {
                    return Err(map_storage_error_kind(error.kind()));
                }
                // A pause is the one intentional non-submission path. Other
                // CAS races are deferred rather than being mislabeled as a
                // pause or destroying a still-valid prepared authority.
                if !refreshed.parent_accepts_new_work && still_prepared {
                    return Ok(ResourceStage1DirectRuntimeOutcome::Paused);
                }
                return Ok(ResourceStage1DirectRuntimeOutcome::Deferred);
            }
        }
        let submitted_runtime = self.load_runtime(request)?;
        self.dispatch_submitted_binding(request, &submitted_runtime, binding_id)
    }

    /// Sends a binding only after the durable `Submitted` transition. A
    /// normal parent pause leaves its frozen authority in memory, so resume
    /// can dispatch this exact request without inventing another binding.
    fn dispatch_submitted_binding(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        binding_id: &str,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        let binding = binding_by_id(runtime, binding_id)?;
        if binding.state != ResourceStage1RunBindingState::Submitted {
            return Ok(ResourceStage1DirectRuntimeOutcome::Deferred);
        }
        if runtime.session.status == yichen_contracts::ResourceStage1SessionStatus::Cancelling {
            return self.finish_local_cancellation_without_route(request, runtime);
        }
        if !runtime.parent_accepts_new_work
            || runtime.session.status == yichen_contracts::ResourceStage1SessionStatus::Paused
        {
            return Ok(ResourceStage1DirectRuntimeOutcome::Paused);
        }
        if runtime.session.status != yichen_contracts::ResourceStage1SessionStatus::Running {
            return Ok(ResourceStage1DirectRuntimeOutcome::Deferred);
        }
        let Stage1DirectAuthority::Prepared { context, plan, .. } = self
            .authority_for(binding_id)?
            .ok_or(RUNTIME_STATE_INVALID)?
        else {
            // A routed binding has already crossed the external submit
            // boundary. A missing authority must be recovered by an
            // observation, never by issuing another submit.
            return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
        };
        let dispatcher = ResourceStage1HostToolDispatcher::new(
            Arc::clone(&self.store),
            context.clone(),
            ResourceStage1BoundaryScanContext {
                package_root: request.package_root.clone(),
                ignored_root_entry_names: request.ignored_root_entry_names.clone(),
                allow_empty_structure: false,
            },
        )
        .map_err(|_| RUNTIME_STATE_INVALID)?;
        let dispatcher = Arc::new(dispatcher);
        let handler: LlmWorkbenchBackgroundHostRequestHandler =
            Arc::new(move |host_request| dispatcher.dispatch(host_request));
        let trace = ipc::fresh_trace().map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?;
        let (workbench_run, route) = match self
            .workbench
            .submit_stage1_run_with_background_host_route_for_actor(
                &runtime.session.owner_id,
                &trace,
                &plan,
                &context,
                handler,
            ) {
            Ok(result) => result,
            Err(error) if workbench_reference_is_terminally_lost(&error) => {
                return self.mark_authority_lost_after_external_call(request);
            }
            Err(error) => {
                stage1_direct_debug(
                    "workbench_submit_failed",
                    (&error.code, error.cause_code.as_deref()),
                );
                let mut refreshed = match self.load_runtime(request) {
                    Ok(refreshed) => refreshed,
                    Err(_) => return Ok(ResourceStage1DirectRuntimeOutcome::Waiting),
                };
                let now_unix_ms = match current_runtime_now(&refreshed) {
                    Ok(now_unix_ms) => now_unix_ms,
                    Err(_) => return Ok(ResourceStage1DirectRuntimeOutcome::Waiting),
                };
                if submit_failure_must_follow_cancellation(
                    refreshed.parent_control_state,
                    refreshed.session.status,
                ) {
                    refreshed = self.synchronize_parent_control(request, refreshed, now_unix_ms)?;
                    if let Some(outcome) =
                        self.local_parent_cancellation_outcome(request, &refreshed)?
                    {
                        return Ok(outcome);
                    }
                    return Ok(ResourceStage1DirectRuntimeOutcome::Deferred);
                }
                let error_code = error.code.clone();
                if let Err(record_error) = self
                    .store
                    .record_stage1_direct_workbench_submit_failure_for_index_run(
                        request.lookup(),
                        binding_id,
                        &error_code,
                        now_unix_ms,
                    )
                {
                    stage1_direct_debug(
                        "workbench_submit_failure_record_failed",
                        (&error_code, record_error.kind()),
                    );
                }
                return Ok(ResourceStage1DirectRuntimeOutcome::Failed);
            }
        };
        // A cancellation can race the provider submission after the binding
        // became durably `Submitted`. Check the local authority fence before
        // installing a fresh route that a concurrent cancellation would have
        // had no opportunity to remove.
        let post_submit_runtime = match self.load_runtime(request) {
            Ok(runtime) => runtime,
            Err(error) => {
                stage1_direct_debug("post_submit_authority_lost", error);
                self.compensate_orphaned_workbench_run(
                    &runtime.session.owner_id,
                    binding_id,
                    &workbench_run.run_id,
                    &route,
                    current_runtime_now(runtime)?,
                )?;
                return Ok(ResourceStage1DirectRuntimeOutcome::Deferred);
            }
        };
        if let Some(outcome) =
            self.local_parent_cancellation_outcome(request, &post_submit_runtime)?
        {
            self.unregister_routes_after_local_cancellation(
                &post_submit_runtime.session.owner_id,
                vec![route.clone()],
            );
            return Ok(outcome);
        }
        let sidecar_process_id = match self
            .workbench
            .sidecar_process_id_for_actor(&runtime.session.owner_id, &trace)
        {
            Ok(Some(process_id)) => process_id,
            Ok(None) => {
                stage1_direct_debug("workbench_process_missing", binding_id);
                let _ = self.workbench.unregister_background_host_route_for_actor(
                    &runtime.session.owner_id,
                    &trace,
                    &route,
                );
                self.remove_binding_authority(binding_id)?;
                return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
            }
            Err(error) => {
                stage1_direct_debug(
                    "workbench_process_lookup_failed",
                    (&error.code, error.cause_code.as_deref()),
                );
                let _ = self.workbench.unregister_background_host_route_for_actor(
                    &runtime.session.owner_id,
                    &trace,
                    &route,
                );
                self.remove_binding_authority(binding_id)?;
                return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
            }
        };
        if self
            .install_submitted_route(binding_id, route.clone(), sidecar_process_id)
            .is_err()
        {
            let _ = self.workbench.unregister_background_host_route_for_actor(
                &runtime.session.owner_id,
                &trace,
                &route,
            );
            self.remove_binding_authority(binding_id)?;
            return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
        }
        // A submit may synchronously execute fixed tools before returning.
        // Re-read both the binding and the clock so their newer state cannot
        // be reconciled with an earlier timestamp.
        let reconciled_runtime = match self.load_runtime(request) {
            Ok(runtime) => runtime,
            Err(error) => {
                // The external call crossed the paid boundary, but the parent
                // claim may have been taken over while it was in flight. The
                // authority-fenced reload is the dispatch epoch check: never
                // attach this run to a stale worker, and compensate the newly
                // created Workbench run instead of leaving an orphan.
                stage1_direct_debug("post_submit_authority_lost", error);
                self.compensate_orphaned_workbench_run(
                    &runtime.session.owner_id,
                    binding_id,
                    &workbench_run.run_id,
                    &route,
                    current_runtime_now(runtime)?,
                )?;
                return Ok(ResourceStage1DirectRuntimeOutcome::Deferred);
            }
        };
        if let Some(outcome) =
            self.local_parent_cancellation_outcome(request, &reconciled_runtime)?
        {
            return Ok(outcome);
        }
        let reconciled_binding = binding_by_id(&reconciled_runtime, binding_id)?;
        self.reconcile_workbench_run(
            request,
            &reconciled_runtime,
            reconciled_binding,
            &workbench_run,
            current_runtime_now(&reconciled_runtime)?,
        )
    }

    fn compensate_orphaned_workbench_run(
        &self,
        owner_id: &str,
        binding_id: &str,
        run_id: &str,
        route: &LlmWorkbenchBackgroundHostRoute,
        now_unix_ms: u64,
    ) -> Result<(), &'static str> {
        let durable_enqueue = self
            .store
            .enqueue_workbench_cancel(&WorkbenchCancelEnqueueRequest {
                owner_id: owner_id.to_owned(),
                target_kind: WorkbenchCancelTargetKind::Run,
                target_id: run_id.to_owned(),
                reason_code: "resource.stage1.orphan_submit_authority_lost".to_owned(),
                now_unix_ms,
            });
        let _ = self.remove_binding_authority(binding_id);
        // The durable outbox owns remote compensation. Route teardown is
        // deliberately detached because its manager lock can be held by an
        // in-flight provider exchange.
        self.unregister_routes_after_local_cancellation(owner_id, vec![route.clone()]);
        durable_enqueue.map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)
    }

    fn poll_binding(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        binding_id: &str,
        public_run_id: &str,
        _now_unix_ms: u64,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        let binding = binding_by_id(runtime, binding_id)?;
        if binding.public_run_id != public_run_id {
            return Err(RUNTIME_STATE_INVALID);
        }
        if let Some(outcome) = self.local_parent_cancellation_outcome(request, runtime)? {
            return Ok(outcome);
        }
        match self.authority_kind(binding_id)? {
            Stage1AuthorityKind::Prepared
                if binding.state == ResourceStage1RunBindingState::Submitted =>
            {
                return self.dispatch_submitted_binding(request, runtime, binding_id);
            }
            Stage1AuthorityKind::Prepared => return Err(RUNTIME_STATE_INVALID),
            Stage1AuthorityKind::Missing => {
                return self.recover_binding(
                    request,
                    runtime,
                    binding_id,
                    public_run_id,
                    LLM_WORKBENCH_RUN_GET_OPERATION,
                );
            }
            Stage1AuthorityKind::Routed
                if !self.routed_authority_is_current(&runtime.session.owner_id, binding_id)? =>
            {
                return self.recover_binding(
                    request,
                    runtime,
                    binding_id,
                    public_run_id,
                    LLM_WORKBENCH_RUN_GET_OPERATION,
                );
            }
            Stage1AuthorityKind::Routed => {}
        }
        let trace = ipc::fresh_trace().map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?;
        let workbench_run = match self.workbench.get_run_for_actor_until(
            &runtime.session.owner_id,
            &trace,
            &LlmWorkbenchRunReference {
                run_id: public_run_id.to_owned(),
            },
            Instant::now() + STAGE1_WORKBENCH_CONTROL_TIMEOUT,
        ) {
            Ok(snapshot) => snapshot,
            Err(error) if workbench_reference_is_terminally_lost(&error) => {
                return self.mark_authority_lost_after_external_call(request);
            }
            Err(error) if workbench_run_detail_is_invalid(&error) => {
                return self.reconcile_invalid_workbench_run_detail(
                    request,
                    runtime,
                    binding,
                    public_run_id,
                );
            }
            Err(_) => return Ok(ResourceStage1DirectRuntimeOutcome::Waiting),
        };
        let refreshed = self.load_runtime(request)?;
        if let Some(outcome) = self.local_parent_cancellation_outcome(request, &refreshed)? {
            return Ok(outcome);
        }
        let refreshed_binding = binding_by_id(&refreshed, binding_id)?;
        self.reconcile_workbench_run(
            request,
            &refreshed,
            refreshed_binding,
            &workbench_run,
            current_runtime_now(&refreshed)?,
        )
    }

    fn expire_timed_out_session(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        now_unix_ms: u64,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        let changed = self
            .store
            .fail_stage1_direct_session_for_index_run(
                request.lookup(),
                RESOURCE_STAGE1_TASK_TIMEOUT_CODE,
                now_unix_ms,
            )
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        if changed {
            self.release_session_authorities(
                &runtime.session.owner_id,
                &runtime.session.session_id,
            );
            let run_ids = runtime
                .bindings
                .iter()
                .filter(|binding| {
                    matches!(
                        binding.state,
                        ResourceStage1RunBindingState::Submitted
                            | ResourceStage1RunBindingState::Running
                            | ResourceStage1RunBindingState::AgentFinalized
                            | ResourceStage1RunBindingState::Cancelling
                    )
                })
                .map(|binding| binding.public_run_id.clone())
                .collect::<Vec<_>>();
            if !run_ids.is_empty() {
                let workbench = self.workbench.clone();
                let owner_id = runtime.session.owner_id.clone();
                let _ = std::thread::Builder::new()
                    .name("stage1-timeout-cancel".to_owned())
                    .spawn(move || {
                        for run_id in run_ids {
                            if let Ok(trace) = ipc::fresh_trace() {
                                let _ = workbench.cancel_run_for_actor(
                                    &owner_id,
                                    &trace,
                                    &LlmWorkbenchRunReference { run_id },
                                );
                            }
                        }
                    });
            }
        }
        Ok(ResourceStage1DirectRuntimeOutcome::TimedOut)
    }

    fn reconcile_invalid_workbench_run_detail(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        binding: &ResourceStage1RunBinding,
        public_run_id: &str,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        let trace = ipc::fresh_trace().map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?;
        let summaries = match self.workbench.list_runs_for_actor(
            &runtime.session.owner_id,
            &trace,
            &LlmWorkbenchRunListRequest {
                limit: LLM_WORKBENCH_RUN_MAX_LIST_LIMIT,
                cursor: None,
            },
        ) {
            Ok(summaries) => summaries,
            Err(_) => return Ok(ResourceStage1DirectRuntimeOutcome::Waiting),
        };
        let Some(summary) = summaries
            .runs
            .iter()
            .find(|summary| summary.run_id == public_run_id)
        else {
            return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
        };
        if invalid_detail_summary_fallback(summary.state) == InvalidDetailSummaryFallback::Waiting {
            return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
        }
        let refreshed = self.load_runtime(request)?;
        if let Some(outcome) = self.local_parent_cancellation_outcome(request, &refreshed)? {
            return Ok(outcome);
        }
        let refreshed_binding = binding_by_id(&refreshed, &binding.binding_id)?;
        self.reconcile_workbench_observation(
            request,
            &refreshed,
            refreshed_binding,
            Stage1WorkbenchRunObservation {
                run_id: &summary.run_id,
                state: summary.state,
                cancel_requested: summary.cancel_requested,
                error_code: summary.error_code.as_deref(),
            },
            current_runtime_now(&refreshed)?,
        )
    }

    fn cancel_binding(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        binding_id: &str,
        public_run_id: &str,
        _now_unix_ms: u64,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        let binding = binding_by_id(runtime, binding_id)?;
        if binding.public_run_id != public_run_id {
            return Err(RUNTIME_STATE_INVALID);
        }
        // The durable parent-control transaction owns external cleanup through
        // the cancellation outbox. Scheduler cancellation is local only:
        // waiting for a provider acknowledgement would leave the UI stuck in
        // `Cancelling` whenever the provider is permanently pending or down.
        self.finish_local_cancellation_without_route(request, runtime)
    }

    /// Rebinds a persisted Workbench run to this desktop process without
    /// submitting a new request. The Workbench owns the protected context at
    /// this point; the recoverable dispatcher validates that context only
    /// when the sidecar actually invokes a fixed Stage 1 tool.
    fn recover_binding(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        binding_id: &str,
        public_run_id: &str,
        operation: &str,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        let binding = binding_by_id(runtime, binding_id)?;
        if binding.public_run_id != public_run_id {
            return Err(RUNTIME_STATE_INVALID);
        }
        if let Some(outcome) = self.local_parent_cancellation_outcome(request, runtime)? {
            return Ok(outcome);
        }
        let trace = ipc::fresh_trace().map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?;
        let dispatcher = Arc::new(ResourceStage1HostToolDispatcher::recoverable(
            Arc::clone(&self.store),
            ResourceStage1BoundaryScanContext {
                package_root: request.package_root.clone(),
                ignored_root_entry_names: request.ignored_root_entry_names.clone(),
                allow_empty_structure: false,
            },
        ));
        let handler: LlmWorkbenchBackgroundHostRequestHandler =
            Arc::new(move |host_request| dispatcher.dispatch(host_request));
        let (workbench_run, route) = match self
            .workbench
            .recover_stage1_run_with_background_host_route_for_actor(
                &runtime.session.owner_id,
                operation,
                &trace,
                &LlmWorkbenchRunReference {
                    run_id: public_run_id.to_owned(),
                },
                handler,
            ) {
            Ok(result) => result,
            Err(error) if workbench_reference_is_terminally_lost(&error) => {
                if binding.state == ResourceStage1RunBindingState::Submitted {
                    // The process can crash after the durable Submitted CAS
                    // but before Workbench accepts (or durably exposes) the
                    // request. A negative lookup cannot distinguish those
                    // cases, so retain the binding and never submit a second
                    // remote task under the same logical work item.
                    return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
                }
                return self.mark_authority_lost_after_external_call(request);
            }
            Err(_) => return Ok(ResourceStage1DirectRuntimeOutcome::Waiting),
        };
        let post_recover_runtime = match self.load_runtime(request) {
            Ok(runtime) => runtime,
            Err(error) => {
                stage1_direct_debug("post_recover_authority_lost", error);
                self.unregister_routes_after_local_cancellation(
                    &runtime.session.owner_id,
                    vec![route.clone()],
                );
                return Ok(ResourceStage1DirectRuntimeOutcome::Deferred);
            }
        };
        if let Some(outcome) =
            self.local_parent_cancellation_outcome(request, &post_recover_runtime)?
        {
            self.unregister_routes_after_local_cancellation(
                &post_recover_runtime.session.owner_id,
                vec![route.clone()],
            );
            return Ok(outcome);
        }
        let sidecar_process_id = match self
            .workbench
            .sidecar_process_id_for_actor(&runtime.session.owner_id, &trace)
        {
            Ok(Some(process_id)) => process_id,
            Ok(None) | Err(_) => {
                let _ = self.workbench.unregister_background_host_route_for_actor(
                    &runtime.session.owner_id,
                    &trace,
                    &route,
                );
                return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
            }
        };
        let replaced_route = match self.install_recovered_route(
            binding_id,
            &runtime.session.session_id,
            route.clone(),
            sidecar_process_id,
        ) {
            Ok(route) => route,
            Err(_) => {
                let _ = self.workbench.unregister_background_host_route_for_actor(
                    &runtime.session.owner_id,
                    &trace,
                    &route,
                );
                return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
            }
        };
        if let Some(previous_route) = replaced_route {
            let _ = self.workbench.unregister_background_host_route_for_actor(
                &runtime.session.owner_id,
                &trace,
                &previous_route,
            );
        }
        let refreshed = self.load_runtime(request)?;
        if let Some(outcome) = self.local_parent_cancellation_outcome(request, &refreshed)? {
            return Ok(outcome);
        }
        let refreshed_binding = binding_by_id(&refreshed, binding_id)?;
        self.reconcile_workbench_run(
            request,
            &refreshed,
            refreshed_binding,
            &workbench_run,
            current_runtime_now(&refreshed)?,
        )
    }

    fn reconcile_workbench_run(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        binding: &ResourceStage1RunBinding,
        workbench_run: &LlmWorkbenchRunSnapshot,
        now_unix_ms: u64,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        self.reconcile_workbench_observation(
            request,
            runtime,
            binding,
            Stage1WorkbenchRunObservation {
                run_id: &workbench_run.run_id,
                state: workbench_run.state,
                cancel_requested: workbench_run.cancel_requested,
                error_code: workbench_run
                    .error
                    .as_ref()
                    .and_then(|error| error.get("code"))
                    .and_then(|code| code.as_str()),
            },
            now_unix_ms,
        )
    }

    fn reconcile_workbench_observation(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        binding: &ResourceStage1RunBinding,
        workbench_run: Stage1WorkbenchRunObservation<'_>,
        now_unix_ms: u64,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        if let Some(outcome) = self.local_parent_cancellation_outcome(request, runtime)? {
            return Ok(outcome);
        }
        let boundary_fence_matches = if binding.stage == ResourceStage1RunBindingStage::Boundary
            && workbench_run.state == LlmWorkbenchRunState::Succeeded
            && runtime.session.status != yichen_contracts::ResourceStage1SessionStatus::Cancelling
        {
            match verify_resource_boundary_stage1_preview_fence(
                &request.package_root,
                Path::new("."),
                &request.ignored_root_entry_names,
                &runtime.session.source_fence_sha256,
            ) {
                Ok(_) => Some(true),
                Err(error)
                    if error.kind()
                        == ResourceBoundaryIndexErrorKind::SourceFingerprintMismatch =>
                {
                    Some(false)
                }
                Err(_) if request.stage1_structure_only => {
                    // The terminal report is known, but publishing without a
                    // current source fence is not permitted.
                    self.store.fail_stage1_direct_session_for_index_run(
                        request.lookup(), "resource.structure.source_unavailable", now_unix_ms,
                    ).map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
                    self.release_session_authorities(&request.owner_id, &runtime.session.session_id);
                    return Ok(ResourceStage1DirectRuntimeOutcome::Failed);
                }
                Err(_) => return Ok(ResourceStage1DirectRuntimeOutcome::Waiting),
            }
        } else {
            None
        };
        let handoff = match self
            .store
            .reconcile_stage1_direct_workbench_and_handoff_for_index_run(
                ReconcileStage1DirectWorkbenchForIndexRunRequest {
                    lookup: request.lookup(),
                    binding_id: &binding.binding_id,
                    workbench_run,
                    boundary_fence_matches,
                    updated_at_unix_ms: now_unix_ms,
                },
            ) {
            Ok(handoff) => handoff,
            Err(_) => {
                if let Ok(refreshed) = self.load_runtime(request) {
                    if let Some(outcome) =
                        self.local_parent_cancellation_outcome(request, &refreshed)?
                    {
                        return Ok(outcome);
                    }
                }
                return Err(RUNTIME_STORAGE_UNAVAILABLE);
            }
        };
        if binding.stage == ResourceStage1RunBindingStage::Boundary
            && handoff.disposition == Stage1WorkbenchRunDisposition::Confirmed
            && handoff.session.stage
                == yichen_contracts::ResourceStage1SessionStage::StructureReview
            && handoff.session.status == yichen_contracts::ResourceStage1SessionStatus::Waiting
        {
            if request.stage1_structure_only {
                // Structure-only batches never open the review queue: the
                // boundary proposal is accepted as the formal structure and
                // the credential is replaced immediately.
                match self
                    .store
                    .commit_stage1_direct_structure_automatic_for_claimed_run(
                        request.lookup(),
                        handoff.session.state_revision,
                        now_unix_ms,
                    )
                    .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?
                {
                    true => {}
                    false => {
                        // No usable proposal (for example a package with no
                        // indexable item). Fail the run deterministically
                        // instead of waiting forever on a review queue that
                        // will never be created.
                        return self.transition_session(
                            request,
                            runtime,
                            now_unix_ms,
                            Stage1SessionCommand::MarkFailed,
                        );
                    }
                }
            } else {
                // The boundary handoff produces the immutable candidate set.
                // The review reference has to be created atomically with that
                // durable state before the scheduler exposes the
                // structure-review wait.
                self.store
                    .ensure_stage1_direct_structure_review_for_claimed_run(
                        request.lookup(),
                        handoff.session.state_revision,
                        now_unix_ms,
                    )
                    .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
            }
        }
        if handoff.boundary_fence_rejected {
            self.release_session_authorities(
                &runtime.session.owner_id,
                &runtime.session.session_id,
            );
            return Ok(ResourceStage1DirectRuntimeOutcome::SourceChanged);
        }
        match handoff.session.status {
            yichen_contracts::ResourceStage1SessionStatus::SourceChanged => {
                self.release_session_authorities(
                    &runtime.session.owner_id,
                    &runtime.session.session_id,
                );
                return Ok(ResourceStage1DirectRuntimeOutcome::SourceChanged);
            }
            yichen_contracts::ResourceStage1SessionStatus::Cancelled => {
                self.release_session_authorities(
                    &runtime.session.owner_id,
                    &runtime.session.session_id,
                );
                return Ok(ResourceStage1DirectRuntimeOutcome::Cancelled);
            }
            yichen_contracts::ResourceStage1SessionStatus::Failed => {
                self.release_session_authorities(
                    &runtime.session.owner_id,
                    &runtime.session.session_id,
                );
                return terminal_session_outcome(
                    handoff.session.status,
                    handoff.session.last_error_code.as_deref(),
                )
                .ok_or(RUNTIME_STATE_INVALID);
            }
            _ => {}
        }
        if binding_is_terminal(handoff.binding.state) {
            self.release_binding_authority(&runtime.session.owner_id, &handoff.binding.binding_id);
        }
        if handoff.session.status == yichen_contracts::ResourceStage1SessionStatus::Paused {
            return Ok(ResourceStage1DirectRuntimeOutcome::Paused);
        }
        if handoff.session.status == yichen_contracts::ResourceStage1SessionStatus::Cancelling {
            // A local cancellation owns the parent outcome even when the
            // remote side races to Failed/Succeeded. The next bounded pass
            // performs the guarded all-bindings terminal finalizer.
            return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
        }
        match handoff.disposition {
            Stage1WorkbenchRunDisposition::Active | Stage1WorkbenchRunDisposition::Cancelling => {
                Ok(ResourceStage1DirectRuntimeOutcome::Waiting)
            }
            Stage1WorkbenchRunDisposition::Confirmed => {
                Ok(ResourceStage1DirectRuntimeOutcome::Advanced)
            }
            Stage1WorkbenchRunDisposition::Cancelled
            | Stage1WorkbenchRunDisposition::Failed
            | Stage1WorkbenchRunDisposition::RejectedMissingFinalize => {
                Ok(ResourceStage1DirectRuntimeOutcome::Failed)
            }
        }
    }

    fn transition_session(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        now_unix_ms: u64,
        command: Stage1SessionCommand,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        let expected_state_revision = runtime.session.state_revision;
        let opens_fact_review = matches!(command, Stage1SessionCommand::OpenFactReview { .. });
        let mut lifecycle = Stage1SessionLifecycle::new(runtime.session.clone())
            .map_err(|_| RUNTIME_STATE_INVALID)?;
        lifecycle
            .apply(
                expected_state_revision,
                runtime.session.generation,
                &runtime.session.source_fence_sha256,
                now_unix_ms,
                command,
            )
            .map_err(|_| RUNTIME_STATE_INVALID)?;
        let next = lifecycle.into_snapshot();
        let changed = if opens_fact_review {
            self.store
                .open_stage1_direct_review_for_claimed_run(
                    request.lookup(),
                    &next,
                    expected_state_revision,
                    now_unix_ms,
                )
                .map(|_| true)
                .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?
        } else {
            self.store
                .compare_and_swap_stage1_session(&next, expected_state_revision)
                .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?
        };
        if !changed {
            return Ok(ResourceStage1DirectRuntimeOutcome::Deferred);
        }
        match next.status {
            yichen_contracts::ResourceStage1SessionStatus::SourceChanged => {
                self.release_session_authorities(
                    &runtime.session.owner_id,
                    &runtime.session.session_id,
                );
                Ok(ResourceStage1DirectRuntimeOutcome::SourceChanged)
            }
            yichen_contracts::ResourceStage1SessionStatus::Cancelled => {
                self.release_session_authorities(
                    &runtime.session.owner_id,
                    &runtime.session.session_id,
                );
                Ok(ResourceStage1DirectRuntimeOutcome::Cancelled)
            }
            yichen_contracts::ResourceStage1SessionStatus::Failed => {
                self.release_session_authorities(
                    &runtime.session.owner_id,
                    &runtime.session.session_id,
                );
                terminal_session_outcome(next.status, next.last_error_code.as_deref())
                    .ok_or(RUNTIME_STATE_INVALID)
            }
            _ => {
                let _ = request;
                Ok(ResourceStage1DirectRuntimeOutcome::Advanced)
            }
        }
    }

    fn live_authority_availability(
        &self,
        runtime: &Stage1DirectRuntimeSnapshot,
    ) -> Result<Stage1AuthorityAvailability, &'static str> {
        let active = runtime
            .bindings
            .iter()
            .filter(|binding| binding_is_live(binding.state))
            .collect::<Vec<_>>();
        if active.is_empty() {
            return Ok(Stage1AuthorityAvailability::Available);
        }
        let expected_process_ids = {
            let authorities = self.state
                .authorities
                .lock()
                .map_err(|_| RUNTIME_GATE_UNAVAILABLE)?;
            let mut ids = BTreeSet::new();
            for binding in &active {
                match (binding.state, authorities.get(&binding.binding_id)) {
                    (
                        ResourceStage1RunBindingState::Prepared,
                        Some(Stage1DirectAuthority::Prepared { .. }),
                    ) => {
                        // The exact frozen request has not crossed the
                        // external submit boundary yet.
                    }
                    (ResourceStage1RunBindingState::Prepared, _) => {
                        return Ok(Stage1AuthorityAvailability::MissingPreparedAuthority);
                    }
                    (
                        ResourceStage1RunBindingState::Submitted,
                        Some(Stage1DirectAuthority::Prepared { .. }),
                    ) => {
                        // Durable-before-external submission window. This is
                        // the only case in which dispatch may submit.
                    }
                    (
                        _,
                        Some(Stage1DirectAuthority::Routed {
                            sidecar_process_id, ..
                        }),
                    ) => {
                        ids.insert(*sidecar_process_id);
                    }
                    (_, None) => {
                        // A public run may already be durable in the
                        // Workbench even though this desktop process forgot
                        // its route. Rebind it through llm.run.get/cancel;
                        // never synthesize a second submit.
                        return Ok(Stage1AuthorityAvailability::Recoverable);
                    }
                    (_, Some(Stage1DirectAuthority::Prepared { .. })) => {
                        return Ok(Stage1AuthorityAvailability::MissingPreparedAuthority);
                    }
                }
            }
            ids
        };
        if expected_process_ids.is_empty() {
            return Ok(Stage1AuthorityAvailability::Available);
        }
        let trace = ipc::fresh_trace().map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?;
        let current_process_id = match self
            .workbench
            .sidecar_process_id_for_actor(&runtime.session.owner_id, &trace)
        {
            Ok(Some(process_id)) => process_id,
            Ok(None) => return Ok(Stage1AuthorityAvailability::Recoverable),
            Err(_) => return Ok(Stage1AuthorityAvailability::WorkbenchUnavailable),
        };
        if expected_process_ids.len() != 1 || !expected_process_ids.contains(&current_process_id) {
            return Ok(Stage1AuthorityAvailability::Recoverable);
        }
        Ok(Stage1AuthorityAvailability::Available)
    }

    fn mark_authority_lost(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        now_unix_ms: u64,
    ) -> Result<(), &'static str> {
        self.store
            .mark_stage1_direct_authority_lost_for_index_run(request.lookup(), now_unix_ms)
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        // Storage is the authorization fence for every host tool. Persist the
        // revocation before touching the in-memory Workbench route, whose
        // manager lock can be held by an in-flight provider exchange.
        self.release_session_authorities(&runtime.session.owner_id, &runtime.session.session_id);
        Ok(())
    }

    fn mark_authority_lost_after_external_call(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        let refreshed = self.load_runtime(request)?;
        if let Some(outcome) = self.local_parent_cancellation_outcome(request, &refreshed)? {
            return Ok(outcome);
        }
        self.mark_authority_lost(request, &refreshed, current_runtime_now(&refreshed)?)?;
        Ok(
            if refreshed.session.status == yichen_contracts::ResourceStage1SessionStatus::Cancelling
            {
                // The authority-loss transaction leaves a cancelling session
                // open for the guarded finalizer, which is the only path
                // allowed to retain fully completed B+C review targets.
                ResourceStage1DirectRuntimeOutcome::Waiting
            } else {
                outcome_after_lost_workbench_reference(&refreshed)
            },
        )
    }

    fn abandon_recovered_prepared_binding(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        now_unix_ms: u64,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        let binding = runtime
            .bindings
            .iter()
            .find(|binding| binding.state == ResourceStage1RunBindingState::Prepared)
            .ok_or(RUNTIME_STATE_INVALID)?;
        // `Prepared` is the durable-before-submit state. No Workbench call has
        // been issued, so restart recovery can retire it without guessing about
        // a remote task. The next scheduler pass creates a fresh fenced run.
        self.store
            .abandon_prepared_stage1_direct_binding_for_recovery_for_index_run(
                AbandonPreparedStage1DirectBindingForRecoveryRequest {
                    lookup: request.lookup(),
                    binding_id: &binding.binding_id,
                    updated_at_unix_ms: now_unix_ms,
                },
            )
            .map_err(|error| map_storage_error_kind(error.kind()))?;
        self.release_binding_authority(&runtime.session.owner_id, &binding.binding_id);
        Ok(ResourceStage1DirectRuntimeOutcome::Advanced)
    }

    fn finish_local_cancellation_without_route(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        if runtime.session.status != yichen_contracts::ResourceStage1SessionStatus::Cancelling {
            return Err(RUNTIME_STATE_INVALID);
        }
        // A persisted parent Cancel is sufficient to revoke local write
        // authority. Do not call `llm.run.get` or `llm.run.cancel` here:
        // the storage method supersedes every live binding and finalizes the
        // review-retention projection before the independent outbox performs
        // best-effort remote cleanup.
        let session = match self
            .store
            .complete_stage1_direct_local_cancellation_for_index_run(
                request.lookup(),
                current_runtime_now(runtime)?,
            ) {
            Ok(session) => session,
            Err(_) => {
                // The fast path deliberately bypasses the execution gate, so
                // two scheduler ticks may race to close the same cancellation.
                // A winning sibling has already made the desired local state;
                // never turn that harmless race into a Failed parent outcome.
                if let Ok(refreshed) = self.load_runtime(request) {
                    if refreshed.parent_control_state
                        == ResourceManagerIndexControlState::CancelRequested
                    {
                        match refreshed.session.status {
                            yichen_contracts::ResourceStage1SessionStatus::Cancelled
                            | yichen_contracts::ResourceStage1SessionStatus::ReviewReady => {
                                self.release_session_authorities_after_local_cancellation(
                                    &refreshed.session.owner_id,
                                    &refreshed.session.session_id,
                                );
                                return Ok(ResourceStage1DirectRuntimeOutcome::Cancelled);
                            }
                            yichen_contracts::ResourceStage1SessionStatus::Cancelling => {
                                return Ok(ResourceStage1DirectRuntimeOutcome::Deferred);
                            }
                            _ => {}
                        }
                    }
                }
                return Err(RUNTIME_STORAGE_UNAVAILABLE);
            }
        };
        self.release_session_authorities_after_local_cancellation(
            &session.owner_id,
            &session.session_id,
        );
        match session.status {
            yichen_contracts::ResourceStage1SessionStatus::Cancelled
            | yichen_contracts::ResourceStage1SessionStatus::ReviewReady => {
                Ok(ResourceStage1DirectRuntimeOutcome::Cancelled)
            }
            _ => Err(RUNTIME_STATE_INVALID),
        }
    }

    /// Returns the durable local cancellation result before any Workbench
    /// operation can observe, create, or reconcile a remote run. A retained
    /// cancellation review still closes the parent index task, so it shares
    /// the externally visible `Cancelled` outcome with a fully empty cancel.
    fn local_parent_cancellation_outcome(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
    ) -> Result<Option<ResourceStage1DirectRuntimeOutcome>, &'static str> {
        if runtime.parent_control_state != ResourceManagerIndexControlState::CancelRequested {
            return Ok(None);
        }
        match runtime.session.status {
            yichen_contracts::ResourceStage1SessionStatus::Cancelling => self
                .finish_local_cancellation_without_route(request, runtime)
                .map(Some),
            yichen_contracts::ResourceStage1SessionStatus::Cancelled
            | yichen_contracts::ResourceStage1SessionStatus::ReviewReady => {
                self.release_session_authorities_after_local_cancellation(
                    &runtime.session.owner_id,
                    &runtime.session.session_id,
                );
                Ok(Some(ResourceStage1DirectRuntimeOutcome::Cancelled))
            }
            _ => Ok(None),
        }
    }

    fn load_runtime(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
    ) -> Result<Stage1DirectRuntimeSnapshot, &'static str> {
        self.store
            .load_stage1_direct_runtime_snapshot_for_index_run(request.lookup())
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?
            .ok_or(RUNTIME_STATE_INVALID)
    }

    fn try_acquire_execution_gate(
        &self,
        key: String,
    ) -> Result<Option<Stage1DirectExecutionGate<'_>>, &'static str> {
        let mut gates = self.state
            .execution_gates
            .lock()
            .map_err(|_| RUNTIME_GATE_UNAVAILABLE)?;
        if !gates.insert(key.clone()) {
            return Ok(None);
        }
        Ok(Some(Stage1DirectExecutionGate {
            gates: &self.state.execution_gates,
            key,
        }))
    }

    fn insert_prepared_authority(
        &self,
        binding_id: &str,
        authority: Stage1DirectAuthority,
    ) -> Result<(), &'static str> {
        let mut authorities = self.state
            .authorities
            .lock()
            .map_err(|_| RUNTIME_GATE_UNAVAILABLE)?;
        if authorities
            .insert(binding_id.to_owned(), authority)
            .is_some()
        {
            return Err(RUNTIME_STATE_INVALID);
        }
        Ok(())
    }

    fn authority_for(
        &self,
        binding_id: &str,
    ) -> Result<Option<Stage1DirectAuthority>, &'static str> {
        self.state.authorities
            .lock()
            .map_err(|_| RUNTIME_GATE_UNAVAILABLE)
            .map(|authorities| authorities.get(binding_id).cloned())
    }

    fn authority_kind(&self, binding_id: &str) -> Result<Stage1AuthorityKind, &'static str> {
        Ok(self
            .authority_for(binding_id)?
            .map_or(Stage1AuthorityKind::Missing, |authority| authority.kind()))
    }

    fn routed_authority_is_current(
        &self,
        actor_id: &str,
        binding_id: &str,
    ) -> Result<bool, &'static str> {
        let Some(Stage1DirectAuthority::Routed {
            sidecar_process_id, ..
        }) = self.authority_for(binding_id)?
        else {
            return Ok(false);
        };
        let trace = ipc::fresh_trace().map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?;
        Ok(matches!(
            self.workbench.sidecar_process_id_for_actor(actor_id, &trace),
            Ok(Some(current_process_id)) if current_process_id == sidecar_process_id
        ))
    }

    fn install_submitted_route(
        &self,
        binding_id: &str,
        route: LlmWorkbenchBackgroundHostRoute,
        sidecar_process_id: u32,
    ) -> Result<(), &'static str> {
        let mut authorities = self.state
            .authorities
            .lock()
            .map_err(|_| RUNTIME_GATE_UNAVAILABLE)?;
        let Some(Stage1DirectAuthority::Prepared { context, .. }) = authorities.remove(binding_id)
        else {
            return Err(RUNTIME_STATE_INVALID);
        };
        authorities.insert(
            binding_id.to_owned(),
            Stage1DirectAuthority::Routed {
                session_id: context.session_id,
                route,
                sidecar_process_id,
            },
        );
        Ok(())
    }

    fn install_recovered_route(
        &self,
        binding_id: &str,
        session_id: &str,
        route: LlmWorkbenchBackgroundHostRoute,
        sidecar_process_id: u32,
    ) -> Result<Option<LlmWorkbenchBackgroundHostRoute>, &'static str> {
        let mut authorities = self.state
            .authorities
            .lock()
            .map_err(|_| RUNTIME_GATE_UNAVAILABLE)?;
        let previous = authorities.insert(
            binding_id.to_owned(),
            Stage1DirectAuthority::Routed {
                session_id: session_id.to_owned(),
                route,
                sidecar_process_id,
            },
        );
        Ok(match previous {
            Some(Stage1DirectAuthority::Routed { route, .. }) => Some(route),
            Some(Stage1DirectAuthority::Prepared { .. }) | None => None,
        })
    }

    fn remove_binding_authority(
        &self,
        binding_id: &str,
    ) -> Result<Option<Stage1DirectAuthority>, &'static str> {
        self.state.authorities
            .lock()
            .map_err(|_| RUNTIME_GATE_UNAVAILABLE)
            .map(|mut authorities| authorities.remove(binding_id))
    }

    fn release_binding_authority(&self, actor_id: &str, binding_id: &str) {
        let authority = self.state
            .authorities
            .lock()
            .ok()
            .and_then(|mut authorities| authorities.remove(binding_id));
        let Some(authority) = authority else {
            return;
        };
        let Stage1DirectAuthority::Routed { route, .. } = authority else {
            return;
        };
        if let Ok(trace) = ipc::fresh_trace() {
            let _ = self
                .workbench
                .unregister_background_host_route_for_actor(actor_id, &trace, &route);
        }
    }

    fn release_session_authorities(&self, actor_id: &str, session_id: &str) {
        let authorities = match self.state.authorities.lock() {
            Ok(mut authorities) => {
                let binding_ids = authorities
                    .iter()
                    .filter(|(_, authority)| authority.session_id() == session_id)
                    .map(|(binding_id, _)| binding_id.clone())
                    .collect::<Vec<_>>();
                binding_ids
                    .into_iter()
                    .filter_map(|binding_id| authorities.remove(&binding_id))
                    .collect::<Vec<_>>()
            }
            Err(_) => return,
        };
        let Ok(trace) = ipc::fresh_trace() else {
            return;
        };
        for authority in authorities {
            if let Stage1DirectAuthority::Routed { route, .. } = authority {
                let _ = self
                    .workbench
                    .unregister_background_host_route_for_actor(actor_id, &trace, &route);
            }
        }
    }

    fn release_session_authorities_after_local_cancellation(
        &self,
        actor_id: &str,
        session_id: &str,
    ) {
        let routes = match self.state.authorities.lock() {
            Ok(mut authorities) => {
                let binding_ids = authorities
                    .iter()
                    .filter(|(_, authority)| authority.session_id() == session_id)
                    .map(|(binding_id, _)| binding_id.clone())
                    .collect::<Vec<_>>();
                binding_ids
                    .into_iter()
                    .filter_map(|binding_id| authorities.remove(&binding_id))
                    .filter_map(|authority| match authority {
                        Stage1DirectAuthority::Routed { route, .. } => Some(route),
                        Stage1DirectAuthority::Prepared { .. } => None,
                    })
                    .collect::<Vec<_>>()
            }
            Err(_) => return,
        };
        self.unregister_routes_after_local_cancellation(actor_id, routes);
    }

    fn unregister_routes_after_local_cancellation(
        &self,
        actor_id: &str,
        routes: Vec<LlmWorkbenchBackgroundHostRoute>,
    ) {
        if routes.is_empty() {
            return;
        }
        let workbench = self.workbench.clone();
        let actor_id = actor_id.to_owned();
        let _ = std::thread::Builder::new()
            .name("stage1-local-cancel-route-revoke".to_owned())
            .spawn(move || {
                let Ok(trace) = ipc::fresh_trace() else {
                    return;
                };
                for route in routes {
                    let _ = workbench
                        .unregister_background_host_route_for_actor(&actor_id, &trace, &route);
                }
            });
    }
}

fn binding_by_id<'a>(
    runtime: &'a Stage1DirectRuntimeSnapshot,
    binding_id: &str,
) -> Result<&'a ResourceStage1RunBinding, &'static str> {
    runtime
        .bindings
        .iter()
        .find(|binding| binding.binding_id == binding_id)
        .ok_or(RUNTIME_STATE_INVALID)
}

fn next_semantic_revision(
    revision_heads: &[Stage1DirectBindingRevisionHead],
    stage: ResourceStage1RunBindingStage,
    target_id: Option<&str>,
) -> Result<u64, &'static str> {
    let target_id = target_id
        .unwrap_or(yichen_resource::stage1_direct::RESOURCE_STAGE1_DIRECT_BOUNDARY_TARGET_ID);
    revision_heads
        .iter()
        .filter(|head| head.stage == stage && head.target_id == target_id)
        .map(|head| head.semantic_revision)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or(RUNTIME_STATE_INVALID)
}

fn current_runtime_now(runtime: &Stage1DirectRuntimeSnapshot) -> Result<u64, &'static str> {
    let observed_now = ipc::unix_time_ms().map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?;
    let latest = runtime
        .bindings
        .iter()
        .fold(runtime.session.updated_at_unix_ms, |now, binding| {
            now.max(binding.updated_at_unix_ms)
        });
    if observed_now > latest {
        Ok(observed_now)
    } else {
        latest.checked_add(1).ok_or(RUNTIME_CLOCK_UNAVAILABLE)
    }
}

fn map_storage_error_kind(kind: ResourceIdentityErrorKind) -> &'static str {
    match kind {
        ResourceIdentityErrorKind::StorageUnavailable
        | ResourceIdentityErrorKind::StorageIntegrity => RUNTIME_STORAGE_UNAVAILABLE,
        ResourceIdentityErrorKind::InvalidRecord
        | ResourceIdentityErrorKind::RevisionConflict
        | ResourceIdentityErrorKind::BindingConflict
        | ResourceIdentityErrorKind::ReviewPending
        | ResourceIdentityErrorKind::LocationConflict
        | ResourceIdentityErrorKind::CatalogConflict
        | ResourceIdentityErrorKind::BatchConflict => RUNTIME_STATE_INVALID,
    }
}

fn workbench_reference_is_terminally_lost(error: &yichen_contracts::ErrorEnvelope) -> bool {
    matches!(
        error.code.as_str(),
        // A missing public run cannot be recovered. `request_invalid` on the
        // recovery path is the sidecar's fail-closed signal for a malformed
        // durable private context; all transport and provider failures stay
        // waiting so they can be observed again later.
        "llm.workbench.run_not_found" | "llm.workbench.request_invalid"
    )
}

fn workbench_run_detail_is_invalid(error: &yichen_contracts::ErrorEnvelope) -> bool {
    matches!(
        error.code.as_str(),
        "llm.workbench.run_response_invalid" | "llm.workbench.response_invalid"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InvalidDetailSummaryFallback {
    Waiting,
    ReconcileTerminal,
}

fn invalid_detail_summary_fallback(state: LlmWorkbenchRunState) -> InvalidDetailSummaryFallback {
    match state {
        LlmWorkbenchRunState::Succeeded
        | LlmWorkbenchRunState::Failed
        | LlmWorkbenchRunState::Cancelled => InvalidDetailSummaryFallback::ReconcileTerminal,
        LlmWorkbenchRunState::Planning
        | LlmWorkbenchRunState::Running
        | LlmWorkbenchRunState::Reviewing
        | LlmWorkbenchRunState::Cancelling => InvalidDetailSummaryFallback::Waiting,
    }
}

fn outcome_after_lost_workbench_reference(
    runtime: &Stage1DirectRuntimeSnapshot,
) -> ResourceStage1DirectRuntimeOutcome {
    if runtime.session.status == yichen_contracts::ResourceStage1SessionStatus::Cancelling {
        ResourceStage1DirectRuntimeOutcome::Waiting
    } else {
        ResourceStage1DirectRuntimeOutcome::Failed
    }
}

fn terminal_session_outcome(
    status: yichen_contracts::ResourceStage1SessionStatus,
    last_error_code: Option<&str>,
) -> Option<ResourceStage1DirectRuntimeOutcome> {
    use yichen_contracts::ResourceStage1SessionStatus::{
        Cancelled, Failed, Published, SourceChanged,
    };

    match status {
        Cancelled => Some(ResourceStage1DirectRuntimeOutcome::Cancelled),
        Failed if last_error_code == Some(RESOURCE_STAGE1_TASK_TIMEOUT_CODE) => {
            Some(ResourceStage1DirectRuntimeOutcome::TimedOut)
        }
        Failed => Some(ResourceStage1DirectRuntimeOutcome::Failed),
        SourceChanged => Some(ResourceStage1DirectRuntimeOutcome::SourceChanged),
        Published => Some(ResourceStage1DirectRuntimeOutcome::Advanced),
        _ => None,
    }
}

fn stage1_task_deadline_expired(
    session: &yichen_contracts::ResourceStage1Session,
    task_timeout_seconds: u64,
    now_unix_ms: u64,
) -> bool {
    stage1_task_deadline_expired_since(
        session.status,
        session.created_at_unix_ms,
        task_timeout_seconds,
        now_unix_ms,
    )
}

fn stage1_task_deadline_expired_since(
    status: yichen_contracts::ResourceStage1SessionStatus,
    created_at_unix_ms: u64,
    task_timeout_seconds: u64,
    now_unix_ms: u64,
) -> bool {
    use yichen_contracts::ResourceStage1SessionStatus::{
        Cancelled, Failed, Published, SourceChanged,
    };

    if matches!(status, Cancelled | Failed | Published | SourceChanged) {
        return false;
    }
    now_unix_ms.saturating_sub(created_at_unix_ms) >= task_timeout_seconds.saturating_mul(1_000)
}

fn binding_is_live(state: ResourceStage1RunBindingState) -> bool {
    matches!(
        state,
        ResourceStage1RunBindingState::Prepared
            | ResourceStage1RunBindingState::Submitted
            | ResourceStage1RunBindingState::Running
            | ResourceStage1RunBindingState::AgentFinalized
            | ResourceStage1RunBindingState::Cancelling
    )
}

fn binding_is_terminal(state: ResourceStage1RunBindingState) -> bool {
    matches!(
        state,
        ResourceStage1RunBindingState::Confirmed
            | ResourceStage1RunBindingState::Cancelled
            | ResourceStage1RunBindingState::Failed
            | ResourceStage1RunBindingState::Superseded
    )
}

fn paused_session_binding_to_poll(
    runtime: &Stage1DirectRuntimeSnapshot,
) -> Option<&ResourceStage1RunBinding> {
    runtime
        .bindings
        .iter()
        .find(|binding| paused_session_binding_needs_poll(binding.state))
}

fn paused_session_binding_needs_poll(state: ResourceStage1RunBindingState) -> bool {
    matches!(
        state,
        ResourceStage1RunBindingState::Submitted
            | ResourceStage1RunBindingState::Running
            | ResourceStage1RunBindingState::AgentFinalized
            | ResourceStage1RunBindingState::Cancelling
    )
}

fn action_requires_parent_admission(action: &Stage1DirectScheduleAction) -> bool {
    matches!(
        action,
        Stage1DirectScheduleAction::StartBoundarySession
            | Stage1DirectScheduleAction::CreateBoundaryBinding
            | Stage1DirectScheduleAction::BeginResearchSession
            | Stage1DirectScheduleAction::BeginVerificationWave
            | Stage1DirectScheduleAction::StartResearch { .. }
            | Stage1DirectScheduleAction::StartVerification { .. }
            | Stage1DirectScheduleAction::SubmitBinding { .. }
            | Stage1DirectScheduleAction::OpenReview
    )
}

fn parent_control_session_command(
    control: ResourceManagerIndexControlState,
    status: yichen_contracts::ResourceStage1SessionStatus,
) -> Option<Stage1SessionCommand> {
    use yichen_contracts::ResourceStage1SessionStatus::{
        Cancelled, Cancelling, Failed, Paused, Published, SourceChanged,
    };

    match control {
        ResourceManagerIndexControlState::CancelRequested
            if !matches!(
                status,
                Cancelling | Cancelled | Failed | SourceChanged | Published
            ) =>
        {
            Some(Stage1SessionCommand::RequestCancel)
        }
        ResourceManagerIndexControlState::PauseRequested
            if !matches!(
                status,
                Paused | Cancelling | Cancelled | Failed | SourceChanged | Published
            ) =>
        {
            Some(Stage1SessionCommand::Pause)
        }
        ResourceManagerIndexControlState::Active if status == Paused => {
            Some(Stage1SessionCommand::Resume)
        }
        _ => None,
    }
}

fn submit_failure_must_follow_cancellation(
    control: ResourceManagerIndexControlState,
    status: yichen_contracts::ResourceStage1SessionStatus,
) -> bool {
    control == ResourceManagerIndexControlState::CancelRequested
        || status == yichen_contracts::ResourceStage1SessionStatus::Cancelling
}

#[cfg(test)]
mod tests {
    use yichen_contracts::{
        ResourceManagerIndexControlState, ResourceStage1RunBindingState,
        ResourceStage1SessionStatus,
    };

    use super::*;

    #[test]
    fn binding_liveness_excludes_confirmed_and_terminal_rows() {
        assert!(binding_is_live(ResourceStage1RunBindingState::Prepared));
        assert!(binding_is_live(ResourceStage1RunBindingState::Cancelling));
        assert!(!binding_is_live(ResourceStage1RunBindingState::Confirmed));
        assert!(binding_is_terminal(
            ResourceStage1RunBindingState::Confirmed
        ));
        assert!(binding_is_terminal(
            ResourceStage1RunBindingState::Superseded
        ));
    }

    #[test]
    fn stage1_outer_deadline_starts_at_persistent_session_creation() {
        assert!(!stage1_task_deadline_expired_since(
            ResourceStage1SessionStatus::Running,
            10_000,
            1_200,
            1_209_999,
        ));
        assert!(stage1_task_deadline_expired_since(
            ResourceStage1SessionStatus::Waiting,
            10_000,
            1_200,
            1_210_000,
        ));
    }

    #[test]
    fn stage1_outer_deadline_never_overwrites_terminal_session() {
        for status in [
            ResourceStage1SessionStatus::Cancelled,
            ResourceStage1SessionStatus::Failed,
            ResourceStage1SessionStatus::SourceChanged,
            ResourceStage1SessionStatus::Published,
        ] {
            assert!(!stage1_task_deadline_expired_since(
                status, 10_000, 60, 1_000_000,
            ));
        }
    }

    #[test]
    fn terminal_timeout_session_recovers_the_exact_parent_outcome() {
        assert_eq!(
            terminal_session_outcome(
                ResourceStage1SessionStatus::Failed,
                Some(RESOURCE_STAGE1_TASK_TIMEOUT_CODE),
            ),
            Some(ResourceStage1DirectRuntimeOutcome::TimedOut),
        );
        assert_eq!(
            terminal_session_outcome(
                ResourceStage1SessionStatus::Failed,
                Some("resource.stage1.workbench_run_failed"),
            ),
            Some(ResourceStage1DirectRuntimeOutcome::Failed),
        );
        assert_eq!(
            terminal_session_outcome(ResourceStage1SessionStatus::Published, None),
            Some(ResourceStage1DirectRuntimeOutcome::Advanced),
        );
    }

    #[test]
    fn pause_continues_only_potentially_external_binding_reconciliation() {
        assert!(!paused_session_binding_needs_poll(
            ResourceStage1RunBindingState::Prepared
        ));
        for state in [
            ResourceStage1RunBindingState::Submitted,
            ResourceStage1RunBindingState::Running,
            ResourceStage1RunBindingState::AgentFinalized,
            ResourceStage1RunBindingState::Cancelling,
        ] {
            assert!(paused_session_binding_needs_poll(state));
        }
        assert!(!paused_session_binding_needs_poll(
            ResourceStage1RunBindingState::Confirmed
        ));
    }

    #[test]
    fn invalid_detail_failed_summary_is_reconciled_instead_of_waiting_forever() {
        assert_eq!(
            invalid_detail_summary_fallback(LlmWorkbenchRunState::Failed),
            InvalidDetailSummaryFallback::ReconcileTerminal
        );
    }

    #[test]
    fn invalid_detail_running_summary_remains_waiting() {
        assert_eq!(
            invalid_detail_summary_fallback(LlmWorkbenchRunState::Running),
            InvalidDetailSummaryFallback::Waiting
        );
    }

    #[test]
    fn parent_controls_become_direct_session_lifecycle_commands() {
        assert!(matches!(
            parent_control_session_command(
                ResourceManagerIndexControlState::PauseRequested,
                ResourceStage1SessionStatus::Running,
            ),
            Some(Stage1SessionCommand::Pause)
        ));
        assert!(matches!(
            parent_control_session_command(
                ResourceManagerIndexControlState::CancelRequested,
                ResourceStage1SessionStatus::Paused,
            ),
            Some(Stage1SessionCommand::RequestCancel)
        ));
        assert!(matches!(
            parent_control_session_command(
                ResourceManagerIndexControlState::Active,
                ResourceStage1SessionStatus::Paused,
            ),
            Some(Stage1SessionCommand::Resume)
        ));
    }

    #[test]
    fn an_interrupted_submit_yields_to_a_durable_parent_cancellation() {
        assert!(submit_failure_must_follow_cancellation(
            ResourceManagerIndexControlState::CancelRequested,
            ResourceStage1SessionStatus::Running,
        ));
        assert!(submit_failure_must_follow_cancellation(
            ResourceManagerIndexControlState::Active,
            ResourceStage1SessionStatus::Cancelling,
        ));
        assert!(!submit_failure_must_follow_cancellation(
            ResourceManagerIndexControlState::Active,
            ResourceStage1SessionStatus::Running,
        ));
        let source = include_str!("resource_stage1_direct_runtime.rs");
        let dispatch = source
            .split("fn dispatch_submitted_binding")
            .nth(1)
            .expect("submit dispatch")
            .split("fn expire_timed_out_session")
            .next()
            .expect("dispatch boundary");
        let reload = dispatch.find("self.load_runtime(request)").expect("reload");
        let cancel = dispatch
            .find("submit_failure_must_follow_cancellation")
            .expect("cancel fence");
        let failure = dispatch
            .find("record_stage1_direct_workbench_submit_failure_for_index_run")
            .expect("failure persistence");
        assert!(reload < cancel && cancel < failure);
    }

    #[test]
    fn durable_parent_cancel_preempts_provider_waits_for_every_live_binding_state() {
        // Submitted, Running, AgentFinalized, and Cancelling are all
        // superseded by the storage contract. This runtime check proves the
        // scheduler reaches that local contract before a provider get/cancel
        // or the occupied normal execution gate can keep it waiting.
        let source = include_str!("resource_stage1_direct_runtime.rs");
        let run_once = source
            .split("pub(crate) fn run_once")
            .nth(1)
            .expect("run_once")
            .split("fn create_and_submit")
            .next()
            .expect("run_once boundary");
        let local_cancel = run_once
            .find("local_parent_cancellation_outcome")
            .expect("local cancel gate");
        let execution_gate = run_once
            .find("try_acquire_execution_gate")
            .expect("normal execution gate");
        assert!(
            local_cancel < execution_gate,
            "durable cancellation must bypass a provider-held execution gate"
        );

        let poll = source
            .split("fn poll_binding")
            .nth(1)
            .expect("poll binding")
            .split("fn expire_timed_out_session")
            .next()
            .expect("poll boundary");
        let poll_cancel = poll
            .find("local_parent_cancellation_outcome")
            .expect("poll cancel gate");
        let provider_get = poll.find("get_run_for_actor_until").expect("provider get");
        assert!(poll_cancel < provider_get);

        let cancel_binding = source
            .split("fn cancel_binding")
            .nth(1)
            .expect("cancel binding")
            .split("fn recover_binding")
            .next()
            .expect("cancel binding boundary");
        assert!(cancel_binding.contains("finish_local_cancellation_without_route"));
        assert!(!cancel_binding.contains("cancel_run_for_actor"));
        assert!(!cancel_binding.contains("get_run_for_actor"));

        let local_finish = source
            .split("fn finish_local_cancellation_without_route")
            .nth(1)
            .expect("local finish")
            .split("fn local_parent_cancellation_outcome")
            .next()
            .expect("local finish boundary");
        assert!(local_finish.contains("complete_stage1_direct_local_cancellation_for_index_run"));
        assert!(!local_finish.contains("cancel_run_for_actor"));
        assert!(!local_finish.contains("get_run_for_actor"));
        assert!(!local_finish.contains("interrupt_run_exchanges"));
    }

    #[test]
    fn first_semantic_revision_is_one() {
        assert_eq!(
            next_semantic_revision(&[], ResourceStage1RunBindingStage::Boundary, None,)
                .expect("first boundary revision"),
            1
        );
    }

    #[test]
    fn semantic_revision_uses_compact_history_head_not_live_bindings_only() {
        let heads = vec![Stage1DirectBindingRevisionHead {
            target_id: "target_1".to_owned(),
            stage: ResourceStage1RunBindingStage::Research,
            semantic_revision: 37,
        }];
        assert_eq!(
            next_semantic_revision(
                &heads,
                ResourceStage1RunBindingStage::Research,
                Some("target_1"),
            )
            .expect("historical head advances the retry revision"),
            38
        );
    }

    #[test]
    fn only_poll_cancel_and_local_cancellation_bypass_parent_admission() {
        assert!(action_requires_parent_admission(
            &Stage1DirectScheduleAction::StartBoundarySession
        ));
        assert!(!action_requires_parent_admission(
            &Stage1DirectScheduleAction::PollBinding {
                binding_id: "binding_1".to_owned(),
                public_run_id: "run_1".to_owned(),
            }
        ));
        assert!(!action_requires_parent_admission(
            &Stage1DirectScheduleAction::AbandonPreparedBinding {
                binding_id: "binding_1".to_owned(),
            }
        ));
    }
}
