//! One package, one standard Workbench Task. Stage 1 rows remain the domain
//! candidate/commit ledger; legacy Run payloads never cross this adapter.

use super::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{ResourceStage1SessionStage, ResourceStage1SessionStatus};
use yichen_resource::ResourceStructureTaskRecord;
use yichen_resource::stage1_direct_prompts::{
    ResourceStage1DirectPromptKind, render_stage1_direct_prompt_from_catalog,
};

pub(crate) const STRUCTURE_TASK_PORT: &str = "port:llm-workbench-resource-structure-v2";
const TASK_PROTOCOL_INVALID: &str = "resource.structure.task_protocol_invalid";
const STRUCTURE_TASK_LEASE_RENEWAL_MARGIN_MS: u64 = 60 * 60 * 1_000;

fn task_call(
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    owner: &str,
    workspace: &str,
    task: Value,
) -> Result<Value, &'static str> {
    let trace = ipc::fresh_trace().map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?;
    let operation = task
        .get("operation")
        .and_then(Value::as_str)
        .ok_or(TASK_PROTOCOL_INVALID)?
        .to_owned();
    workbench
        .resource_structure_task_request(
            owner,
            workspace,
            &trace,
            &operation,
            task,
            Instant::now() + Duration::from_secs(10),
        )
        .map_err(|_| "resource.structure.task_transport_unavailable")
}

fn structure_submission(
    runtime: &Stage1DirectRuntimeSnapshot,
    external: &str,
) -> Result<Value, &'static str> {
    let goal = render_stage1_direct_prompt_from_catalog(
        &runtime.session.direct_prompt_catalog,
        ResourceStage1DirectPromptKind::Boundary,
        None,
    )
    .map_err(|_| RUNTIME_STATE_INVALID)?;
    // The established structure policy is submitted once. Workbench owns its
    // plan, reviews, model selection, budgets and terminal decision.
    Ok(json!({
        "schema_version":"2.0", "operation":"llm.task.submit",
        "caller_idempotency_key":external, "external_task_ref":external,
        "task_port_ref":STRUCTURE_TASK_PORT, "goal":goal.replace(['\n', '\r'], " "),
        "acceptance_contract": {
            "summary":"Determine and submit the complete resource-item boundary structure of this package.",
            "criteria":[
                "Inspect the package through the resource structure directory tools.",
                "Select existing relative paths with no duplicate or ancestor/descendant overlap.",
                "Use an empty selection only when the host-authorized force rebuild exposes no visible source entries.",
                "Commit the complete selection through resource_structure_complete_structure and obtain accepted=true."
            ],
            "forbidden_outcomes":["Treating a prose answer as a committed structure.","Publishing facts or information outside this structure task."]
        },
        "context":{}, "business_input":{}
    }))
}

