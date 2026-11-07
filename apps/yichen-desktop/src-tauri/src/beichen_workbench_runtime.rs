//! Runtime attachment for the shared V2 terminal inbox.
use super::*;
use crate::beichen_workbench_delivery::{
    DeliveryBinding, DeliveryReportInput, DeliveryReportStage, DeliveryStore, deliver_report_probed,
};
use crate::beichen_workbench_delivery_diagnostics::DeliveryDiagnosticStage;

impl DesktopBeichenState {
    pub(crate) fn arm_workbench_delivery_timeline(
        &self,
        person_id: &str,
        execution_ref: Option<&str>,
        window_ms: u32,
    ) {
        self.workbench_delivery_diagnostics
            .arm_timeline(person_id, execution_ref, window_ms);
    }

    pub(crate) fn workbench_delivery_path(&self) -> PathBuf {
        self.workbench_delivery_store_path
            .with_file_name("workbench_deliveries.sqlite3")
    }

    pub(crate) fn maintain_workbench_terminal_inbox(&self, app:&tauri::AppHandle) -> Result<(), &'static str> {
        self.workbench_delivery_diagnostics
            .supervisor_event("supervisor.tick");
        let mut next_check = match self.workbench_inbox_next_check.try_lock() {
            Ok(value) => value,
            Err(TryLockError::WouldBlock) => {
                self.workbench_delivery_diagnostics
                    .supervisor_event("supervisor.lock_busy");
                return Ok(());
            }
            Err(_) => return Err("beichen.state_unavailable"),
        };
        if Instant::now() < *next_check {
            self.workbench_delivery_diagnostics
                .supervisor_event("supervisor.gate_skip");
            return Ok(());
        }
        *next_check = Instant::now() + Duration::from_secs(10);
        let person = self
            .inner
            .lock()
            .map_err(|_| "beichen.state_unavailable")?
            .desired_owner
            .as_ref()
            .map(|owner| owner.person_id.clone());
        let Some(person) = person else {
            self.workbench_delivery_diagnostics
                .supervisor_event("supervisor.owner_absent");
            return Ok(());
        };
        self.workbench_delivery_diagnostics
            .begin_owner_sweep(&person);
        let service = match self.workbench_tools.lock() {
            Ok(service) => service.clone(),
            Err(_) => {
                self.workbench_delivery_diagnostics.owner_failed(
                    &person,
                    DeliveryDiagnosticStage::Scope,
                    "beichen.state_unavailable",
                );
                return Err("beichen.state_unavailable");
            }
        };
        let Some(service) = service else {
            self.workbench_delivery_diagnostics.owner_failed(
                &person,
                DeliveryDiagnosticStage::Scope,
                "beichen.workbench.inbox_unavailable",
            );
            return Ok(());
        };
        let mut first_error = None;
        macro_rules! scope_try {
            ($expression:expr) => {
                match $expression {
                    Ok(value) => value,
                    Err(code) => {
                        if first_error.is_none() {
                            self.workbench_delivery_diagnostics.owner_failed(
                                &person,
                                DeliveryDiagnosticStage::Scope,
                                code,
                            );
                        }
                        return Err(code);
                    }
                }
            };
        }
        let mut store = scope_try!(DeliveryStore::open(&self.workbench_delivery_path()));
        let trace = match ipc::fresh_trace() {
            Ok(trace) => trace,
            Err(_) => {
                self.workbench_delivery_diagnostics.owner_failed(
                    &person,
                    DeliveryDiagnosticStage::Scope,
                    "beichen.clock_unavailable",
                );
                return Err("beichen.clock_unavailable");
            }
        };
        let scopes = scope_try!(store.scopes(&person));
        self.workbench_delivery_diagnostics
            .owner_stage_succeeded(&person, DeliveryDiagnosticStage::Scope);
        let runtime_instance_ref = match service.task_runtime_instance_ref(&person, &trace) {
            Ok(instance) => Some(instance),
            Err(error) => {
                self.workbench_delivery_diagnostics.owner_failed(
                    &person,
                    DeliveryDiagnosticStage::Scope,
                    &error.code,
                );
                first_error = Some("beichen.workbench.runtime_instance_unavailable");
                None
            }
        };
        for workspace in scopes {
            if let Some(instance) = runtime_instance_ref.as_deref() {
                scope_try!(store.retire_stale_acknowledgements(&person, &workspace, instance,));
            }
            for (binding, prepared) in scope_try!(store.due_submissions(&person, &workspace)) {
                // Retry a lost response only within its original worker instance.
                scope_try!(store.defer_submission(&binding));
                match service.submit_prepared_task(
                    &person,
                    &workspace,
                    &trace,
                    &prepared,
                    Instant::now() + Duration::from_secs(10),
                ) {
                    Ok(result) => {
                        if let Err(code) = store.record_admission(
                            &person,
                            &workspace,
                            &binding.local_task_id,
                            prepared.runtime_instance_ref.as_deref(),
                            &result,
                        ) {
                            if first_error.is_none() {
                                self.workbench_delivery_diagnostics.owner_failed(
                                    &person,
                                    DeliveryDiagnosticStage::Scope,
                                    code,
                                );
                                first_error = Some(code);
                            }
                        }
                    }
                    Err(error)
                        if error.retryability == yichen_contracts::Retryability::Automatic =>
                    {
                        if first_error.is_none() {
                            self.workbench_delivery_diagnostics.owner_failed(
                                &person,
                                DeliveryDiagnosticStage::Scope,
                                &error.code,
                            );
                            first_error = Some("beichen.workbench.submission_unavailable");
                        }
                    }
                    Err(error) => scope_try!(store.reject_submission(&binding, &error.code)),
                }
            }
            if let Some(instance) = runtime_instance_ref.as_deref() {
                let deadline = Instant::now() + Duration::from_secs(10);
                for (binding, execution_ref, interrupted_instance_ref) in
                    scope_try!(store.stale_execution_bindings(&person, &workspace, instance))
                {
                    if Instant::now() >= deadline {
                        break;
                    }
                    // Completed results still follow the existing delivery/ACK path.
                    // Only the worker's explicit interruption ends an admitted task.
                    match service.beichen_task_request(
                        &person,
                        &workspace,
                        "llm.task.get",
                        &trace,
                        json!({"schema_version":"2.0","operation":"llm.task.get",
                            "execution_ref":execution_ref}),
                        deadline,
                    ) {
                        Ok(value)
                            if value.get("disposition").and_then(Value::as_str)
                                == Some("not_found")
                                && matches!(
                                    value.pointer("/error/code").and_then(Value::as_str),
                                    Some("task_interrupted_by_restart" | "task_not_found")
                                ) =>
                        {
                            scope_try!(store.reject_interrupted_execution(
                                &binding,
                                &execution_ref,
                                interrupted_instance_ref.as_deref(),
                            ));
                        }
                        Ok(_) => {}
                        Err(error) => {
                            self.workbench_delivery_diagnostics.owner_failed(
                                &person,
                                DeliveryDiagnosticStage::Scope,
                                &error.code,
                            );
                            first_error
                                .get_or_insert("beichen.workbench.interruption_check_unavailable");
                            break;
                        }
                    }
                }
            }
            for (binding, payload) in
                scope_try!(store.pending_submission_rejections(&person, &workspace))
            {
                let result = self
                    .submit_workbench_feedback(
                        app,
                        &binding,
                        "beichen.workbench.submission_rejected",
                        payload,
                    )
                    .and_then(|()| {
                        service.release_beichen_submission_inputs(
                            &person,
                            &workspace,
                            &binding.local_task_id,
                        )
                    })
                    .and_then(|()| store.mark_submission_rejection_delivered(&binding));
                if let Err(code) = result {
                    if first_error.is_none() {
                        self.workbench_delivery_diagnostics.owner_failed(
                            &person,
                            DeliveryDiagnosticStage::Scope,
                            code,
                        );
                        first_error = Some(code);
                    }
                }
            }
            // The server may have committed an ACK whose response was lost. Such
            // reports disappear from pull, so replay the locally durable ACK too.
            let mut reports = match store.pending_acknowledgements_observed(
                &person,
                &workspace,
                &mut |step, outcome, code| {
                    self.workbench_delivery_diagnostics.timeline_event(
                        &person,
                        None,
                        step.timeline_stage(),
                        outcome,
                        code,
                    );
                },
            ) {
                Ok(reports) => reports,
                Err(code) => {
                    if first_error.is_none() {
                        self.workbench_delivery_diagnostics.owner_failed(
                            &person,
                            DeliveryDiagnosticStage::Pull,
                            code,
                        );
                    }
                    return Err(code);
                }
            };
            self.workbench_delivery_diagnostics.timeline_event(
                &person,
                None,
                "delivery.pull",
                "begin",
                None,
            );
            let pulled = service.beichen_task_request(
                &person, &workspace, "llm.task.terminal-report.pull", &trace,
                json!({"schema_version":"2.0","operation":"llm.task.terminal-report.pull","limit":50}),
                Instant::now() + Duration::from_secs(10),
            );
            match &pulled {
                Ok(value) => match value.get("reports").and_then(Value::as_array) {
                    Some(fresh) => {
                        if fresh.is_empty() {
                            self.workbench_delivery_diagnostics.timeline_event(
                                &person,
                                None,
                                "delivery.pull_empty",
                                "observed",
                                None,
                            );
                        }
                        for report in fresh {
                            if !reports
                                .iter()
                                .any(|old| old.get("report_ref") == report.get("report_ref"))
                            {
                                reports.push(report.clone());
                            }
                        }
                    }
                    None => {
                        if first_error.is_none() {
                            self.workbench_delivery_diagnostics.owner_failed(
                                &person,
                                DeliveryDiagnosticStage::Pull,
                                "beichen.workbench.inbox_contract_invalid",
                            );
                            first_error = Some("beichen.workbench.inbox_contract_invalid");
                        }
                    }
                },
                Err(error) => {
                    if first_error.is_none() {
                        self.workbench_delivery_diagnostics.owner_failed(
                            &person,
                            DeliveryDiagnosticStage::Pull,
                            &error.code,
                        );
                        first_error = Some("beichen.workbench.inbox_unavailable");
                    }
                }
            }
            if pulled
                .as_ref()
                .ok()
                .and_then(|value| value.get("reports"))
                .and_then(Value::as_array)
                .is_some()
            {
                self.workbench_delivery_diagnostics
                    .owner_stage_succeeded(&person, DeliveryDiagnosticStage::Pull);
            }
            for report in &reports {
                let execution_ref = report
                    .get("execution_ref")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let task_diagnostic = self
                    .workbench_delivery_diagnostics
                    .begin_task(&person, execution_ref);
                let diagnostic_stage = std::cell::Cell::new(DeliveryDiagnosticStage::Observe);
                let detailed_error = std::cell::RefCell::new(None::<String>);
                let result = deliver_report_probed(
                    &mut store,
                    DeliveryReportInput {
                        person: &person,
                        workspace: &workspace,
                        report,
                    },
                    |target| {
                        let result = service.read_beichen_target(&person, &workspace, target);
                        if let Err(code) = &result {
                            *detailed_error.borrow_mut() = Some((*code).to_owned());
                        }
                        result
                    },
                    |binding, payload| {
                        self.workbench_delivery_diagnostics.timeline_event(
                            &person,
                            Some(execution_ref),
                            "delivery.publish",
                            "begin",
                            None,
                        );
                        let result = self.submit_workbench_feedback(
                            app,
                            binding,
                            "beichen.workbench.terminal",
                            payload,
                        );
                        if let Err(code) = &result {
                            *detailed_error.borrow_mut() = Some((*code).to_owned());
                        }
                        result
                    },
                    |payload| {
                        self.workbench_delivery_diagnostics.timeline_event(
                            &person,
                            Some(execution_ref),
                            "delivery.ack",
                            "begin",
                            None,
                        );
                        let result = match service.beichen_task_request(
                            &person,
                            &workspace,
                            "llm.task.terminal-report.ack",
                            &trace,
                            payload.clone(),
                            Instant::now() + Duration::from_secs(10),
                        ) {
                            Ok(result) => result,
                            Err(error) => {
                                *detailed_error.borrow_mut() = Some(error.code);
                                return Err("beichen.workbench.ack_unavailable");
                            }
                        };
                        if result.get("acknowledged").and_then(Value::as_bool) != Some(true)
                            || result.get("report_ref") != payload.get("report_ref")
                        {
                            *detailed_error.borrow_mut() =
                                Some("beichen.workbench.ack_unconfirmed".to_owned());
                            return Err("beichen.workbench.ack_unconfirmed");
                        }
                        Ok(())
                    },
                    |stage, outcome| {
                        let stage = match stage {
                            DeliveryReportStage::Observe => DeliveryDiagnosticStage::Observe,
                            DeliveryReportStage::Publish => DeliveryDiagnosticStage::Publish,
                            DeliveryReportStage::Ack => DeliveryDiagnosticStage::Ack,
                        };
                        diagnostic_stage.set(stage);
                        if outcome.is_ok() {
                            if task_diagnostic {
                                self.workbench_delivery_diagnostics.task_stage_succeeded(
                                    &person,
                                    execution_ref,
                                    stage,
                                );
                            }
                            self.workbench_delivery_diagnostics
                                .owner_stage_succeeded(&person, stage);
                        }
                    },
                    &mut |step, outcome, code| {
                        self.workbench_delivery_diagnostics.timeline_event(
                            &person,
                            Some(execution_ref),
                            step.timeline_stage(),
                            outcome,
                            code,
                        );
                    },
                );
                let interrupted_ack = result.is_err()
                    && diagnostic_stage.get() == DeliveryDiagnosticStage::Ack
                    && detailed_error.borrow().as_deref()
                        == Some("llm.workbench.task_interrupted_by_restart");
                if interrupted_ack {
                    let retirement = (|| {
                        let report_ref = report
                            .get("report_ref")
                            .and_then(Value::as_str)
                            .ok_or("beichen.workbench.inbox_contract_invalid")?;
                        let binding = store.binding_for_report(&person, &workspace, report_ref)?;
                        let expected_runtime_instance_ref = store
                            .get_prepared_submission(&person, &workspace, &binding.local_task_id)?
                            .and_then(|prepared| prepared.runtime_instance_ref);
                        store.retire_ack_transport(
                            &binding,
                            report_ref,
                            expected_runtime_instance_ref.as_deref(),
                        )
                    })();
                    if let Err(code) = retirement {
                        if task_diagnostic {
                            self.workbench_delivery_diagnostics.task_failed(
                                &person,
                                execution_ref,
                                DeliveryDiagnosticStage::Ack,
                                code,
                            );
                        }
                        if first_error.is_none() {
                            self.workbench_delivery_diagnostics.owner_failed(
                                &person,
                                DeliveryDiagnosticStage::Ack,
                                code,
                            );
                            first_error = Some(code);
                        }
                    } else if task_diagnostic {
                        self.workbench_delivery_diagnostics.task_failed(
                            &person,
                            execution_ref,
                            DeliveryDiagnosticStage::Ack,
                            "llm.workbench.task_interrupted_by_restart",
                        );
                    }
                    continue;
                }
                match result {
                    Ok(()) => {
                        if task_diagnostic {
                            self.workbench_delivery_diagnostics
                                .task_succeeded(&person, execution_ref);
                        }
                    }
                    Err(code) => {
                        let detailed = detailed_error.borrow();
                        let diagnostic_code = detailed.as_deref().unwrap_or(code);
                        if task_diagnostic {
                            self.workbench_delivery_diagnostics.task_failed(
                                &person,
                                execution_ref,
                                diagnostic_stage.get(),
                                diagnostic_code,
                            );
                        }
                        if first_error.is_none() {
                            self.workbench_delivery_diagnostics.owner_failed(
                                &person,
                                diagnostic_stage.get(),
                                diagnostic_code,
                            );
                            first_error = Some(code);
                        }
                    }
                }
            }
        }
        match first_error {
            Some(code) => Err(code),
            None => {
                self.workbench_delivery_diagnostics.owner_succeeded(&person);
                Ok(())
            }
        }
    }

    pub(crate) fn workbench_delivery_diagnostics(
        &self,
        person_id: &str,
        execution_ref: &str,
    ) -> Result<Value, &'static str> {
        let current_owner = self
            .inner
            .lock()
            .map_err(|_| "beichen.state_unavailable")?
            .desired_owner
            .as_ref()
            .map(|owner| owner.person_id.clone());
        if current_owner.as_deref() != Some(person_id) {
            return Err("beichen.identity_changed");
        }
        self.workbench_delivery_diagnostics
            .projection(person_id, execution_ref)
    }

    pub(crate) fn workbench_thread_release_diagnostics(
        &self,
        trace: &TraceContext,
        person_id: &str,
        workspace_id: &str,
        execution_ref: &str,
        cancellation: &AtomicBool,
    ) -> Result<Value, &'static str> {
        let _profile = match self.profile_transition.try_read() {
            Ok(profile) => profile,
            Err(_) => {
                return Ok(workbench_thread_release_unavailable(
                    "beichen.workbench_thread_diagnostics_unavailable",
                    "desktop_sidecar_gateway",
                ));
            }
        };
        let owner = match self.inner.try_lock() {
            Ok(inner) => inner.desired_owner.clone(),
            Err(_) => {
                return Ok(workbench_thread_release_unavailable(
                    "beichen.workbench_thread_diagnostics_unavailable",
                    "desktop_sidecar_gateway",
                ));
            }
        }
        .ok_or("beichen.identity_not_bound")?;
        if owner.person_id != person_id {
            return Err("beichen.identity_changed");
        }
        let store = match DeliveryStore::open_read_only(&self.workbench_delivery_path()) {
            Ok(store) => store,
            Err("beichen.workbench.binding_not_found") => {
                return Ok(workbench_thread_release_not_found());
            }
            Err(_) => {
                return Ok(workbench_thread_release_unavailable(
                    "beichen.workbench_thread_diagnostics_unavailable",
                    "desktop_delivery_binding",
                ));
            }
        };
        let binding = match store.binding_for_execution(person_id, workspace_id, execution_ref) {
            Ok(binding) => binding,
            Err("beichen.workbench.binding_not_found") => {
                return Ok(workbench_thread_release_not_found());
            }
            Err(_) => {
                return Ok(workbench_thread_release_unavailable(
                    "beichen.workbench_thread_diagnostics_unavailable",
                    "desktop_delivery_binding",
                ));
            }
        };
        let response = self.exchange_xingshi_formal_read_diagnostics::<_, Value>(
            "beichen.workbench.thread_release.diagnostics",
            trace,
            &json!({
                "schema_version": 1,
                "local_task_id": binding.local_task_id,
                "owner_run_id": binding.request.owner_run_id,
                "logical_work_thread_ref": binding.request.logical_work_thread_ref,
            }),
            cancellation,
        );
        match response {
            Ok(response) => Ok(response),
            Err(error) if error.stable_code() == "beichen.request_owner_mismatch" => {
                Err("beichen.identity_changed")
            }
            Err(_) => Ok(workbench_thread_release_unavailable(
                "beichen.workbench_thread_diagnostics_unavailable",
                "desktop_sidecar_gateway",
            )),
        }
    }

    fn submit_workbench_feedback(
        &self,
        app:&tauri::AppHandle,
        binding: &DeliveryBinding,
        operation: &str,
        mut payload: Value,
    ) -> Result<(), &'static str> {
        let person_id = binding.person_id.as_str();
        if let Some(reference)=crate::framework_connector::pdi::prepare_workbench_feedback(app,self,person_id,
            &binding.local_task_id,&binding.request.owner_run_id,&binding.trusted_context)? {
            payload.as_object_mut().ok_or("beichen.workbench.inbox_contract_invalid")?
                .insert("native_feedback_ref".into(),json!(reference));
        }
        let request_id = format!(
            "workbench-terminal-{}",
            self.llm_request_sequence.fetch_add(1, Ordering::Relaxed)
        );
        let cancellation = self.begin_conversation(&request_id, person_id, false)?;
        let result = (|| {
            let deadline = Instant::now() + Duration::from_secs(10);
            let lease = self.operation_lease(&request_id, &cancellation)?;
            self.conversation_admission.wait_for_turn_until(
                &request_id,
                cancellation.as_ref(),
                deadline,
            )?;
            self.operation_owner_is_current(&lease)?;
            let mut manager =
                lock_beichen_manager_until(&lease.manager, deadline, "beichen.request_timed_out")?;
            if manager.readiness() != BeichenReadiness::RuntimeReady {
                return Err("beichen.not_ready");
            }
            let visibility =
                self.personal_tool_visibility(person_id, Some(&binding.workspace_id))?;
            let context = &binding.trusted_context;
            let read = |key: &str| {
                context
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or("beichen.workbench.context_unavailable")
            };
            let trusted = TrustedCognitionContext::new(
                read("source_adapter")?,
                read("source_instance_id")?,
                read("actor_external_id")?,
                read("session_id")?,
            );
            let trace = ipc::fresh_trace().map_err(|_| "beichen.clock_unavailable")?;
            let authority_expires_at = Instant::now() + WORKBENCH_TERMINAL_HOST_AUTHORITY_TTL;
            let desktop_publish_consumed = Arc::new(AtomicBool::new(false));
            let handler: WorkbenchTerminalHostRequestHandler = {
                let tool_gateway = Arc::clone(&self.tool_gateway);
                let cognition_reader = Arc::clone(&self.xingshi_cognition_reader);
                let cognition_chain_diagnostics = Arc::clone(&self.cognition_chain_diagnostics);
                let formal_gateway = Arc::clone(&self.xingshi_formal_gateway);
                let desktop_outbound_sink = Arc::clone(&self.desktop_outbound_sink);
                let registry_prompt = Arc::clone(&self.capability_registry_prompt);
                let trace_id = trace.trace_id.clone();
                let delivery_path = self.workbench_delivery_store_path.clone();
                Arc::new(move |request| {
                    if Instant::now() >= authority_expires_at {
                        return Err("beichen.workbench.authority_expired".to_owned());
                    }
                    // A terminal event is not a new desktop send authorization.
                    dispatch_host_gateway(
                        tool_gateway.as_ref(),
                        cognition_reader.as_ref(),
                        cognition_chain_diagnostics.as_ref(),
                        formal_gateway.as_ref(),
                        desktop_outbound_sink.as_ref(),
                        &visibility,
                        Some(&trusted),
                        None,
                        &|| registry_prompt.lock().ok().and_then(|value| value.clone()),
                        &trace_id,
                        &delivery_path,
                        request,
                    )
                    .map_err(str::to_owned)
                })
            };
            manager
                .register_background_host_request_handler(request_id.clone(), {
                    let handler = Arc::clone(&handler);
                    move |request| handler(request)
                })
                .map_err(|error| map_error(&error))?;
            // The worker may admit the feedback before a later local save or
            // transport failure. Its scoped host context must survive that
            // uncertain response; the existing TTL reaper owns cleanup.
            match self.workbench_terminal_host_authorities.lock() {
                Ok(mut authorities) => {
                    authorities.insert(
                        request_id.clone(),
                        WorkbenchTerminalHostAuthority {
                            expires_at: authority_expires_at,
                            desktop_publish_consumed,
                        },
                    );
                }
                Err(_) => {
                    manager.unregister_background_host_request_handler(&request_id);
                    return Err("beichen.state_unavailable");
                }
            }
            let immediate = Arc::clone(&handler);
            let response = manager.execute_request_with_host_gateway_timeout(
                request_id.clone(),
                operation.to_owned(),
                trace,
                payload.clone(),
                deadline.saturating_duration_since(Instant::now()),
                cancellation.as_ref(),
                (|_| {}, move |request| immediate(request)),
            );
            let response = response.map_err(|error| workbench_feedback_error_code(&error))?;
            if response.get("accepted").and_then(Value::as_bool) != Some(true)
                || response.get("local_task_id") != payload.get("local_task_id")
                || response.get("report_ref") != payload.get("report_ref")
            {
                return Err("beichen.workbench.feedback_unconfirmed");
            }
            drop(manager);
            self.operation_owner_is_current(&lease)?;
            self.workbench_delivery_diagnostics.record_post_ack_release(
                person_id,
                payload.get("execution_ref").and_then(Value::as_str),
                &binding.local_task_id,
                &response["post_ack_release"],
            );
            Ok(())
        })();
        self.finish_operation(&request_id);
        result
    }
}

