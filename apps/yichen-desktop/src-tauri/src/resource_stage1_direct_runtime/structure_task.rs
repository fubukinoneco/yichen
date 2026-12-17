//! One package, one standard Workbench Task. Stage 1 rows remain the domain
//! candidate/commit ledger; legacy Run payloads never cross this adapter.

use super::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceStage1SessionStage, ResourceStage1SessionStatus, ResourceStage1ToolContext,
};
use yichen_resource::ResourceStructureTaskRecord;
#[path = "structure_request.rs"]
mod structure_request;
pub(crate) use structure_request::STRUCTURE_TASK_PORT;
pub(crate) use structure_request::structure_prompt_preview;
use structure_request::{POOL_EXHAUSTED, capacity_refusal};

use crate::llm_workbench::WORKBENCH_TASK_INTERRUPTED as INTERRUPTED;

const TASK_PROTOCOL_INVALID: &str = "resource.structure.task_protocol_invalid";
const TRANSPORT_UNAVAILABLE: &str = "resource.structure.task_transport_unavailable";
const UNCONFIRMED: &str = "resource.structure.task_unconfirmed";
const CHAT_UNCONFIGURED: &str = "llm.workbench.chat_unconfigured";
const FORBIDDEN: &str = "llm.workbench.operation_forbidden";
const REQUEST_INVALID: &str = "llm.workbench.request_invalid";
const REPORT_DRAIN_LIMIT: usize = 4;
const STRUCTURE_TASK_LEASE_RENEWAL_MARGIN_MS: u64 = 60 * 60 * 1_000;

fn task_call(
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    task_binding: &ResourceStructureTaskRecord,
    session: &NativeWorkbenchSession,
    task: Value,
    timeout: Duration,
) -> Result<Value, &'static str> {
    let trace = ipc::fresh_trace().map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?;
    let operation = task
        .get("operation")
        .and_then(Value::as_str)
        .ok_or(TASK_PROTOCOL_INVALID)?
        .to_owned();
    workbench
        .resource_structure_task_request(
            &task_binding.owner_id,
            &task_binding.workspace_id,
            session,
            &trace,
            &operation,
            task,
            Instant::now() + timeout,
        )
        .map_err(|error| match error.code.as_str() {
            INTERRUPTED => INTERRUPTED,
            CHAT_UNCONFIGURED => CHAT_UNCONFIGURED,
            FORBIDDEN => FORBIDDEN,
            REQUEST_INVALID => REQUEST_INVALID,
            _ => TRANSPORT_UNAVAILABLE,
        })
}

