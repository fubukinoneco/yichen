use super::*;
use crate::auth::{AuthenticatedInterconnectScope, DesktopIdentityState};
use crate::beichen_workbench_delivery::BeichenTaskSkillScope;
use crate::private_tool_host::PrivateToolBinding;
use crate::private_tool_runtime::task_draft::{NATIVE_TASK_DRAFT_OPERATION, NativeTaskDraftGrant};
use crate::private_tool_runtime::{
    AuthorizedPrivateToolCaller, DesktopPrivateToolState, PreparedPrivateToolPackages,
    PrivateToolLoanRegistration, REJECTED_BEFORE_ADOPTION, RuntimeResourceHoldings,
};
use crate::workbench_tools::{BEICHEN_TASK_INSTANCE_ID, BEICHEN_TASK_PORT_REF};
use serde_json::Value;

const SCOPE_MISMATCH: &str = "llm.workbench.private_tool.scope_mismatch";

/// Private to first-party native callers. It cannot be recovered from a model
/// call, a saved ordinary delegation, or renderer-supplied JSON.
pub(crate) struct NativeBeichenTaskDraft {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    session: NativeWorkbenchSession,
    caller: AuthorizedPrivateToolCaller,
    registration: PrivateToolLoanRegistration,
}

impl NativeBeichenTaskDraft {
    pub(crate) fn runtime_instance_ref(&self) -> &str {
        self.session.runtime_instance_ref()
    }

    pub(crate) fn release_unsubmitted(&self) -> Result<(), &'static str> {
        self.app
            .state::<DesktopIdentityState>()
            .check_interconnect_scope(&self.scope)?;
        self.session.require_current()?;
        self.app
            .state::<DesktopPrivateToolState>()
            .release_unsubmitted(&self.caller, &self.registration.loan_id)
    }
}