impl ResourceStage1DirectRuntime {
    pub(super) fn run_structure_task_once(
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
                let _ = drain_structure_task_record(&self.store, &self.workbench, task, now);
            }
            self.release_session_authorities(&request.owner_id, &runtime.session.session_id);
            return Ok(outcome);
        }
        if runtime.session.status == ResourceStage1SessionStatus::Cancelling {
            return self.finish_local_cancellation_without_route(request, &runtime);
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
        if binding.state == ResourceStage1RunBindingState::Prepared {
            if !runtime.parent_accepts_new_work {
                return Ok(ResourceStage1DirectRuntimeOutcome::Paused);
            }
            self.store
                .submit_stage1_direct_binding_for_index_run(
                    SubmitStage1DirectBindingForIndexRunRequest {
                        lookup: request.lookup(),
                        binding_id: &binding.binding_id,
                        updated_at_unix_ms: now,
                    },
                )
                .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        }
        let route_lease_is_current =
            binding.expires_at_unix_ms > now.saturating_add(STRUCTURE_TASK_LEASE_RENEWAL_MARGIN_MS);
        if !route_lease_is_current
            || !self.routed_authority_is_current(&request.owner_id, &binding.binding_id)?
        {
            self.install_structure_task_route(request, &task, now)?;
        }
        if task.execution_ref.is_none() {
            if !runtime.parent_accepts_new_work {
                return Ok(ResourceStage1DirectRuntimeOutcome::Paused);
            }
            let Some(execution) =
                submit_structure_task_execution(&self.store, &self.workbench, &task, now)?
            else {
                return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
            };
            task.submit_started = true;
            task.execution_ref = Some(execution);
        }
        let Some(report) = pull_report(&self.store, &self.workbench, &task, now)? else {
            return Ok(ResourceStage1DirectRuntimeOutcome::Waiting);
        };
        let refreshed = self.load_runtime(request)?;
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
                    let _ =
                        ack_report(&self.store, &self.workbench, &task, &report, "dropped", now);
                    self.release_session_authorities(
                        &request.owner_id,
                        &refreshed.session.session_id,
                    );
                    return Ok(outcome);
                }
                Err(_) => return Ok(ResourceStage1DirectRuntimeOutcome::Waiting),
                Ok(_) => {}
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
        let _ = ack_report(
            &self.store,
            &self.workbench,
            &task,
            &report,
            disposition,
            now,
        );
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
        let submission = structure_submission(runtime, &external)?;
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
        now: u64,
    ) -> Result<(), &'static str> {
        let token = ipc::random_hex(32).map_err(|_| RUNTIME_RANDOM_UNAVAILABLE)?;
        let lease_expires_at_unix_ms = now
            .checked_add(STAGE1_DIRECT_AUTHORITY_TTL_MS)
            .ok_or(RUNTIME_STATE_INVALID)?;
        let context = self
            .store
            .acquire_resource_structure_task_context(
                request.lookup(),
                &task.binding_id,
                &token,
                now,
                lease_expires_at_unix_ms,
            )
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        let dispatcher = Arc::new(
            ResourceStage1HostToolDispatcher::new(
                Arc::clone(&self.store),
                context,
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
        let route = self
            .workbench
            .register_resource_structure_task_route(
                &request.owner_id,
                &task.external_task_ref,
                handler,
                &trace,
            )
            .map_err(|_| "resource.structure.task_transport_unavailable")?;
        let process = self
            .workbench
            .sidecar_process_id_for_actor(&request.owner_id, &trace)
            .map_err(|_| "resource.structure.task_transport_unavailable")?
            .ok_or("resource.structure.task_transport_unavailable")?;
        self.install_recovered_route(&task.binding_id, &task.session_id, route, process)?;
        Ok(())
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

/// Replays the immutable submit under its original caller idempotency key.
/// The durable marker is written first, so cancellation/recovery can resolve
/// an admitted Task even when the original response was lost.
pub(crate) fn submit_structure_task_execution(
    store: &PostgresResourceIdentityStore,
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    task: &ResourceStructureTaskRecord,
    now: u64,
) -> Result<Option<String>, &'static str> {
    if let Some(execution) = &task.execution_ref {
        return Ok(Some(execution.clone()));
    }
    if !task.submit_started {
        store
            .mark_resource_structure_task_submit_started(
                &task.owner_id,
                &task.external_task_ref,
                now,
            )
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
    }
    let response = match task_call(
        workbench,
        &task.owner_id,
        &task.workspace_id,
        task.submission.clone(),
    ) {
        Ok(response) => response,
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
        return Ok(None);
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

fn pull_report(
    store: &PostgresResourceIdentityStore,
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    task: &ResourceStructureTaskRecord,
    now: u64,
) -> Result<Option<Value>, &'static str> {
    if let Some(report) = &task.terminal_report {
        return Ok(Some(report.clone()));
    }
    let execution = task.execution_ref.as_deref().ok_or(TASK_PROTOCOL_INVALID)?;
    let response = task_call(
        workbench,
        &task.owner_id,
        &task.workspace_id,
        json!({"schema_version":"2.0",
        "operation":"llm.task.terminal-report.pull","execution_ref":execution,"limit":1}),
    )?;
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
    let Some(report) = reports.first() else {
        return Ok(None);
    };
    if reports.len() != 1
        || report.get("execution_ref").and_then(Value::as_str) != Some(execution)
        || report.get("external_task_ref").and_then(Value::as_str) != Some(&task.external_task_ref)
        || report.get("task_port_ref").and_then(Value::as_str) != Some(STRUCTURE_TASK_PORT)
        || report.get("schema_version").and_then(Value::as_str) != Some("terminal-report.v1")
    {
        return Err(TASK_PROTOCOL_INVALID);
    }
    report_domain_state(report)?;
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

fn ack_report(
    store: &PostgresResourceIdentityStore,
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    task: &ResourceStructureTaskRecord,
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
    let response = task_call(workbench, &task.owner_id, &task.workspace_id, request)?;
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

/// Delivery continues independently after a parent finishes or is cancelled.
/// A response-lost submit may be replayed under its original idempotency key;
/// there is no new prompt, Task identity, or resource write here.
pub(crate) fn drain_structure_task_reports(
    store: &PostgresResourceIdentityStore,
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    owner: &str,
) -> Result<(), &'static str> {
    let tasks = store
        .pending_resource_structure_reports(owner)
        .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
    let now = ipc::unix_time_ms().map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?;
    for task in tasks {
        let _ = drain_structure_task_record(store, workbench, task, now);
    }
    Ok(())
}

fn drain_structure_task_record(
    store: &PostgresResourceIdentityStore,
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    mut task: ResourceStructureTaskRecord,
    now: u64,
) -> Result<(), &'static str> {
    let published = store
        .resource_structure_task_published(&task.owner_id, &task.external_task_ref)
        .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
    if task.execution_ref.is_none() {
        if !task.submit_started {
            return Ok(());
        }
        let Some(execution) = submit_structure_task_execution(store, workbench, &task, now)? else {
            return Ok(());
        };
        task.execution_ref = Some(execution);
    }
    if !published && task.terminal_report.is_none() {
        let _ = task_call(
            workbench,
            &task.owner_id,
            &task.workspace_id,
            json!({"schema_version":"2.0","operation":"llm.task.cancel",
            "caller_idempotency_key":format!("structure-cancel-{}",task.external_task_ref),"execution_ref":task.execution_ref,
            "reason":"The resource domain task is no longer active."}),
        );
    }
    let Some(report) = pull_report(store, workbench, &task, now)? else {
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
    let _ = ack_report(store, workbench, &task, &report, disposition, now);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
}