impl ResourceStage1DirectRuntime {
    pub(super) fn run_structure_task_once(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        identity: &DesktopIdentityState,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        let Some(runtime) = self
            .store
            .load_stage1_direct_runtime_snapshot_for_index_run(request.lookup())
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?
        else {
            return Ok(ResourceStage1DirectRuntimeOutcome::NoSession);
        };
        let now = current_runtime_now(&runtime)?;
        let runtime = self.synchronize_parent_control(request, runtime, now)?;
        if let Some(outcome) = self.local_parent_cancellation_outcome(request, &runtime)? {
            return Ok(outcome);
        }
        let Some(_gate) = self.try_acquire_execution_gate(request.gate_key())? else {
            return Ok(ResourceStage1DirectRuntimeOutcome::Deferred);
        };
        let runtime = self.load_runtime(request)?;
        if let Some(outcome) = terminal_session_outcome(
            runtime.session.status,
            runtime.session.last_error_code.as_deref(),
        ) {
            if let Ok(Some(task)) = self.store.load_resource_structure_task_for_session(
                &request.owner_id,
                &runtime.session.session_id,
            ) {
                let _ = self.drain_structure_task_record(&self.store, identity, task, now);
            }
            self.release_session_authorities(&request.owner_id, &runtime.session.session_id);
            return Ok(outcome);
        }
        if runtime.session.status == ResourceStage1SessionStatus::Cancelling {
            return self.finish_local_cancellation_without_route(request, &runtime);
        }
        // The child pause blocks new work. Only a quiescent binding set lets
        // us acknowledge the parent; existing Tasks still need their reports.
        if runtime.session.status == ResourceStage1SessionStatus::Paused
            && paused_session_binding_to_poll(&runtime).is_none()
        {
            match runtime.parent_control_state {
                ResourceManagerIndexControlState::PauseRequested => {
                    return self.acknowledge_parent_pause(request, &runtime);
                }
                ResourceManagerIndexControlState::Paused => {
                    return Ok(ResourceStage1DirectRuntimeOutcome::Paused);
                }
                _ => {}
            }
        }
        if runtime.session.status == ResourceStage1SessionStatus::Queued {
            if !runtime.parent_accepts_new_work {
                return Ok(ResourceStage1DirectRuntimeOutcome::Paused);
            }
            return self.transition_session(
                request,
                &runtime,
                now,
                Stage1SessionCommand::StartBoundary,
            );
        }
        // Publication can have been interrupted after the durable handoff.
        if runtime.session.stage == ResourceStage1SessionStage::StructureReview {
            if self
                .store
                .commit_stage1_direct_structure_automatic_for_claimed_run(
                    request.lookup(),
                    runtime.session.state_revision,
                    now,
                )
                .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?
            {
                return Ok(ResourceStage1DirectRuntimeOutcome::Advanced);
            }
            return Err(RUNTIME_STATE_INVALID);
        }
        let Some(binding) = runtime
            .bindings
            .iter()
            .find(|binding| binding.stage == ResourceStage1RunBindingStage::Boundary)
        else {
            if !runtime.parent_accepts_new_work {
                return Ok(ResourceStage1DirectRuntimeOutcome::Paused);
            }
            return self.prepare_structure_task(request, &runtime, now);
        };
        let Some(mut task) = self
            .store
            .load_resource_structure_task(&request.owner_id, &binding.public_run_id)
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?
        else {
            // Do not reinterpret an old active Run as a Task or submit both.
            self.store
                .fail_stage1_direct_session_for_index_run(
                    request.lookup(),
                    "resource.structure.legacy_binding_requires_restart",
                    now,
                )
                .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
            return Ok(ResourceStage1DirectRuntimeOutcome::Failed);
        };
        if task.workspace_id != request.workspace_id {
            return Err(TASK_PROTOCOL_INVALID);
        }
        let first_dispatch = binding.state == ResourceStage1RunBindingState::Prepared;
        if first_dispatch && (task.submit_started || task.execution_ref.is_some()) {
            return Err(TASK_PROTOCOL_INVALID);
        }
        if !first_dispatch && !task.submit_started {
            // An older, split-transaction Submitted row cannot authorize a
            // first dispatch or prove that it is safe to checkpoint a pause.
            if !runtime.parent_accepts_new_work {
                return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
            }
            return self.fail_structure_task_before_handoff(request, &task, UNCONFIRMED, now);
        }
        let session = if !first_dispatch {
            let (session, failure) = match self.original_structure_session(identity, &task)? {
                Some(session) if session.require_current().is_ok() => (Some(session), None),
                Some(session)
                    if original_structure_worker_retired(
                        &session,
                        &task.owner_id,
                        &task.workspace_id,
                    ) =>
                {
                    (None, Some(INTERRUPTED))
                }
                Some(_) => return Ok(ResourceStage1DirectRuntimeOutcome::Waiting),
                None => (None, Some(UNCONFIRMED)),
            };
            if let Some(code) = failure {
                return self.fail_structure_task_before_handoff(request, &task, code, now);
            }
            session.ok_or(RUNTIME_STATE_INVALID)?
        } else {
            if !runtime.parent_accepts_new_work {
                return Ok(ResourceStage1DirectRuntimeOutcome::Paused);
            }
            let scope = identity
                .authenticated_interconnect_scope()?
                .filter(|scope| {
                    scope.native.owner_person_id == task.owner_id
                        && scope.native.personal_workspace_id == task.workspace_id
                })
                .ok_or("resource.index_session_interrupted")?;
            let trace = ipc::fresh_trace().map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?;
            self.workbench
                .capture_native_session(&scope, &trace)
                .map_err(|_| TRANSPORT_UNAVAILABLE)?
        };
        let may_submit = if first_dispatch {
            let Some(context) = self.install_structure_task_route(request, &task, &session, now)?
            else {
                return Ok(ResourceStage1DirectRuntimeOutcome::Deferred);
            };
            if !self.begin_structure_task_dispatch(request, &task, &session, &context, now)? {
                return Ok(ResourceStage1DirectRuntimeOutcome::Deferred);
            }
            task.submit_started = true;
            true
        } else if runtime.parent_accepts_new_work {
            let route_lease_is_current =
                binding.expires_at_unix_ms > now.saturating_add(STRUCTURE_TASK_LEASE_RENEWAL_MARGIN_MS);
            let route_ready = (route_lease_is_current
                && self.routed_authority_is_current(&request.owner_id, &binding.binding_id)?)
                || self.install_structure_task_route(request, &task, &session, now)?.is_some();
            if route_ready && task.execution_ref.is_none() {
                // Keep the existing same-worker idempotent check only while
                // the original parent still admits work, including after a lease refresh.
                let current = self.load_runtime(request)?;
                if let Some(outcome) = self.local_parent_cancellation_outcome(request, &current)? {
                    return Ok(outcome);
                }
                current.parent_accepts_new_work
                    && current.session.status == ResourceStage1SessionStatus::Running
            } else {
                false
            }
        } else {
            false
        };
        if may_submit {
            match submit_structure_task_execution(
                &self.store,
                &self.workbench,
                &task,
                &session,
                first_dispatch,
                now,
            ) {
                Ok(Some(execution)) => task.execution_ref = Some(execution),
                Ok(None) if now.saturating_sub(request.stage1_started_at_unix_ms)
                    < yichen_contracts::RESOURCE_STAGE1_TASK_TIMEOUT_DEFAULT_SECONDS * 1_000 =>
                {
                    return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
                }
                // A transport timeout or an aggregate protocol error is not proof
                // that a dispatched Task did not run. Keep the original witness
                // available to the late-report drain, but free this resource worker.
                Ok(None) | Err(UNCONFIRMED) | Err(TASK_PROTOCOL_INVALID) => {
                    self.store.fail_stage1_direct_session_for_index_run(request.lookup(), UNCONFIRMED, now)
                        .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
                    self.release_session_authorities(&request.owner_id, &task.session_id);
                    return Ok(ResourceStage1DirectRuntimeOutcome::Failed);
                }
                Err(code @ (CHAT_UNCONFIGURED | FORBIDDEN | POOL_EXHAUSTED)) => {
                    return self.fail_structure_task_before_handoff(
                        request,
                        &task,
                        code,
                        now,
                    );
                }
                Err(error) => return Err(error),
            };
        }
        // A pause never uses submit to discover a missing acceptance. A
        // report matching the exact original external ref can still bind it.
        let Some(report) = pull_report(&self.store, &self.workbench, &task, &session, now)? else {
            return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
        };
        session.require_current()?;
        let refreshed = self.load_runtime(request)?;
        let refreshed_now = current_runtime_now(&refreshed)?;
        let refreshed = self.synchronize_parent_control(request, refreshed, refreshed_now)?;
        if let Some(outcome) = self.local_parent_cancellation_outcome(request, &refreshed)? {
            return Ok(outcome);
        }
        let state = report_domain_state(&report)?;
        if state != LlmWorkbenchRunState::Succeeded {
            match verify_resource_boundary_stage1_preview_fence(
                &request.package_root,
                Path::new("."),
                &request.ignored_root_entry_names,
                &refreshed.session.source_fence_sha256,
            ) {
                Err(error)
                    if error.kind()
                        == ResourceBoundaryIndexErrorKind::SourceFingerprintMismatch =>
                {
                    let outcome = self.transition_session(
                        request,
                        &refreshed,
                        current_runtime_now(&refreshed)?,
                        Stage1SessionCommand::MarkSourceChanged,
                    )?;
                    self.store
                        .settle_resource_structure_report(
                            &task.owner_id,
                            &task.external_task_ref,
                            "dropped",
                            false,
                            now,
                        )
                        .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
                    self.try_ack_structure_report(
                        &self.store,
                        &task,
                        &session,
                        &report,
                        "dropped",
                        now,
                    );
                    self.release_session_authorities(
                        &request.owner_id,
                        &refreshed.session.session_id,
                    );
                    return Ok(outcome);
                }
                // A failed/cancelled Task has nothing to publish; an unreadable
                // directory is not a reason to wait for the terminal report again.
                Err(_) | Ok(_) => {}
            }
        }
        let binding = binding_by_id(&refreshed, &task.binding_id)?;
        let outcome = self.reconcile_workbench_observation(
            request,
            &refreshed,
            binding,
            Stage1WorkbenchRunObservation {
                run_id: &task.external_task_ref,
                state,
                cancel_requested: false,
                error_code: (state != LlmWorkbenchRunState::Succeeded)
                    .then_some("resource.structure.task_not_completed"),
            },
            current_runtime_now(&refreshed)?,
        )?;
        if matches!(
            outcome,
            ResourceStage1DirectRuntimeOutcome::Paused
                | ResourceStage1DirectRuntimeOutcome::Waiting
                | ResourceStage1DirectRuntimeOutcome::Deferred
        ) {
            return Ok(outcome);
        }
        let disposition = if self
            .store
            .resource_structure_task_published(&task.owner_id, &task.external_task_ref)
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?
        {
            "accepted"
        } else {
            "dropped"
        };
        self.store
            .settle_resource_structure_report(
                &task.owner_id,
                &task.external_task_ref,
                disposition,
                false,
                now,
            )
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        self.try_ack_structure_report(&self.store, &task, &session, &report, disposition, now);
        self.release_session_authorities(&request.owner_id, &runtime.session.session_id);
        Ok(outcome)
    }