impl DesktopLlmWorkbenchRuntimeBridge {
    /// Prepare an exact local Beichen draft through the existing managed host.
    /// An ordinary delegated Task never calls this or borrows these handlers.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_native_beichen_task_draft(
        &self,
        scope: &AuthenticatedInterconnectScope,
        command_id: &str,
        caller_key: &str,
        declaration: Value,
        trace: &TraceContext,
        deadline: Instant,
        capture: impl FnOnce(&str, &[PrivateToolBinding]) -> Result<NativeTaskDraftGrant, &'static str>,
    ) -> Result<NativeBeichenTaskDraft, Box<ErrorEnvelope>> {
        let invalid = |code| port_error(trace, code, Retryability::Never);
        let app = self
            .browser_service_app
            .lock()
            .ok()
            .and_then(|app| app.clone())
            .ok_or_else(|| invalid("llm.workbench.runtime_unavailable"))?;
        let identity = app.state::<DesktopIdentityState>();
        identity.check_interconnect_scope(scope).map_err(invalid)?;
        let session = self.capture_native_session(scope, trace)?;
        let caller = AuthorizedPrivateToolCaller::beichen(scope)
            .and_then(|caller| caller.with_workbench_session(scope, session.clone()))
            .map_err(invalid)?;
        let native = &scope.native;
        let caller_scope = BeichenTaskCallerScope::new(
            &native.owner_person_id,
            &native.personal_workspace_id,
            BEICHEN_TASK_INSTANCE_ID,
        );
        let prepared = self.exchange_for_instance_until::<_, Value>(
            Some(caller_scope.person_id),
            "beichen.llm_workbench.private_tools.prepare",
            trace,
            &serde_json::json!({"caller_scope": caller_scope.wire(), "declaration": declaration}),
            &AtomicBool::new(false),
            deadline,
            Some(session.runtime_instance_ref()),
        )?;
        let prepared =
            PreparedPrivateToolPackages::from_sidecar_response(prepared).map_err(invalid)?;
        let bindings = prepared.bindings().to_vec();
        if bindings
            .iter()
            .any(|binding| binding.host_operation != NATIVE_TASK_DRAFT_OPERATION)
        {
            return Err(invalid(
                "llm.workbench.private_tool.task_draft_grant_required",
            ));
        }
        identity.check_interconnect_scope(scope).map_err(invalid)?;
        let tools = app.state::<DesktopPrivateToolState>();
        tools.retire_observed_sessions();
        let registration = tools
            .register_prepared_for_request_with_resources(
                caller.clone(),
                command_id,
                BEICHEN_TASK_PORT_REF,
                caller_key,
                declaration,
                prepared,
                |loan_id| {
                    let task_draft = capture(loan_id, &bindings)?;
                    identity.check_interconnect_scope(scope)?;
                    session.require_current()?;
                    Ok(RuntimeResourceHoldings {
                        task_draft: Some(task_draft),
                        ..RuntimeResourceHoldings::default()
                    })
                },
            )
            .map_err(invalid)?;
        Ok(NativeBeichenTaskDraft {
            app: app.clone(),
            scope: scope.clone(),
            session,
            caller,
            registration,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn submit_native_beichen_task_draft(
        &self,
        caller: BeichenTaskCallerScope<'_>,
        trace: &TraceContext,
        task: Value,
        deadline: Instant,
        expected_runtime: Option<&str>,
        sequence_skill_scope: Option<BeichenTaskSkillScope>,
        draft: &NativeBeichenTaskDraft,
    ) -> Result<Value, Box<ErrorEnvelope>> {
        let invalid = |code| port_error(trace, code, Retryability::Never);
        let owner = &draft.scope.native;
        if caller.person_id != owner.owner_person_id
            || caller.workspace_id != owner.personal_workspace_id
            || caller.instance_id != BEICHEN_TASK_INSTANCE_ID
            || expected_runtime != Some(draft.runtime_instance_ref())
            || task.get("operation").and_then(Value::as_str) != Some("llm.task.submit")
            || task.get("task_port_ref").and_then(Value::as_str) != Some(BEICHEN_TASK_PORT_REF)
        {
            return Err(invalid(SCOPE_MISMATCH));
        }
        let caller_key = task
            .get("caller_idempotency_key")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("llm.workbench.request_invalid"))?;
        let identity = draft.app.state::<DesktopIdentityState>();
        let tools = draft.app.state::<DesktopPrivateToolState>();
        let unavailable = || {
            port_error(
                trace,
                "llm.workbench.runtime_unavailable",
                Retryability::Automatic,
            )
        };
        let timed_out = || {
            port_error(
                trace,
                "llm.workbench.request_timed_out",
                Retryability::Automatic,
            )
        };
        let _priority = self.inner.business_intent();
        let mut inner = loop {
            let remaining = remaining_until(deadline).ok_or_else(timed_out)?;
            match self.inner.try_lock() {
                Ok(inner) => break inner,
                Err(TryLockError::WouldBlock) => {
                    thread::sleep(remaining.min(LLM_WORKBENCH_LOCK_POLL_INTERVAL))
                }
                Err(TryLockError::Poisoned(_)) => return Err(unavailable()),
            }
        };
        let active = inner.active.as_mut().ok_or_else(unavailable)?;
        if active.person_id != caller.person_id
            || active.manager.snapshot().phase != ProcessPhase::Running
        {
            return Err(unavailable());
        }
        identity
            .check_interconnect_scope(&draft.scope)
            .map_err(invalid)?;
        tools
            .require_native_draft_registration(
                &draft.caller,
                &draft.registration,
                &active.task_runtime_instance_ref(),
                caller_key,
                task.get("external_task_ref").and_then(Value::as_str),
            )
            .map_err(invalid)?;
        let browser = draft
            .app
            .state::<DesktopLlmWorkbenchState>()
            .browser_service_handler(caller.person_id, active.manager.worker_generation_witness())
            .map_err(invalid)?;
        let request_sequence = self.request_sequence.fetch_add(1, Ordering::Relaxed);
        let request_id = format!("llm-workbench-private-beichen-{request_sequence}");
        active.reap_retired_private_tool_routes();
        let submission = tools
            .begin_submission(
                &draft.caller,
                &draft.registration.loan_id,
                &request_id,
                BEICHEN_TASK_PORT_REF,
                caller_key,
            )
            .map_err(invalid)?;
        let registered = (|| {
            submission.bind_original_task(&task)?;
            let tool_loan = submission.tool_loan()?;
            let route = submission.parent_request_id();
            let handler: LlmWorkbenchBackgroundHostRequestHandler = {
                let app = draft.app.clone();
                let scope = draft.scope.clone();
                let submission = submission.clone();
                Arc::new(move |request| {
                    if request.payload["kind"].as_str() == Some("attempt") {
                        app.state::<DesktopIdentityState>()
                            .check_interconnect_scope(&scope)
                            .map_err(str::to_owned)?;
                    }
                    submission
                        .host_call(
                            &request.parent_request_id,
                            &request.operation,
                            request.payload.clone(),
                            |_| Err(SCOPE_MISMATCH.to_owned()),
                        )
                        .map_err(str::to_owned)
                })
            };
            active
                .manager
                .register_private_task_tool_host_request_handler(route.clone(), {
                    let handler = Arc::clone(&handler);
                    move |request| handler(request)
                })
                .map_err(|_| "llm.workbench.private_tool.unavailable")?;
            active
                .private_tool_routes
                .insert(route.clone(), submission.clone());
            let timeout = remaining_until(deadline).ok_or("llm.workbench.request_timed_out")?;
            identity.with_current_interconnect_scope(&draft.scope, |_| {
                submission.mark_dispatch_started()
            })?;
            Ok((tool_loan, route, handler, timeout))
        })();
        let (tool_loan, route, handler, timeout) = match registered {
            Ok(registered) => registered,
            Err(code) => {
                let _ = submission.abort_before_dispatch();
                active.reap_retired_private_tool_routes();
                return Err(invalid(code));
            }
        };
        active
            .manager
            .set_diagnostic_caller_sequence(request_sequence);
        let result = active.manager.execute_request_with_host_gateway_timeout(
            request_id.clone(),
            "beichen.llm_workbench.task.submit".to_owned(),
            trace.clone(),
            scoped_task_envelope(
                caller.wire(),
                task,
                NativeTaskDocking {
                    tool_loan: Some(tool_loan),
                    sequence_skill_scope,
                    ..NativeTaskDocking::default()
                },
            ),
            timeout,
            &AtomicBool::new(false),
            (
                |_| {},
                move |request: &SidecarHostRequest| {
                    if request.parent_request_id == route {
                        handler(request)
                    } else {
                        browser(request)
                    }
                },
            ),
        );
        let result = match result {
            Ok(response) => submission
                .observe_original_submit_response(&response)
                .map(|_| response)
                .map_err(|_| {
                    port_error(
                        trace,
                        "llm.workbench.private_tool.outcome_unknown",
                        Retryability::Automatic,
                    )
                }),
            Err(error) => {
                if error.failure_code() == Some(REJECTED_BEFORE_ADOPTION)
                    && submission
                        .rejected_before_adoption(&request_id, REJECTED_BEFORE_ADOPTION)
                        .is_err()
                {
                    Err(port_error(
                        trace,
                        "llm.workbench.private_tool.outcome_unknown",
                        Retryability::Automatic,
                    ))
                } else {
                    Err(request_port_error(trace, &error))
                }
            }
        };
        active.reap_retired_private_tool_routes();
        if identity.check_interconnect_scope(&draft.scope).is_err() {
            return Err(port_error(
                trace,
                "llm.workbench.private_tool.outcome_unknown",
                Retryability::Automatic,
            ));
        }
        result
    }
}
