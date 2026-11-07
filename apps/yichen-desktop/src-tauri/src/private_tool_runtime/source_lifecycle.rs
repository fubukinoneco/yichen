//! Source-code pins follow the original accepted Task and caller delivery,
//! never a view close or a private-tool execution-retirement acknowledgement.
use super::*;

/// Native evidence for returning only a never-submitted preparation's code
/// reservation. It is not a Task result, business receipt or renderer grant.
pub(crate) struct NativePrivateToolUnusedReturnProof {
    owner: CapturedOwner,
    caller: NativeCallerScope,
    session: NativeWorkbenchSession,
    loan_id: String,
    declaration_sha256: String,
}

impl NativePrivateToolUnusedReturnProof {
    pub(crate) fn matches(
        &self,
        person_id: &str,
        workspace_id: &str,
        component_id: &str,
        instance_id: &str,
        runtime_instance_ref: &str,
        original_loan_id: &str,
    ) -> bool {
        self.session.require_current().is_ok()
            && self.session.runtime_instance_ref() == runtime_instance_ref
            && self.loan_id == original_loan_id
            && self.owner.person_id == person_id
            && self.owner.workspace_id == workspace_id
            && self
                .caller
                .component_route()
                .is_ok_and(|(person, component, instance)| {
                    person == person_id && component == component_id && instance == instance_id
                })
    }

    pub(crate) fn return_record(&self) -> Value {
        json!({"schema_version":"1.0","kind":"unadopted_tool_borrow_returned",
            "loan_id":self.loan_id,"caller":self.caller,
            "runtime_instance_ref":self.session.runtime_instance_ref(),
            "declaration_sha256":self.declaration_sha256})
    }
}