    fn prepare_structure_task(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        runtime: &Stage1DirectRuntimeSnapshot,
        now: u64,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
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
                now,
                Stage1SessionCommand::MarkSourceChanged,
            );
        }
        self.store
            .create_stage1_boundary_snapshot_from_scan(
                &request.owner_id,
                &runtime.session.session_id,
                request.generation,
                &format!(
                    "structure_snapshot_{}",
                    ipc::random_hex(12).map_err(|_| RUNTIME_RANDOM_UNAVAILABLE)?
                ),
                &runtime.session.source_fence_sha256,
                &scan,
                now,
            )
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        let external = format!(
            "structure_task_{}",
            ipc::random_hex(16).map_err(|_| RUNTIME_RANDOM_UNAVAILABLE)?
        );
        let submission = structure_request::desktop_structure_submission(
            &runtime.session.direct_prompt_catalog, &external, request.force_structure_rebuild,
        )
            .map_err(|_| RUNTIME_STATE_INVALID)?;
        let input_hash = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&submission).map_err(|_| RUNTIME_STATE_INVALID)?)
        );
        let prompt_hash = format!(
            "{:x}",
            Sha256::digest(
                submission["goal"]
                    .as_str()
                    .ok_or(RUNTIME_STATE_INVALID)?
                    .as_bytes()
            )
        );
        let binding_id = format!(
            "structure_binding_{}",
            ipc::random_hex(16).map_err(|_| RUNTIME_RANDOM_UNAVAILABLE)?
        );
        let private_token = ipc::random_hex(32).map_err(|_| RUNTIME_RANDOM_UNAVAILABLE)?;
        let prepared = prepare_stage1_direct_binding(Stage1DirectBindingFactoryInput {
            session: &runtime.session,
            stage: ResourceStage1RunBindingStage::Boundary,
            target: None,
            binding_id: &binding_id,
            public_run_id: &external,
            internal_job_id: &external,
            semantic_revision: next_semantic_revision(
                &runtime.binding_revision_heads,
                ResourceStage1RunBindingStage::Boundary,
                None,
            )?,
            input_sha256: &input_hash,
            prompt_sha256: &prompt_hash,
            private_token: &private_token,
            idempotency_key: &external,
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
            expires_at_unix_ms: now.saturating_add(STAGE1_DIRECT_AUTHORITY_TTL_MS),
        })
        .map_err(|_| RUNTIME_STATE_INVALID)?;
        self.store
            .create_resource_structure_task(
                request.lookup(),
                &prepared.binding,
                &request.workspace_id,
                &submission,
                now,
            )
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        Ok(ResourceStage1DirectRuntimeOutcome::Advanced)
    }

    fn install_structure_task_route(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        task: &ResourceStructureTaskRecord,
        session: &NativeWorkbenchSession,
        now: u64,
    ) -> Result<Option<ResourceStage1ToolContext>, &'static str> {
        let token = ipc::random_hex(32).map_err(|_| RUNTIME_RANDOM_UNAVAILABLE)?;
        let lease_expires_at_unix_ms = now
            .checked_add(STAGE1_DIRECT_AUTHORITY_TTL_MS)
            .ok_or(RUNTIME_STATE_INVALID)?;
        let context = match self.store.acquire_resource_structure_task_context(
            request.lookup(),
            &task.binding_id,
            &token,
            now,
            lease_expires_at_unix_ms,
        ) {
            Ok(context) => context,
            Err(error) if error.kind() == ResourceIdentityErrorKind::RevisionConflict => {
                return Ok(None);
            }
            Err(_) => return Err(RUNTIME_STORAGE_UNAVAILABLE),
        };
        let dispatcher = Arc::new(
            ResourceStage1HostToolDispatcher::new(
                Arc::clone(&self.store),
                context.clone(),
                ResourceStage1BoundaryScanContext {
                    package_root: request.package_root.clone(),
                    ignored_root_entry_names: request.ignored_root_entry_names.clone(),
                    allow_empty_structure: request.force_structure_rebuild,
                },
            )
            .map_err(|_| RUNTIME_STATE_INVALID)?,
        );
        let handler: LlmWorkbenchBackgroundHostRequestHandler =
            Arc::new(move |request| dispatcher.dispatch_structure_task(request));
        let trace = ipc::fresh_trace().map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?;
        let process = self
            .workbench
            .sidecar_process_id_for_actor(&request.owner_id, &trace)
            .map_err(|_| TRANSPORT_UNAVAILABLE)?
            .ok_or(TRANSPORT_UNAVAILABLE)?;
        let route = self
            .workbench
            .register_resource_structure_task_route(
                &request.owner_id,
                &task.external_task_ref,
                session,
                handler,
                &trace,
            )
            .map_err(|_| TRANSPORT_UNAVAILABLE)?;
        // Renewal replaces the same exact route name inside the bridge. Do
        // not unregister the previous handle after successful replacement.
        if let Err(error) =
            self.install_recovered_route(&task.binding_id, &task.session_id, route.clone(), process)
        {
            let _ = self
                .workbench
                .unregister_background_host_route_for_actor(&request.owner_id, &trace, &route);
            return Err(error);
        }
        Ok(Some(context))
    }

    fn begin_structure_task_dispatch(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        task: &ResourceStructureTaskRecord,
        session: &NativeWorkbenchSession,
        context: &ResourceStage1ToolContext,
        now: u64,
    ) -> Result<bool, &'static str> {
        let begun = (|| {
            session.require_current()?;
            let dispatch_now = ipc::unix_time_ms()
                .map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?
                .max(now);
            // Cancellation can see the committed marker on another connection
            // immediately. Publish its local witness first, without keeping
            // this mutex or any database lock across a Workbench call.
            self.state.live_structure_sessions
                .lock()
                .map_err(|_| RUNTIME_GATE_UNAVAILABLE)?
                .insert(task.external_task_ref.clone(), session.clone());
            match self.store.begin_resource_structure_task_dispatch(
                request.lookup(),
                &task.workspace_id,
                context,
                dispatch_now,
            ) {
                Ok(()) => Ok(true),
                Err(error) if error.kind() == ResourceIdentityErrorKind::RevisionConflict => {
                    Ok(false)
                }
                Err(_) => Err(RUNTIME_STORAGE_UNAVAILABLE),
            }
        })();
        if !matches!(begun, Ok(true)) {
            // This pass will not send. Drop its standby capability under the
            // execution gate, before a resume can register the same route.
            let _ = self.forget_structure_session(&task.external_task_ref);
            self.release_binding_authority(&request.owner_id, &task.binding_id);
        }
        begun
    }

    fn original_structure_session(
        &self,
        identity: &DesktopIdentityState,
        task: &ResourceStructureTaskRecord,
    ) -> Result<Option<NativeWorkbenchSession>, &'static str> {
        let session = self.state
            .live_structure_sessions
            .lock()
            .map_err(|_| RUNTIME_GATE_UNAVAILABLE)?
            .get(&task.external_task_ref)
            .cloned();
        let Some(session) = session else {
            return Ok(None);
        };
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("resource.index_session_interrupted")?;
        if scope.native.owner_person_id != task.owner_id
            || scope.native.personal_workspace_id != task.workspace_id
            || !session.matches_owner(&scope)
        {
            return Err("resource.index_session_interrupted");
        }
        Ok(Some(session))
    }

    fn forget_structure_session(&self, external_ref: &str) -> Result<(), &'static str> {
        self.state.live_structure_sessions
            .lock()
            .map_err(|_| RUNTIME_GATE_UNAVAILABLE)?
            .remove(external_ref);
        Ok(())
    }

    fn fail_structure_task_before_handoff(
        &self,
        request: &ResourceStage1DirectRuntimeRequest,
        task: &ResourceStructureTaskRecord,
        error: &str,
        now: u64,
    ) -> Result<ResourceStage1DirectRuntimeOutcome, &'static str> {
        self.store
            .fail_stage1_direct_session_for_index_run(request.lookup(), error, now)
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        self.forget_structure_session(&task.external_task_ref)?;
        self.release_session_authorities(&request.owner_id, &task.session_id);
        Ok(ResourceStage1DirectRuntimeOutcome::Failed)
    }
}