fn workbench_thread_release_not_found() -> Value {
    json!({
        "schema_version": 1,
        "status": "not_found",
        "thread_status": null,
        "release_requested": null,
        "error_code": "beichen.workbench.binding_not_found",
        "observed_at_unix_ms": Utc::now().timestamp_millis().max(0) as u64,
        "source": "desktop_delivery_binding",
    })
}

fn workbench_thread_release_unavailable(error_code: &'static str, source: &'static str) -> Value {
    json!({
        "schema_version": 1,
        "status": "unavailable",
        "thread_status": null,
        "release_requested": null,
        "error_code": error_code,
        "observed_at_unix_ms": Utc::now().timestamp_millis().max(0) as u64,
        "source": source,
    })
}

fn workbench_feedback_error_code(
    error: &yichen_beichen_sidecar::BeichenSidecarError,
) -> &'static str {
    match error.failure_code() {
        Some("beichen.runtime_not_started") => "beichen.runtime_not_started",
        Some("beichen.runtime_degraded_ingress_denied") => {
            "beichen.runtime_degraded_ingress_denied"
        }
        Some("beichen.input_queue_full") => "beichen.input_queue_full",
        Some("beichen.workbench_feedback_thread_not_found") => {
            "beichen.workbench_feedback_thread_not_found"
        }
        Some("beichen.workbench_feedback_thread_conflict") => {
            "beichen.workbench_feedback_thread_conflict"
        }
        Some("beichen.agent_task_service_unavailable") => "beichen.agent_task_service_unavailable",
        Some("beichen.agent_task_not_found") => "beichen.agent_task_not_found",
        Some("beichen.agent_task_conflict") => "beichen.agent_task_conflict",
        Some("beichen.logical_work_threads_unavailable") => {
            "beichen.logical_work_threads_unavailable"
        }
        Some("beichen.workbench_terminal_invalid") => "beichen.workbench_terminal_invalid",
        Some("beichen.workbench_terminal_submit_failed") => {
            "beichen.workbench_terminal_submit_failed"
        }
        Some("beichen.tool_gateway_busy") => "beichen.tool_gateway_busy",
        Some("sidecar.handler_failed") => "sidecar.handler_failed",
        _ => map_error(error),
    }
}