impl DesktopPrivateToolState {
    pub(super) fn return_unused_source_pins(&self, loan: &RuntimeLoan) -> Result<(), &'static str> {
        let (task, handoff) = {
            let holdings = loan.resources.lock().map_err(|_| UNAVAILABLE)?;
            (
                holdings.task_source.clone(),
                holdings.handoff_source.clone(),
            )
        };
        if task.is_none() {
            return if handoff.is_none() {
                Ok(())
            } else {
                Err(SCOPE_MISMATCH)
            };
        }
        let proof = self.unused_source_return_proof(loan)?;
        if let Some(handoff) = handoff {
            handoff.return_unused_preparation(&proof)?;
        }
        if let Some(task) = task {
            task.return_unused_preparation(&proof)?;
        }
        // A database uncertainty leaves the original typed references above
        // intact. Only this same native unused operation may check them again.
        *loan.resources.lock().map_err(|_| UNAVAILABLE)? = RuntimeResourceHoldings::default();
        Ok(())
    }

    fn unused_source_return_proof(
        &self,
        loan: &RuntimeLoan,
    ) -> Result<NativePrivateToolUnusedReturnProof, &'static str> {
        let request = loan.original_request_id.lock().map_err(|_| UNAVAILABLE)?;
        let status = self.broker.status(&loan.caller, loan.handle.loan_id())?;
        if request.is_some()
            || loan.dispatch_state.load(Ordering::Acquire) != 0
            || status.phase != crate::private_tool_host::PrivateToolLoanPhase::Released
            || status.root.is_some()
            || !status.attempts.is_empty()
            || self.broker.has_active_resource_operations(&loan.handle)?
        {
            return Err("llm.workbench.private_tool.unused_return_unconfirmed");
        }
        let lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
        if lifecycle.active_resource_leases != 0
            || !lifecycle.fully_released
            || lifecycle.report.is_some()
            || lifecycle.consumption.is_some()
            || lifecycle.acknowledgement_response.is_some()
        {
            return Err("llm.workbench.private_tool.unused_return_unconfirmed");
        }
        let session = loan
            .session
            .as_ref()
            .ok_or("llm.workbench.private_tool.session_not_captured")?;
        session.require_current()?;
        Ok(NativePrivateToolUnusedReturnProof {
            owner: loan.owner.clone(),
            caller: loan.caller.clone(),
            session: session.clone(),
            loan_id: loan.handle.loan_id().to_owned(),
            declaration_sha256: loan.declaration.declaration_sha256.clone(),
        })
    }

    pub(super) fn finalize_source_pins(
        &self,
        loan: &RuntimeLoan,
        settlement: &Value,
    ) -> Result<(), &'static str> {
        if let Some(session) = &loan.session {
            session.require_current()?;
        }
        let (task, handoff) = {
            let holdings = loan.resources.lock().map_err(|_| UNAVAILABLE)?;
            (
                holdings.task_source.clone(),
                holdings.handoff_source.clone(),
            )
        };
        if let Some(handoff) = handoff {
            handoff.finalize(settlement)?;
        }
        if let Some(task) = task {
            task.finalize(settlement)?;
        }
        Ok(())
    }

    /// The existing authorized component call supplies this observation. Its
    /// failure must not change that public operation's response or run queries.
    pub(crate) fn observe_component_task_result(
        &self,
        scope: &AuthenticatedInterconnectScope,
        component_id: &str,
        instance_id: &str,
        request: &Value,
        response: &Value,
    ) {
        let owner = CapturedOwner::from(scope);
        let loans: Vec<_> = self
            .loans
            .lock()
            .map(|loans| {
                loans
                    .values()
                    .filter(|loan| {
                        loan.owner == owner
                            && loan.caller.component_route().is_ok_and(
                                |(_, component, instance)| {
                                    component == component_id && instance == instance_id
                                },
                            )
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for loan in loans {
            let _ = self.observe_unowned_task_result(&loan, request, response);
        }
    }

    fn observe_unowned_task_result(
        &self,
        loan: &Arc<RuntimeLoan>,
        request: &Value,
        response: &Value,
    ) -> Result<(), &'static str> {
        if let Some(session) = &loan.session {
            session.require_current()?;
        }
        if loan
            .resources
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .owner_handoff
            .is_some()
        {
            return Ok(());
        }
        match request.get("operation").and_then(Value::as_str) {
            Some("llm.task.terminal-report.pull") => {
                if response.get("schema_version").and_then(Value::as_str) != Some("2.0")
                    || response.get("operation").and_then(Value::as_str)
                        != Some("llm.task.terminal-report.pull.result")
                {
                    return Err(INVALID);
                }
                let execution = self.original_execution(loan)?;
                let reports: Vec<_> = response
                    .get("reports")
                    .and_then(Value::as_array)
                    .ok_or(INVALID)?
                    .iter()
                    .filter(|report| {
                        report.get("execution_ref").and_then(Value::as_str) == Some(&execution)
                    })
                    .cloned()
                    .collect();
                self.observe_reports(
                    loan,
                    &json!({"schema_version":"2.0",
                    "operation":"llm.task.terminal-report.pull.result","reports":reports}),
                )?;
            }
            Some("llm.task.terminal-report.ack") => {
                let mut lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
                let report = lifecycle.report.as_ref().ok_or(SCOPE_MISMATCH)?;
                if request.get("report_ref").and_then(Value::as_str) != Some(&report.report_ref)
                    || response.get("schema_version").and_then(Value::as_str) != Some("2.0")
                    || response.get("operation").and_then(Value::as_str)
                        != Some("llm.task.terminal-report.ack.result")
                    || ["caller_idempotency_key", "report_ref", "disposition"]
                        .iter()
                        .any(|field| request.get(field) != response.get(field))
                    || response.get("acknowledged").and_then(Value::as_bool) != Some(true)
                    || response
                        .get("acknowledged_at_unix_ms")
                        .and_then(Value::as_u64)
                        .is_none()
                    || response.get("error") != Some(&Value::Null)
                {
                    return Err(SCOPE_MISMATCH);
                }
                if lifecycle
                    .acknowledgement_request
                    .as_ref()
                    .is_some_and(|prior| prior != request)
                    || lifecycle
                        .acknowledgement_response
                        .as_ref()
                        .is_some_and(|prior| prior != response)
                {
                    return Err(SUBMISSION_CONFLICT);
                }
                lifecycle.acknowledgement_request = Some(request.clone());
                lifecycle.acknowledgement_response = Some(response.clone());
            }
            _ => return Ok(()),
        }
        self.release_acknowledged_source(loan)
    }

    pub(super) fn release_acknowledged_source(
        &self,
        loan: &Arc<RuntimeLoan>,
    ) -> Result<(), &'static str> {
        if let Some(session) = &loan.session {
            session.require_current()?;
        }
        if loan
            .resources
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .owner_handoff
            .is_some()
        {
            return Ok(());
        }
        if self
            .broker
            .status(&loan.caller, loan.handle.loan_id())?
            .phase
            != crate::private_tool_host::PrivateToolLoanPhase::Released
        {
            return Ok(());
        }
        let settlement = {
            let lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
            let (Some(report), Some(request), Some(response)) = (
                &lifecycle.report,
                &lifecycle.acknowledgement_request,
                &lifecycle.acknowledgement_response,
            ) else {
                return Ok(());
            };
            json!({"kind":"private-tool-original-task-report-acknowledged",
                "loan_id":loan.handle.loan_id(), "execution_ref":report.execution_ref,
                "report_ref":report.report_ref,"report_sha256":report.report_sha256,
                "final_record_sha256":report.final_record_sha256,
                "acknowledgement_request":request,"acknowledgement_response":response})
        };
        self.finalize_source_pins(loan, &settlement)?;
        let execution = loan
            .resources
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .execution
            .clone();
        if let Some(execution) = execution {
            execution.release()?;
        }
        *loan.resources.lock().map_err(|_| UNAVAILABLE)? = RuntimeResourceHoldings::default();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn u54_unused_code_return_requires_the_original_positive_native_return_and_scope() {
        let fixture = crate::component_user_data::loan::tests::NativeFixture::new();
        let mut process = crate::llm_workbench::NativeSessionFixture::start(&fixture.scope);
        let session = process.session();
        let state = DesktopPrivateToolState::new();
        let caller = AuthorizedPrivateToolCaller::component(
            &fixture.scope,
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
        )
        .unwrap()
        .with_workbench_session(&fixture.scope, session.clone())
        .unwrap();
        let releases = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let returned = Arc::clone(&releases);
        let registration = state
            .register_prepared(
                caller.clone(),
                "port:test/component",
                "u54-unused",
                super::super::tests::prepared(),
                move || {
                    returned.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                },
            )
            .unwrap();
        let loan = state.loan(&registration.loan_id).unwrap();
        assert!(
            state.unused_source_return_proof(&loan).is_err(),
            "Borrowed is not returned"
        );
        assert!(
            state
                .release_unused_from_window(
                    &CapturedOwner::from(&fixture.scope),
                    "foreign-window",
                    &registration.loan_id
                )
                .is_err()
        );
        assert_eq!(releases.load(Ordering::SeqCst), 0);
        state
            .release_unsubmitted(&caller, &registration.loan_id)
            .unwrap();
        let proof = state.unused_source_return_proof(&loan).unwrap();
        assert_eq!(releases.load(Ordering::SeqCst), 1);
        let expected = [
            fixture.scope.native.owner_person_id.as_str(),
            fixture.scope.native.personal_workspace_id.as_str(),
            fixture.instance.component_id.as_str(),
            fixture.instance.instance_id.as_str(),
            session.runtime_instance_ref(),
            registration.loan_id.as_str(),
        ];
        assert!(proof.matches(
            expected[0],
            expected[1],
            expected[2],
            expected[3],
            expected[4],
            expected[5]
        ));
        for index in 0..expected.len() {
            let mut wrong = expected;
            wrong[index] = "foreign-original-binding";
            assert!(!proof.matches(wrong[0], wrong[1], wrong[2], wrong[3], wrong[4], wrong[5]));
        }
        let record = proof.return_record();
        assert_eq!(record["kind"], "unadopted_tool_borrow_returned");
        for forbidden in [
            "business_finalization",
            "consumption_receipt",
            "task_status",
            "fully_released",
            "report_ref",
        ] {
            assert!(record.get(forbidden).is_none());
        }
        state
            .release_unsubmitted(&caller, &registration.loan_id)
            .unwrap();
        assert_eq!(
            state
                .unused_source_return_proof(&loan)
                .unwrap()
                .return_record(),
            record
        );
        assert_eq!(
            releases.load(Ordering::SeqCst),
            1,
            "original borrow is returned only once"
        );

        let failed = state
            .register_prepared(
                caller.clone(),
                "port:test/component",
                "u54-failed-cleanup",
                super::super::tests::prepared(),
                || Err("native cleanup did not confirm".to_owned()),
            )
            .unwrap();
        assert!(state.release_unsubmitted(&caller, &failed.loan_id).is_err());
        assert!(
            state
                .unused_source_return_proof(&state.loan(&failed.loan_id).unwrap())
                .is_err()
        );

        let submitting = state
            .register_prepared(
                caller.clone(),
                "port:test/component",
                "u54-submitting",
                super::super::tests::prepared(),
                || Ok(()),
            )
            .unwrap();
        let submission = state
            .begin_submission(
                &caller,
                &submitting.loan_id,
                "original-u54-submit",
                "port:test/component",
                "u54-submitting",
            )
            .unwrap();
        assert!(
            state
                .release_unsubmitted(&caller, &submitting.loan_id)
                .is_err()
        );
        assert!(
            state
                .unused_source_return_proof(&state.loan(&submitting.loan_id).unwrap())
                .is_err()
        );
        submission.mark_dispatch_started().unwrap();
        assert!(
            submission
                .host_call(
                    &submission.parent_request_id(),
                    HOST_OPERATION,
                    super::super::tests::attempt(
                        &submission,
                        crate::private_tool_host::PrivateToolOperation::Execute
                    ),
                    |_| Err("actual event delivery is uncertain".to_owned())
                )
                .is_err()
        );
        assert!(
            state
                .unused_source_return_proof(&state.loan(&submitting.loan_id).unwrap())
                .is_err(),
            "a sent/Unknown submission does not become an unused preparation"
        );
        process.restart();
        assert!(!proof.matches(
            expected[0],
            expected[1],
            expected[2],
            expected[3],
            expected[4],
            expected[5]
        ));
        assert!(matches!(
            state.unused_source_return_proof(&loan),
            Err("llm.workbench.task_interrupted_by_restart")
        ));
    }

    #[test]
    fn original_report_ack_is_separate_from_root_retirement_and_cannot_cross_caller_or_report() {
        let fixture = crate::component_user_data::loan::tests::NativeFixture::new();
        let scope = &fixture.scope;
        let state = DesktopPrivateToolState::new();
        let caller = AuthorizedPrivateToolCaller::component(
            scope,
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
        )
        .unwrap();
        let registration = state
            .register_prepared(
                caller.clone(),
                "port:test/component",
                "source-task",
                super::super::tests::prepared(),
                || Ok(()),
            )
            .unwrap();
        let submission = state
            .begin_submission(
                &caller,
                &registration.loan_id,
                "original-source-task",
                "port:test/component",
                "source-task",
            )
            .unwrap();
        submission
            .bind_original_task(
                &json!({"operation":"llm.task.submit","task_port_ref":"port:test/component",
            "caller_idempotency_key":"source-task","external_task_ref":null}),
            )
            .unwrap();
        submission
            .observe_original_submit_response(
                &json!({"schema_version":"2.0","operation":"llm.task.submit.result",
            "caller_idempotency_key":"source-task","admitted":true,"execution_ref":"task:root-a"}),
            )
            .unwrap();
        submission.host_call(&submission.parent_request_id(), HOST_OPERATION,
            json!({"kind":"release","loan_id":registration.loan_id,"reason":"retired",
                "root":{"root_execution_id":"root-a","public_execution_ref":"task:root-a","external_task_ref":null}}),
            |_| panic!("retirement never executes a handler")).unwrap();
        let loan = state.loan(&registration.loan_id).unwrap();
        assert!(
            loan.handoff
                .lifecycle
                .lock()
                .unwrap()
                .acknowledgement_response
                .is_none()
        );
        let pull = json!({"operation":"llm.task.terminal-report.pull"});
        let reports = json!({"schema_version":"2.0","operation":"llm.task.terminal-report.pull.result",
            "reports":[{"schema_version":"terminal-report.v1","execution_ref":"task:root-a",
                "task_port_ref":"port:test/component","external_task_ref":null,
                "report_ref":"terminal-report:source","report_sha256":"c".repeat(64),"final_record_sha256":"d".repeat(64)}]});
        state.observe_component_task_result(
            scope,
            &fixture.instance.component_id,
            "foreign-instance",
            &pull,
            &reports,
        );
        assert!(loan.handoff.lifecycle.lock().unwrap().report.is_none());
        state.observe_component_task_result(
            scope,
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
            &pull,
            &reports,
        );
        let ack = json!({"schema_version":"2.0","operation":"llm.task.terminal-report.ack",
            "caller_idempotency_key":"source-ack","report_ref":"terminal-report:source","disposition":"accepted","reason":null});
        let mut reply = json!({"schema_version":"2.0","operation":"llm.task.terminal-report.ack.result",
            "caller_idempotency_key":"source-ack","report_ref":"terminal-report:foreign","disposition":"accepted",
            "acknowledged":true,"acknowledged_at_unix_ms":7,"error":null});
        state.observe_component_task_result(
            scope,
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
            &ack,
            &reply,
        );
        assert!(
            loan.handoff
                .lifecycle
                .lock()
                .unwrap()
                .acknowledgement_response
                .is_none()
        );
        reply["report_ref"] = json!("terminal-report:source");
        state.observe_component_task_result(
            scope,
            &fixture.instance.component_id,
            &fixture.instance.instance_id,
            &ack,
            &reply,
        );
        assert_eq!(
            loan.handoff
                .lifecycle
                .lock()
                .unwrap()
                .acknowledgement_response
                .as_ref(),
            Some(&reply)
        );
        assert!(
            loan.handoff.lifecycle.lock().unwrap().consumption.is_none(),
            "a normal Task ACK does not invent an owner-store consumption receipt"
        );
    }
}