fn report_domain_state(report: &Value) -> Result<LlmWorkbenchRunState, &'static str> {
    match report.get("terminal_disposition").and_then(Value::as_str) {
        Some("completed")
            if [
                "acceptance_coverage_verified",
                "required_evidence_committed",
                "structured_self_review_committed",
            ]
            .iter()
            .all(|key| report.get(key).and_then(Value::as_bool) == Some(true)) =>
        {
            Ok(LlmWorkbenchRunState::Succeeded)
        }
        Some("completed" | "failed" | "blocked") => Ok(LlmWorkbenchRunState::Failed),
        Some("cancelled") => Ok(LlmWorkbenchRunState::Cancelled),
        _ => Err(TASK_PROTOCOL_INVALID),
    }
}

fn original_structure_worker_retired(
    session: &NativeWorkbenchSession,
    owner: &str,
    workspace: &str,
) -> bool {
    // This exact native proof retires the original control incarnation, not
    // the OS process or effects that may already have committed.
    session
        .interruption_proof()
        .is_some_and(|proof| proof.matches(owner, workspace, session.runtime_instance_ref()))
}

/// The only submit caller is the original active parent. It can check a lost
/// response with the exact frozen payload/key in the same authenticated worker.
fn submit_structure_task_execution(
    store: &PostgresResourceIdentityStore,
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    task: &ResourceStructureTaskRecord,
    session: &NativeWorkbenchSession,
    first_dispatch: bool,
    now: u64,
) -> Result<Option<String>, &'static str> {
    if let Some(execution) = &task.execution_ref {
        return Ok(Some(execution.clone()));
    }
    if !task.submit_started {
        return Err(TASK_PROTOCOL_INVALID);
    }
    let response = match task_call(
        workbench,
        task,
        session,
        task.submission.clone(),
        Duration::from_secs(10),
    ) {
        Ok(response) => response,
        Err(INTERRUPTED) => return Err(INTERRUPTED),
        Err(code @ (CHAT_UNCONFIGURED | FORBIDDEN)) => {
            return Err(if first_dispatch { code } else { UNCONFIRMED });
        }
        // The frozen bridge deliberately folds several protocol errors into
        // this code, including cases without a definitive admission outcome.
        Err(REQUEST_INVALID) => return Err(UNCONFIRMED),
        Err(_) => return Ok(None),
    };
    if response.get("schema_version").and_then(Value::as_str) != Some("2.0")
        || response.get("operation").and_then(Value::as_str) != Some("llm.task.submit.result")
        || response.get("caller_idempotency_key") != task.submission.get("caller_idempotency_key")
        || response.get("task_port_ref").and_then(Value::as_str) != Some(STRUCTURE_TASK_PORT)
    {
        return Err(TASK_PROTOCOL_INVALID);
    }
    if response.get("admitted").and_then(Value::as_bool) != Some(true) {
        return Err(unadmitted_structure_response(&response, first_dispatch));
    }
    if response.get("disposition").and_then(Value::as_str) != Some("admitted")
        || response.get("retryable").and_then(Value::as_bool) != Some(false)
    {
        return Err(TASK_PROTOCOL_INVALID);
    }
    let execution = response
        .get("execution_ref")
        .and_then(Value::as_str)
        .ok_or(TASK_PROTOCOL_INVALID)?;
    store
        .bind_resource_structure_task_execution(
            &task.owner_id,
            &task.external_task_ref,
            execution,
            now,
        )
        .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
    Ok(Some(execution.to_owned()))
}

fn unadmitted_structure_response(response: &Value, first_dispatch: bool) -> &'static str {
    // Backpressure is not an admission. End this local attempt instead of
    // occupying a worker and resubmitting before the retry-after deadline.
    if capacity_refusal(response) {
        if first_dispatch { POOL_EXHAUSTED } else { UNCONFIRMED }
    } else {
        TASK_PROTOCOL_INVALID
    }
}

fn pull_report(
    store: &PostgresResourceIdentityStore,
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    task: &ResourceStructureTaskRecord,
    session: &NativeWorkbenchSession,
    now: u64,
) -> Result<Option<Value>, &'static str> {
    if let Some(report) = &task.terminal_report {
        return Ok(Some(report.clone()));
    }
    let execution = task.execution_ref.as_deref();
    let limit = if execution.is_some() { 1 } else { 50 };
    let response = task_call(
        workbench,
        task,
        session,
        json!({"schema_version":"2.0","operation":"llm.task.terminal-report.pull",
            "execution_ref":execution,"limit":limit}),
        STAGE1_WORKBENCH_CONTROL_TIMEOUT,
    )?;
    let Some(report) = original_terminal_report(&response, &task.external_task_ref, execution)?
    else {
        return Ok(None);
    };
    if execution.is_none() {
        let reported_execution = report
            .get("execution_ref")
            .and_then(Value::as_str)
            .ok_or(TASK_PROTOCOL_INVALID)?;
        store
            .bind_resource_structure_task_execution(
                &task.owner_id,
                &task.external_task_ref,
                reported_execution,
                now,
            )
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
    }
    store
        .record_resource_structure_terminal_report(
            &task.owner_id,
            &task.external_task_ref,
            report,
            now,
        )
        .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
    Ok(Some(report.clone()))
}

fn original_terminal_report<'a>(
    response: &'a Value,
    external_ref: &str,
    execution: Option<&str>,
) -> Result<Option<&'a Value>, &'static str> {
    if response.get("schema_version").and_then(Value::as_str) != Some("2.0")
        || response.get("operation").and_then(Value::as_str)
            != Some("llm.task.terminal-report.pull.result")
    {
        return Err(TASK_PROTOCOL_INVALID);
    }
    let reports = response
        .get("reports")
        .and_then(Value::as_array)
        .ok_or(TASK_PROTOCOL_INVALID)?;
    if reports.len() > if execution.is_some() { 1 } else { 50 } {
        return Err(TASK_PROTOCOL_INVALID);
    }
    // A revoked parent may not submit to discover an unknown execution. Only
    // the same worker's authentic report with the exact external ref can bind it.
    let mut matches = reports.iter().filter(|report| {
        execution.is_some()
            || report.get("external_task_ref").and_then(Value::as_str) == Some(external_ref)
    });
    let Some(report) = matches.next() else {
        return Ok(None);
    };
    let reported_execution = report
        .get("execution_ref")
        .and_then(Value::as_str)
        .ok_or(TASK_PROTOCOL_INVALID)?;
    if matches.next().is_some()
        || execution.is_some_and(|execution| execution != reported_execution)
        || report.get("external_task_ref").and_then(Value::as_str) != Some(external_ref)
        || report.get("task_port_ref").and_then(Value::as_str) != Some(STRUCTURE_TASK_PORT)
        || report.get("schema_version").and_then(Value::as_str) != Some("terminal-report.v1")
    {
        return Err(TASK_PROTOCOL_INVALID);
    }
    report_domain_state(report)?;
    Ok(Some(report))
}

fn ack_report(
    store: &PostgresResourceIdentityStore,
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    task: &ResourceStructureTaskRecord,
    session: &NativeWorkbenchSession,
    report: &Value,
    disposition: &str,
    now: u64,
) -> Result<(), &'static str> {
    let report_ref = report
        .get("report_ref")
        .and_then(Value::as_str)
        .ok_or(TASK_PROTOCOL_INVALID)?;
    let caller_idempotency_key = format!("structure-ack-{}", task.external_task_ref);
    let mut request = json!({"schema_version":"2.0","operation":"llm.task.terminal-report.ack",
        "caller_idempotency_key":caller_idempotency_key,"report_ref":report_ref,"disposition":disposition});
    if disposition == "dropped" {
        request["reason"] = json!("The resource domain did not publish this task's candidate.")
    }
    let response = task_call(
        workbench,
        task,
        session,
        request,
        STAGE1_WORKBENCH_CONTROL_TIMEOUT,
    )?;
    if response.get("schema_version").and_then(Value::as_str) != Some("2.0")
        || response.get("operation").and_then(Value::as_str)
            != Some("llm.task.terminal-report.ack.result")
        || response
            .get("caller_idempotency_key")
            .and_then(Value::as_str)
            != Some(caller_idempotency_key.as_str())
        || response.get("disposition").and_then(Value::as_str) != Some(disposition)
        || response.get("acknowledged").and_then(Value::as_bool) != Some(true)
        || response.get("report_ref").and_then(Value::as_str) != Some(report_ref)
    {
        return Err(TASK_PROTOCOL_INVALID);
    }
    store
        .settle_resource_structure_report(
            &task.owner_id,
            &task.external_task_ref,
            disposition,
            true,
            now,
        )
        .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)
}

fn cancel_structure_task(
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    task: &ResourceStructureTaskRecord,
    session: &NativeWorkbenchSession,
    execution_ref: &str,
) -> Result<bool, &'static str> {
    let caller_key = format!("structure-cancel-{}", task.external_task_ref);
    let response = task_call(
        workbench,
        task,
        session,
        json!({
            "schema_version":"2.0", "operation":"llm.task.cancel",
            "caller_idempotency_key":caller_key, "execution_ref":execution_ref,
            "reason":"The resource domain task is no longer active."
        }),
        STAGE1_WORKBENCH_CONTROL_TIMEOUT,
    )?;
    if response.get("schema_version").and_then(Value::as_str) != Some("2.0")
        || response.get("operation").and_then(Value::as_str) != Some("llm.task.cancel.result")
        || response
            .get("caller_idempotency_key")
            .and_then(Value::as_str)
            != Some(caller_key.as_str())
        || response.get("execution_ref").and_then(Value::as_str) != Some(execution_ref)
    {
        return Err(TASK_PROTOCOL_INVALID);
    }
    match response.get("disposition").and_then(Value::as_str) {
        Some("cancelling" | "already_cancelling" | "already_terminal") => Ok(true),
        Some("not_found") => Ok(false),
        _ => Err(TASK_PROTOCOL_INVALID),
    }
}

impl ResourceStage1DirectRuntime {
    /// Delivery remains independent of the original resource claim, but is
    /// bounded to its original authenticated Task worker and never resubmits.
    pub(crate) fn drain_structure_task_reports(
        &self,
        store: &PostgresResourceIdentityStore,
        identity: &DesktopIdentityState,
        owner: &str,
    ) -> Result<(), &'static str> {
        let mut observed_refs: Vec<String> = self.state
            .live_structure_sessions
            .lock()
            .map_err(|_| RUNTIME_GATE_UNAVAILABLE)?
            .keys()
            .cloned()
            .collect();
        if observed_refs.is_empty() {
            return Ok(());
        }
        let start = self.state
            .structure_report_scan_offset
            .fetch_add(REPORT_DRAIN_LIMIT, Ordering::Relaxed)
            % observed_refs.len();
        observed_refs.rotate_left(start);
        observed_refs.truncate(REPORT_DRAIN_LIMIT);
        let tasks = store
            .pending_resource_structure_reports(owner, &observed_refs)
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        let now = ipc::unix_time_ms().map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?;
        for task in tasks {
            let _ = self.drain_structure_task_record(store, identity, task, now);
        }
        Ok(())
    }

    pub(crate) fn cancel_structure_task_for_outbox(
        &self,
        identity: &DesktopIdentityState,
        task: &ResourceStructureTaskRecord,
    ) -> Result<bool, &'static str> {
        let Some(session) = self.original_structure_session(identity, task)? else {
            // No live capability; this only retires the local cleanup request.
            // It is not an assertion of remote cancellation or zero effect.
            return Ok(true);
        };
        if !task.submit_started
            || task.terminal_report.is_some()
            || original_structure_worker_retired(&session, &task.owner_id, &task.workspace_id)
        {
            return Ok(true);
        }
        session
            .require_current()
            .map_err(|_| TRANSPORT_UNAVAILABLE)?;
        let execution_ref = task
            .execution_ref
            .as_deref()
            .ok_or("resource.structure.cancel_outcome_unknown")?;
        cancel_structure_task(&self.workbench, task, &session, execution_ref)
    }

    fn try_ack_structure_report(
        &self,
        store: &PostgresResourceIdentityStore,
        task: &ResourceStructureTaskRecord,
        session: &NativeWorkbenchSession,
        report: &Value,
        disposition: &str,
        now: u64,
    ) {
        if ack_report(
            store,
            &self.workbench,
            task,
            session,
            report,
            disposition,
            now,
        )
        .is_ok()
        {
            let _ = self.forget_structure_session(&task.external_task_ref);
        }
    }

    fn drain_structure_task_record(
        &self,
        store: &PostgresResourceIdentityStore,
        identity: &DesktopIdentityState,
        task: ResourceStructureTaskRecord,
        now: u64,
    ) -> Result<(), &'static str> {
        let Some(session) = self.original_structure_session(identity, &task)? else {
            return Ok(());
        };
        if task.acknowledged
            || !task.submit_started
            || original_structure_worker_retired(&session, &task.owner_id, &task.workspace_id)
        {
            return self.forget_structure_session(&task.external_task_ref);
        }
        if session.require_current().is_err() {
            return Ok(());
        }
        let published = store
            .resource_structure_task_published(&task.owner_id, &task.external_task_ref)
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        if !published
            && task.terminal_report.is_none()
            && let Some(execution_ref) = task.execution_ref.as_deref()
        {
            let _ = cancel_structure_task(&self.workbench, &task, &session, execution_ref);
        }
        let Some(report) = pull_report(store, &self.workbench, &task, &session, now)? else {
            return Ok(());
        };
        let disposition = task
            .processing_disposition
            .as_deref()
            .unwrap_or(if published { "accepted" } else { "dropped" });
        store
            .settle_resource_structure_report(
                &task.owner_id,
                &task.external_task_ref,
                disposition,
                false,
                now,
            )
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        self.try_ack_structure_report(store, &task, &session, &report, disposition, now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "requires managed scratch and the prepared PostgreSQL Windows runtime"]
    fn structure_pause_checkpoints_and_resumes_the_original_unsubmitted_claim() {
        use crate::llm_workbench::DesktopLlmWorkbenchState;
        use yichen_contracts::{
            RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS, ResourceIndexBatchEngineSelector,
            ResourceIndexExecutionSnapshot, ResourceIndexStageExecutionMode, ResourceManagerIndexBatch,
            ResourceManagerIndexControlAction::{Pause, Resume}, ResourceManagerIndexControlRequest,
            ResourceManagerIndexControlState::{Active, PauseRequested, Paused},
            ResourceManagerIndexRun, ResourceManagerIndexRunStatus::WaitingForChannel,
            ResourceManagerIndexStatus, ResourceManagerScanScope,
            default_resource_stage1_direct_prompt_catalog,
        };
        use yichen_postgres_runtime::{
            BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
            WorkspaceDatabaseKey,
        };
        use yichen_resource::stage1_direct::{
            ResourceStructureSessionBuildInput, build_resource_structure_session,
        };
        use yichen_resource::{
            CreateStage1DirectSessionForClaimedRunRequest, ResourceManagerCredentialAcquirer,
            claim_manager_credential_template, read_manager_resource_at_credential_path,
            resource_migration_set,
        };

        let scratch = std::env::var_os("YICHEN_ARTIFACT_OUTPUT").expect("managed run scratch");
        let root = tempfile::tempdir_in(scratch).expect("isolated fixture root");
        let pg = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("fixture runtime"));
        let data = root.path().join("cluster");
        let credential = BootstrapCredential::from_secret("a".repeat(64)).unwrap();
        PostgresClusterInitializer::new(&pg, &data)
            .unwrap()
            .initialize(&credential)
            .unwrap();
        let mut cluster = PostgresProcessManager::new(&pg, &data, credential).unwrap();
        cluster.start().unwrap();
        let databases = cluster.database_catalog().unwrap();
        let workspace = WorkspaceDatabaseKey::new("b".repeat(32)).unwrap();
        databases.ensure_workspace_database(&workspace).unwrap();
        let target = DatabaseTarget::workspace(&workspace);
        databases.apply_migrations(&target, &resource_migration_set().unwrap()).unwrap();
        let store = Arc::new(PostgresResourceIdentityStore::new(databases.connect(&target).unwrap()));

        let package_root = root.path().join("package");
        std::fs::create_dir(&package_root).unwrap();
        std::fs::write(package_root.join("note.txt"), b"Synthetic structure fixture").unwrap();
        let template = ResourceManagerCredentialAcquirer::new().acquire_managed(&package_root).unwrap();
        let now = ipc::unix_time_ms().unwrap();
        let source = read_manager_resource_at_credential_path(&package_root.join(template), now).unwrap();
        let mut resource = claim_manager_credential_template(&source, 17, now).unwrap();
        let expected_revision = resource.record_revision;
        resource.record_revision += 1;
        resource.status = ResourceManagerIndexStatus::WaitingForChannel;
        let owner = "structure-pause-owner";
        let runtime_id = "structure-pause-runtime";
        let worker = "structure-pause-worker";
        let scope = ResourceManagerScanScope {
            scan_scope_id: "structure-pause-scope".into(),
            root_display_name: "Synthetic resources".into(),
            activated_at_unix_ms: now,
            generation: 1,
        };
        store.ensure_active_identity(resource.resource_id, now).unwrap();
        store.save_catalog_location_inventory(owner, 0, &scope, std::slice::from_ref(&resource), now).unwrap();
        let batch = ResourceManagerIndexBatch {
            batch_id: "structure-pause-batch".into(),
            prompt: String::new(),
            engine_selector: ResourceIndexBatchEngineSelector::Stage1DirectV1,
            stage1_direct_prompt_catalog: Some(default_resource_stage1_direct_prompt_catalog()),
            execution_mode: ResourceIndexStageExecutionMode::Automatic,
            stage_workflow: None,
            fact_review_rerun: None,
            stage1_direct_target_plan: None,
            fact_reindex_entries: vec![],
            scheme_revision: 1,
            default_max_output_tokens: RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
            custom_fields: vec![],
            prompt_catalog: None,
            pipeline_snapshot: None,
            execution_snapshot: ResourceIndexExecutionSnapshot::workbench_managed(),
            resolved_llm_route: None,
            force: false,
            stage1_structure_only: true,
            status: WaitingForChannel,
            resource_count: 1,
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
        };
        let run = ResourceManagerIndexRun {
            run_id: "structure-pause-parent".into(),
            batch_id: batch.batch_id.clone(),
            entry_id: resource.entry_id.clone(),
            expected_revision,
            status: WaitingForChannel,
            error_code: None,
            llm_invocation: None,
            stage1_direct_target_plan: None,
            created_at_unix_ms: now,
            updated_at_unix_ms: now,
        };
        store.create_index_batch(owner, runtime_id, &batch, &[run]).unwrap();
        let claim = store.claim_next_structure_index_run_in_batch(
            owner, runtime_id, worker, &batch.batch_id, now, now + 60_000,
        ).unwrap().expect("synthetic structure claim");
        let request = ResourceStage1DirectRuntimeRequest {
            owner_id: owner.into(),
            workspace_id: "structure-pause-workspace".into(),
            batch_id: claim.batch.batch_id.clone(),
            parent_run_id: claim.run.run_id.clone(),
            resource_id: claim.resource.resource_id,
            generation: claim.resource.record_revision,
            runtime_session_id: runtime_id.into(),
            parent_worker_id: worker.into(),
            stage1_started_at_unix_ms: claim.stage1_started_at_unix_ms.unwrap(),
            task_timeout_seconds: 0,
            package_root,
            ignored_root_entry_names: vec![claim.resource.credential_file_name.clone()],
            stage1_structure_only: true,
            force_structure_rebuild: false,
        };
        let source_fence_sha256 = scan_resource_boundary_stage1_snapshot(
            &request.package_root, Path::new("."), &request.ignored_root_entry_names,
        ).unwrap().preview.source_fence_sha256;
        let session = build_resource_structure_session(ResourceStructureSessionBuildInput {
            owner, batch: &claim.batch, run: &claim.run, resource_id: request.resource_id,
            generation: request.generation, session_id: "structure-pause-child".into(),
            source_fence_sha256, now,
        }).unwrap();
        store.create_stage1_direct_session_for_claimed_run(
            CreateStage1DirectSessionForClaimedRunRequest { session: &session, claim: &claim },
        ).unwrap();

        let layout = yichen_runtime::DataRootLayout::initialize(
            &std::env::current_exe().unwrap(), Some(&root.path().join("runtime")),
        ).unwrap();
        let identity = DesktopIdentityState::new_for_test(layout.clone(), "structure-pause-fixture");
        let workbench = DesktopLlmWorkbenchState::new(layout);
        let runtime = ResourceStage1DirectRuntime::new(
            Arc::clone(&store), workbench.runtime_bridge(), Default::default(),
        );
        let tick = || runtime.run_once(&request, &identity);
        let snapshot = || runtime.load_runtime(&request).unwrap();
        let control = |action| {
            let current = store.read_index_batch_control(owner, &batch.batch_id).unwrap().unwrap();
            store.apply_structure_index_batch_control(owner, &ResourceManagerIndexControlRequest {
                batch_id: batch.batch_id.clone(), expected_control_revision: current.revision, action,
            }, ipc::unix_time_ms().unwrap()).unwrap().control.state
        };

        assert_eq!(control(Pause), PauseRequested);
        assert_eq!(tick(), Ok(ResourceStage1DirectRuntimeOutcome::Paused));
        let stopped = snapshot();
        assert_eq!(stopped.parent_control_state, Paused);
        assert_eq!(stopped.session.paused_from_status, Some(ResourceStage1SessionStatus::Queued));
        assert!(stopped.bindings.is_empty());
        assert_eq!(control(Resume), Active);
        assert_eq!(tick(), Ok(ResourceStage1DirectRuntimeOutcome::Advanced));
        let resumed = snapshot();
        assert_eq!(resumed.parent_run_id, claim.run.run_id);
        assert_eq!(resumed.session.session_id, session.session_id);
        assert_eq!(resumed.session.generation, session.generation);
        assert_eq!(resumed.session.status, ResourceStage1SessionStatus::Running);
        assert!(resumed.bindings.is_empty());

        assert_eq!(tick(), Ok(ResourceStage1DirectRuntimeOutcome::Advanced));
        let binding = snapshot().bindings[0].clone();
        assert_eq!(binding.state, ResourceStage1RunBindingState::Prepared);
        let leased_at = ipc::unix_time_ms().unwrap().max(binding.updated_at_unix_ms);
        let standby = store.acquire_resource_structure_task_context(
            request.lookup(), &binding.binding_id, &"a".repeat(64), leased_at, leased_at + 60_000,
        ).expect("prepare the host lease before the pause arrives");
        let prepared = snapshot().bindings;
        assert_eq!(control(Pause), PauseRequested);
        assert_eq!(
            store.begin_resource_structure_task_dispatch(
                request.lookup(), &request.workspace_id, &standby, leased_at,
            ).expect_err("no dispatch grant after pause").kind(),
            ResourceIdentityErrorKind::RevisionConflict,
        );
        assert_eq!(tick(), Ok(ResourceStage1DirectRuntimeOutcome::Paused));
        let stopped = snapshot();
        assert_eq!(stopped.parent_control_state, Paused);
        assert_eq!(stopped.bindings, prepared);
        let task = store.load_resource_structure_task(owner, &binding.public_run_id).unwrap().unwrap();
        assert!(!task.submit_started && task.execution_ref.is_none());
        assert!(runtime.state.live_structure_sessions.lock().unwrap().is_empty());
        assert_eq!(tick(), Ok(ResourceStage1DirectRuntimeOutcome::Paused));
        assert_eq!(snapshot(), stopped);
        assert_eq!(control(Resume), Active);
        {
            // Observe resume before the workbench send path without starting
            // any sidecar or configuring a model for this fixture.
            let _gate = runtime.hold_gate_for_test(&request);
            assert_eq!(tick(), Ok(ResourceStage1DirectRuntimeOutcome::Deferred));
            let resumed = snapshot();
            assert_eq!(resumed.parent_run_id, claim.run.run_id);
            assert_eq!(resumed.session.session_id, session.session_id);
            assert_eq!(resumed.session.status, ResourceStage1SessionStatus::Running);
            assert_eq!(resumed.bindings, prepared);
        }

        drop(runtime);
        drop(store);
        cluster.stop(yichen_runtime::StopReason::ApplicationShutdown).unwrap();
    }

    #[test]
    fn first_capacity_refusal_does_not_disprove_an_earlier_unknown_submit() {
        let mut r = json!({"admitted":false,"retryable":true,"disposition":"agent_name_pool_exhausted",
            "error":{"code":"agent_name_pool_exhausted"},"retry_after_unix_ms":60_000,
            "execution_ref":null,"lifecycle_state":null,"display":null});
        assert_eq!(unadmitted_structure_response(&r, true), POOL_EXHAUSTED);
        assert_eq!(unadmitted_structure_response(&r, false), UNCONFIRMED);
        r["execution_ref"] = json!("unexpected_ref");
        assert_eq!(unadmitted_structure_response(&r, true), TASK_PROTOCOL_INVALID);
    }
    #[test]
    fn terminal_success_requires_complete_workbench_acceptance() {
        let mut report = json!({"terminal_disposition":"completed","acceptance_coverage_verified":true,
            "required_evidence_committed":true,"structured_self_review_committed":true});
        assert_eq!(
            report_domain_state(&report).expect(
                "expected a value in test terminal success requires complete workbench acceptance"
            ),
            LlmWorkbenchRunState::Succeeded
        );
        report["required_evidence_committed"] = json!(false);
        assert_eq!(
            report_domain_state(&report).expect(
                "expected a value in test terminal success requires complete workbench acceptance"
            ),
            LlmWorkbenchRunState::Failed
        );
        report["terminal_disposition"] = json!("running");
        assert!(report_domain_state(&report).is_err());
    }

    #[test]
    fn read_only_unknown_submit_check_only_binds_its_exact_report() {
        let execution = format!("task:{}", "a".repeat(64));
        let report = json!({"schema_version":"terminal-report.v1", "external_task_ref":"original",
            "execution_ref":execution, "task_port_ref":STRUCTURE_TASK_PORT,
            "terminal_disposition":"cancelled"});
        let mut other = report.clone();
        other["external_task_ref"] = json!("other");
        let reply = |reports: Vec<Value>| {
            json!({"schema_version":"2.0",
            "operation":"llm.task.terminal-report.pull.result", "reports":reports})
        };
        assert_eq!(
            original_terminal_report(&reply(vec![other.clone()]), "original", None),
            Ok(None)
        );
        assert_eq!(
            original_terminal_report(
                &reply(vec![other.clone(), report.clone()]),
                "original",
                None
            ),
            Ok(Some(&report))
        );
        assert!(
            original_terminal_report(
                &reply(vec![report.clone(), report.clone()]),
                "original",
                None
            )
            .is_err()
        );
        assert!(
            original_terminal_report(&reply(vec![other]), "original", Some(&execution)).is_err()
        );
        let mut other_port = report.clone();
        other_port["task_port_ref"] = json!("port:llm-workbench-module-v2");
        assert!(original_terminal_report(&reply(vec![other_port]), "original", None).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn structure_retirement_requires_exact_original_worker_and_owner() {
        let actor = crate::component_user_data::loan::tests::NativeFixture::new();
        let mut worker = crate::llm_workbench::NativeSessionFixture::start(&actor.scope);
        let original = worker.session();
        let owner = &actor.scope.native.owner_person_id;
        let workspace = &actor.scope.native.personal_workspace_id;
        assert!(!original_structure_worker_retired(
            &original, owner, workspace
        ));

        worker.restart();
        assert!(original_structure_worker_retired(
            &original, owner, workspace
        ));
        assert!(!original_structure_worker_retired(
            &original,
            "wrong-person",
            workspace
        ));
        assert!(!original_structure_worker_retired(
            &original,
            owner,
            "wrong-workspace"
        ));
        assert!(!original_structure_worker_retired(
            &worker.session(),
            owner,
            workspace
        ));
    }
}
