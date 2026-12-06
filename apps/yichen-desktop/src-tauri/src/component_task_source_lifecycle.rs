//! Process-local ownership of a dynamic component's original ordinary Task.
//! This retains source/grants, not a second Workbench Task state machine.
use super::*;
use crate::auth::AuthenticatedInterconnectScope;
use crate::component_host::ComponentToolLoanScope;
use crate::component_source_snapshot::{
    ComponentInstanceSourceBinding, ComponentTaskSourceBinding,
};
use crate::llm_workbench::NativeWorkbenchSession;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use yichen_managed_sidecar::ManagedSidecarRuntimeSubscription;

const UNAVAILABLE: &str = "component.llm_workbench_source_state_unavailable";
const MISMATCH: &str = "component.llm_workbench_source_scope_mismatch";
const CONFLICT: &str = "component.llm_workbench_source_submission_conflict";
const UNKNOWN: &str = "llm.workbench.task_submission_outcome_unknown";

type BorrowKey = (String, String, String, String, String);

#[derive(Clone, Default)]
pub(super) struct ComponentTaskSources {
    borrows: Arc<Mutex<HashMap<BorrowKey, Arc<OriginalTaskBorrow>>>>,
}

struct OriginalTaskBorrow {
    source_owner: Option<std::sync::Weak<ComponentInstanceSourceBinding>>,
    // This is only the native process witness/owner strings, not a manager or
    // execution grant. Closed records retain no pin, source, scopes or handler.
    session: NativeWorkbenchSession,
    person_id: String,
    workspace_id: String,
    component_id: String,
    instance_id: String,
    attempt_ref: String,
    task_type_id: Option<String>,
    request: Value,
    submission_sha256: String,
    has_assets: bool,
    producer_binding: Option<yichen_contracts::StandardTaskProducerBinding>,
    asset_owner: AuthorizedWorkbenchCallerScope,
    asset_job: LlmToolboxJobRef,
    assets: DesktopWorkbenchAssetState,
    record: Mutex<BorrowRecord>,
    invalidated: AtomicBool,
    subscription: Mutex<Option<ManagedSidecarRuntimeSubscription>>,
}

#[derive(Default)]
struct BorrowRecord {
    source: Option<Arc<ComponentInstanceSourceBinding>>,
    scopes: BTreeMap<&'static str, ComponentToolLoanScope>,
    pin: Option<Arc<ComponentTaskSourceBinding>>,
    pin_attempted: bool,
    dispatch_started: bool,
    execution_ref: Option<String>,
    submit_response: Option<Value>,
    report: Option<OriginalReportIdentity>,
    acknowledgement: Option<(Value, Value)>,
    settlement: Option<Value>,
    returned: bool,
    interrupted: bool,
    interruption_retired: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct OriginalReportIdentity {
    execution_ref: String,
    report_ref: String,
    report_sha256: String,
    final_record_sha256: String,
}

impl BorrowRecord {
    fn may_retry_admission(&self) -> bool {
        self.returned
            && !self.interrupted
            && self.execution_ref.is_none()
            && self.settlement.is_some()
    }

    fn owns_continuation(&self, task: &Value) -> bool {
        if self.interrupted || self.returned || self.pin.is_none() {
            return false;
        }
        self.matches_original_operation(task)
    }

    fn matches_original_operation(&self, task: &Value) -> bool {
        let Some(execution) = self.execution_ref.as_deref() else {
            return false;
        };
        match task.get("operation").and_then(Value::as_str) {
            Some("llm.task.get" | "llm.task.cancel" | COMPONENT_DELIVERED_IMAGE_OPERATION) => {
                task.get("execution_ref").and_then(Value::as_str) == Some(execution)
            }
            Some("llm.task.list") => true,
            Some("llm.task.terminal-report.pull") => task
                .get("execution_ref")
                .and_then(Value::as_str)
                .is_none_or(|requested| requested == execution),
            Some("llm.task.terminal-report.ack") => self.report.as_ref().is_some_and(|report| {
                task.get("report_ref").and_then(Value::as_str) == Some(&report.report_ref)
            }),
            _ => false,
        }
    }

    fn cached_acknowledgement(&self, request: &Value) -> Result<Option<Value>, &'static str> {
        match &self.acknowledgement {
            Some((prior, response)) if prior == request => Ok(Some(response.clone())),
            Some(_) => Err(CONFLICT),
            None => Ok(None),
        }
    }

    fn observe_submit(&mut self, task: &Value, response: &Value) -> Result<(), &'static str> {
        if !self.pin_attempted || !self.dispatch_started || self.interrupted {
            return Err(MISMATCH);
        }
        let key = task["caller_idempotency_key"].as_str().ok_or(MISMATCH)?;
        if submit_proves_known_rejection(response, key) {
            if self.execution_ref.is_some() {
                return Err(CONFLICT);
            }
            self.submit_response = Some(response.clone());
            self.settlement = Some(json!({"schema_version":"1.0",
                "kind":"component-task-known-not-admitted", "caller_idempotency_key":key,
                "task_port_ref":task["task_port_ref"], "submission_sha256":submission_digest(task)?,
                "submission_response":response}));
            return Ok(());
        }
        if response.get("schema_version").and_then(Value::as_str) != Some("2.0")
            || response.get("operation").and_then(Value::as_str) != Some("llm.task.submit.result")
            || response.get("caller_idempotency_key") != task.get("caller_idempotency_key")
            || response.get("task_port_ref") != task.get("task_port_ref")
            || response.get("admitted").and_then(Value::as_bool) != Some(true)
        {
            return Err("llm.workbench.response_invalid");
        }
        let execution = response
            .get("execution_ref")
            .and_then(Value::as_str)
            .filter(|value| valid_original_task_ref(value))
            .ok_or("llm.workbench.response_invalid")?;
        self.bind_execution(execution)?;
        if self
            .submit_response
            .as_ref()
            .is_some_and(|prior| prior != response)
        {
            return Err(CONFLICT);
        }
        self.submit_response = Some(response.clone());
        Ok(())
    }

    fn observe_admission(&mut self, task: &Value, response: &Value) -> Result<(), &'static str> {
        if !self.pin_attempted
            || !self.dispatch_started
            || self.interrupted
            || response.get("schema_version").and_then(Value::as_str) != Some("2.0")
            || response.get("operation").and_then(Value::as_str)
                != Some("llm.task.admission-status.result")
            || response.get("caller_idempotency_key") != task.get("caller_idempotency_key")
            || response.get("task_port_ref") != task.get("task_port_ref")
        {
            return Err(MISMATCH);
        }
        // NotFound/unknown is not proof of no effect. Even a known no-worker
        // admission may already own a root/report and is not a submit rejection.
        if response.get("state").and_then(Value::as_str) != Some("current")
            || response.get("worker_submitted").and_then(Value::as_bool) != Some(true)
            || response.get("dispatch_phase").and_then(Value::as_str) != Some("submitted")
            || response.get("error") != Some(&Value::Null)
        {
            return Err(UNKNOWN);
        }
        let execution = response
            .get("execution_ref")
            .and_then(Value::as_str)
            .filter(|value| valid_original_task_ref(value))
            .ok_or(MISMATCH)?;
        self.bind_execution(execution)
    }

    fn bind_execution(&mut self, execution: &str) -> Result<(), &'static str> {
        if self
            .execution_ref
            .as_deref()
            .is_some_and(|prior| prior != execution)
            || self.settlement.is_some()
        {
            return Err(CONFLICT);
        }
        self.execution_ref = Some(execution.to_owned());
        Ok(())
    }

    fn observe_delivery(
        &mut self,
        submitted_task: &Value,
        request: &Value,
        response: &Value,
    ) -> Result<(), &'static str> {
        if self.interrupted || self.returned {
            return Err(MISMATCH);
        }
        let execution = self.execution_ref.as_deref().ok_or(MISMATCH)?;
        match request.get("operation").and_then(Value::as_str) {
            Some("llm.task.terminal-report.pull") => {
                if response.get("schema_version").and_then(Value::as_str) != Some("2.0")
                    || response.get("operation").and_then(Value::as_str)
                        != Some("llm.task.terminal-report.pull.result")
                    || request
                        .get("execution_ref")
                        .and_then(Value::as_str)
                        .is_some_and(|requested| requested != execution)
                {
                    return Err(MISMATCH);
                }
                for report in response
                    .get("reports")
                    .and_then(Value::as_array)
                    .ok_or(MISMATCH)?
                {
                    if report.get("execution_ref").and_then(Value::as_str) != Some(execution) {
                        continue;
                    }
                    if report.get("schema_version").and_then(Value::as_str)
                        != Some("terminal-report.v1")
                        || report.get("task_port_ref") != submitted_task.get("task_port_ref")
                        || report.get("external_task_ref").and_then(Value::as_str)
                            != submitted_task
                                .get("external_task_ref")
                                .and_then(Value::as_str)
                    {
                        return Err(MISMATCH);
                    }
                    let identity = OriginalReportIdentity {
                        execution_ref: execution.to_owned(),
                        report_ref: report
                            .get("report_ref")
                            .and_then(Value::as_str)
                            .filter(|value| !value.is_empty())
                            .ok_or(MISMATCH)?
                            .to_owned(),
                        report_sha256: report_digest(report, "report_sha256")?,
                        final_record_sha256: report_digest(report, "final_record_sha256")?,
                    };
                    if self.report.as_ref().is_some_and(|prior| prior != &identity) {
                        return Err(CONFLICT);
                    }
                    self.report = Some(identity);
                }
            }
            Some("llm.task.terminal-report.ack") => {
                let report = self.report.as_ref().ok_or(MISMATCH)?;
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
                    return Err(MISMATCH);
                }
                if self
                    .acknowledgement
                    .as_ref()
                    .is_some_and(|prior| prior != &(request.clone(), response.clone()))
                {
                    return Err(CONFLICT);
                }
                self.acknowledgement = Some((request.clone(), response.clone()));
                self.settlement = Some(json!({"schema_version":"1.0",
                    "kind":"component-original-task-report-acknowledged",
                    "report":report, "acknowledgement_request":request,
                    "acknowledgement_response":response}));
            }
            _ => {}
        }
        Ok(())
    }
}

fn report_digest(report: &Value, field: &str) -> Result<String, &'static str> {
    report
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        })
        .map(str::to_owned)
        .ok_or(MISMATCH)
}

fn submission_digest(request: &Value) -> Result<String, &'static str> {
    let bytes = serde_json::to_vec(request).map_err(|_| "llm.workbench.request_invalid")?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

impl OriginalTaskBorrow {
    fn require_owner(&self, scope: &AuthenticatedInterconnectScope) -> Result<(), &'static str> {
        if !self.session.matches_owner(scope)
            || self.person_id != scope.native.owner_person_id
            || self.workspace_id != scope.native.personal_workspace_id
        {
            return Err(MISMATCH);
        }
        self.session.require_current()
    }

    fn subscribe(self: &Arc<Self>) -> Result<(), &'static str> {
        let original = Arc::downgrade(self);
        let subscription = self.session.subscribe_invalidation(move || {
            if let Some(original) = original.upgrade() {
                // The manager's observer is deliberately nonblocking. Durable
                // retirement runs only in a native owner/drain operation.
                original.invalidated.store(true, Ordering::Release);
            }
        });
        *self.subscription.lock().map_err(|_| UNAVAILABLE)? = Some(subscription);
        // Subscribe-after-exit must observe the same manager fact as a live
        // notification. Neither display suspension nor a timeout supplies it.
        self.retire_interrupted()
    }

    fn retire_interrupted(&self) -> Result<(), &'static str> {
        let Some(proof) = self.session.interruption_proof() else {
            return Ok(());
        };
        self.invalidated.store(true, Ordering::Release);
        let source = {
            let mut record = self.record.lock().map_err(|_| UNAVAILABLE)?;
            if record.interruption_retired {
                return Ok(());
            }
            record.interrupted = true;
            record.source.clone()
        };
        // This also covers an unknown durable pin commit with no Task binding.
        let retired = source.map_or(Ok(0), |source| {
            source.retire_interrupted_task_session(&self.session, &proof)
        });
        let inputs = self
            .assets
            .release_job_inputs(&self.asset_owner, &self.asset_job);
        retired?;
        inputs?;
        let mut record = self.record.lock().map_err(|_| UNAVAILABLE)?;
        record.interruption_retired = true;
        record.pin = None;
        record.source = None;
        record.scopes.clear();
        record.acknowledgement = None;
        record.settlement = None;
        drop(record);
        self.subscription.lock().map_err(|_| UNAVAILABLE)?.take();
        Ok(())
    }

    fn settle_source(&self) -> Result<(), &'static str> {
        self.session.require_current()?;
        let (pin, settlement) = {
            let record = self.record.lock().map_err(|_| UNAVAILABLE)?;
            if record.interrupted || record.returned {
                return Ok(());
            }
            let (Some(pin), Some(settlement)) = (&record.pin, &record.settlement) else {
                return Ok(());
            };
            (Arc::clone(pin), settlement.clone())
        };
        pin.require_current()?;
        let mut settlement = settlement;
        settlement["attempt_ref"] = json!(self.attempt_ref);
        pin.finalize(&settlement)?;
        let mut record = self.record.lock().map_err(|_| UNAVAILABLE)?;
        record.returned = true;
        record.pin = None;
        record.source = None;
        record.scopes.clear();
        if record.execution_ref.is_some() {
            record.acknowledgement = None;
            record.settlement = None;
        }
        drop(record);
        self.subscription.lock().map_err(|_| UNAVAILABLE)?.take();
        Ok(())
    }

    fn grant(&self, feature: &str) -> Result<ComponentToolLoanScope, &'static str> {
        let record = self.record.lock().map_err(|_| UNAVAILABLE)?;
        Ok(continuation_grant(&record.scopes, feature)?.clone())
    }

    fn retain_assets(&self, state: &DesktopComponentLlmWorkbenchState) -> Result<(), &'static str> {
        if !self.has_assets {
            return Ok(());
        }
        let execution = self
            .record
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .execution_ref
            .clone();
        if let Some(execution) = execution {
            // No unbound-session background observer for this new dynamic path.
            state.register(
                &execution,
                ComponentTaskAssetLease {
                    owner: self.asset_owner.clone(),
                    job: self.asset_job.clone(),
                    remote: None,
                },
            )?;
        }
        Ok(())
    }

    fn release_observed_terminal_inputs(&self, response: &Value) {
        let execution = self
            .record
            .lock()
            .ok()
            .and_then(|record| record.execution_ref.clone());
        if execution.as_ref().is_some_and(|execution| {
            terminal_execution_refs(response)
                .iter()
                .any(|observed| *observed == execution)
        }) {
            // Keep the original credentials even if registering the convenience
            // asset lease failed after the Workbench had already accepted.
            let _ = self
                .assets
                .release_job_inputs(&self.asset_owner, &self.asset_job);
        }
    }

    fn reconcile_admission(
        &self,
        workbench: &DesktopLlmWorkbenchState,
        state: &DesktopComponentLlmWorkbenchState,
        trace: &TraceContext,
    ) {
        let should_read = self.record.lock().is_ok_and(|record| {
            record.pin_attempted
                && record.dispatch_started
                && !record.interrupted
                && record.settlement.is_none()
        });
        if !should_read || self.session.require_current().is_err() {
            return;
        }
        let response = workbench.component_task_request_for_session(
            self.asset_owner.actor_id(),
            &self.component_id,
            &self.instance_id,
            ADMISSION_STATUS_OPERATION,
            trace.clone(),
            json!({"schema_version":"2.0",
                "operation":"llm.task.admission-status", "task_port_ref":COMPONENT_TASK_PORT_REF,
                "caller_idempotency_key":self.request["caller_idempotency_key"]}),
            None,
            &self.session,
        );
        if let Ok(response) = response {
            if self.request["caller_idempotency_key"]
                .as_str()
                .is_some_and(|key| admission_proves_no_worker(&response, key))
            {
                // Exact no-worker evidence releases only original input leases.
                // It is not a submit rejection or source delivery/ACK receipt.
                let _ = self
                    .assets
                    .release_job_inputs(&self.asset_owner, &self.asset_job);
            }
            if let Ok(mut record) = self.record.lock() {
                let _ = record.observe_admission(&self.request, &response);
            }
            let _ = self.retain_assets(state);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn repeat_submit(
        &self,
        scope: &AuthenticatedInterconnectScope,
        request: &Value,
        task_type_id: Option<&str>,
        components: &DesktopComponentState,
        workbench: &DesktopLlmWorkbenchState,
        state: &DesktopComponentLlmWorkbenchState,
        trace: &TraceContext,
    ) -> Result<Option<Value>, &'static str> {
        self.require_owner(scope)?;
        if submission_digest(request)? != self.submission_sha256
            || task_type_id != self.task_type_id.as_deref()
        {
            return Err(CONFLICT);
        }
        let _ = self.settle_source();
        let (closed, has_execution) = {
            let record = self.record.lock().map_err(|_| UNAVAILABLE)?;
            (record.returned, record.execution_ref.is_some())
        };
        if closed && has_execution {
            // The original pipe may already have pruned this completed key.
            // Re-authorize the receipt, but never dispatch a closed submit.
            let cached = self
                .record
                .lock()
                .map_err(|_| UNAVAILABLE)?
                .submit_response
                .clone()
                .ok_or(UNKNOWN)?;
            return components.with_authorized_standard_task_receipt(
                &self.component_id,
                &self.instance_id,
                &scope.native.owner_person_id,
                &scope.native.native_principal_id,
                &scope.native.personal_workspace_id,
                task_type_id,
                || {
                    self.session.require_current()?;
                    Ok(Some(cached))
                },
            );
        }
        if !closed {
            let grant = self.grant("llm.task.submit")?;
            components.with_borrowed_standard_tool_scope(&grant, || Ok(()))?;
        }
        {
            let record = self.record.lock().map_err(|_| UNAVAILABLE)?;
            if record.may_retry_admission() {
                return Ok(None);
            }
            if let Some(response) = &record.submit_response {
                return Ok(Some(response.clone()));
            }
        }
        self.reconcile_admission(workbench, state, trace);
        Err(UNKNOWN)
    }
}

impl ComponentTaskSources {
    fn prune_closed_instances(&self, components: &DesktopComponentState) {
        let originals: Vec<_> = self
            .borrows
            .lock()
            .map(|borrows| {
                borrows
                    .iter()
                    .map(|(key, original)| (key.clone(), Arc::clone(original)))
                    .collect()
            })
            .unwrap_or_default();
        let instances = components.instance_manager_service();
        for (key, original) in originals {
            let closed = original
                .record
                .lock()
                .is_ok_and(|record| record.returned || record.interruption_retired);
            if !closed {
                continue;
            }
            let source_owner_gone = original
                .source_owner
                .as_ref()
                .is_some_and(|owner| owner.upgrade().is_none());
            let instance_destroyed = instances.get(&original.instance_id).is_ok_and(|instance| {
                instance.state == yichen_contracts::ComponentInstanceState::Destroyed
            });
            if source_owner_gone || instance_destroyed {
                self.remove_unattempted(&key, &original);
            }
        }
    }

    fn retire_observed_sessions(&self) {
        let originals: Vec<_> = self
            .borrows
            .lock()
            .map(|borrows| {
                borrows
                    .values()
                    .filter(|original| {
                        original.invalidated.load(Ordering::Acquire)
                            || original.session.require_current().is_err()
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for original in originals {
            let _ = original.retire_interrupted();
        }
    }

    fn existing(&self, key: &BorrowKey) -> Result<Option<Arc<OriginalTaskBorrow>>, &'static str> {
        Ok(self
            .borrows
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .get(key)
            .cloned())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_submit(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        workbench: &DesktopLlmWorkbenchState,
        assets: &DesktopWorkbenchAssetState,
        state: &DesktopComponentLlmWorkbenchState,
        command: &ComponentTaskCommand<ComponentTaskSubmitRequest>,
        trace: &TraceContext,
    ) -> Result<Option<Value>, &'static str> {
        self.prune_closed_instances(components);
        self.retire_observed_sessions();
        let native = identity
            .authenticated_native_identity_context()?
            .ok_or("identity.authentication_required")?;
        let person = &native.owner_person_id;
        let workspace = &native.personal_workspace_id;
        let key = (
            person.clone(),
            workspace.clone(),
            command.component_id.clone(),
            command.instance_id.clone(),
            command.request.caller_idempotency_key.clone(),
        );
        let previous = self.existing(&key)?;
        let source = if previous.is_some() {
            None
        } else {
            components.capture_instance_source(person, workspace, &command.instance_id)?
        };
        if previous.is_none() && source.is_none() {
            return Ok(None);
        }
        let request = json!({"schema_version":"2.0", "operation":"llm.task.submit",
            "caller_idempotency_key":command.request.caller_idempotency_key,
            "external_task_ref":command.request.external_task_ref, "task_port_ref":COMPONENT_TASK_PORT_REF,
            "goal":command.request.goal, "acceptance_contract":command.request.acceptance_contract,
            "context":command.request.context, "asset_bindings":component_asset_metadata(&command.request.asset_bindings),
            "business_input":command.request.business_input});
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        if scope.native.owner_person_id != *person
            || scope.native.personal_workspace_id != *workspace
        {
            return Err("llm.workbench.identity_changed");
        }
        if let Some(original) = previous {
            if let Some(response) = original.repeat_submit(
                &scope,
                &request,
                command.request.task_type_id.as_deref(),
                components,
                workbench,
                state,
                trace,
            )? {
                return Ok(Some(response));
            }
            self.remove_unattempted(&key, &original);
        }
        let source = match source {
            Some(source) => source,
            None => components
                .capture_instance_source(person, workspace, &command.instance_id)?
                .ok_or(MISMATCH)?,
        };
        let producer_binding = components.with_authorized_standard_task_scope(
            &command.component_id,
            &command.instance_id,
            person,
            &scope.native.native_principal_id,
            workspace,
            command.request.task_type_id.as_deref(),
            Ok,
        )?;
        let mut scopes = BTreeMap::new();
        for feature in [
            "llm.task.submit",
            TASK_GET_SLICE,
            TASK_LIST_SLICE,
            TASK_CANCEL_SLICE,
            TERMINAL_REPORT_PULL_SLICE,
            TERMINAL_REPORT_ACK_SLICE,
        ] {
            if feature == "llm.task.submit"
                || source.permits(COMPONENT_LLM_WORKBENCH_PACKAGE_ID, &[feature])
            {
                scopes.insert(
                    feature,
                    components.capture_standard_tool_scope_for_loan(
                        &command.component_id,
                        &command.instance_id,
                        person,
                        workspace,
                        COMPONENT_LLM_WORKBENCH_PACKAGE_ID,
                        &[feature],
                    )?,
                );
            }
        }
        let session = workbench
            .runtime_bridge()
            .capture_native_session(&scope, trace)
            .map_err(|error| {
                if error.code == "llm.workbench.identity_changed" {
                    "llm.workbench.identity_changed"
                } else {
                    "llm.workbench.runtime_unavailable"
                }
            })?;
        let original = Arc::new(OriginalTaskBorrow {
            source_owner: Some(Arc::downgrade(&source)),
            session,
            person_id: person.clone(),
            workspace_id: workspace.clone(),
            component_id: command.component_id.clone(),
            instance_id: command.instance_id.clone(),
            attempt_ref: format!("component-task-attempt:{}", ipc::random_hex(24)?),
            task_type_id: command.request.task_type_id.clone(),
            request: json!({"caller_idempotency_key":request["caller_idempotency_key"],
                "task_port_ref":request["task_port_ref"], "external_task_ref":request["external_task_ref"]}),
            submission_sha256: submission_digest(&request)?,
            has_assets: !command.request.asset_bindings.is_empty(),
            producer_binding,
            asset_owner: AuthorizedWorkbenchCallerScope::component(
                person,
                &command.component_id,
                &command.instance_id,
            )?,
            asset_job: component_asset_job(&command.request.caller_idempotency_key),
            assets: assets.clone(),
            record: Mutex::new(BorrowRecord {
                source: Some(Arc::clone(&source)),
                scopes,
                ..BorrowRecord::default()
            }),
            invalidated: AtomicBool::new(false),
            subscription: Mutex::new(None),
        });
        let concurrent = {
            let mut borrows = self.borrows.lock().map_err(|_| UNAVAILABLE)?;
            match borrows.get(&key).cloned() {
                Some(previous)
                    if !previous
                        .record
                        .lock()
                        .map_err(|_| UNAVAILABLE)?
                        .may_retry_admission() =>
                {
                    Some(previous)
                }
                _ => {
                    borrows.insert(key.clone(), Arc::clone(&original));
                    None
                }
            }
        };
        if let Some(previous) = concurrent {
            if let Some(response) = previous.repeat_submit(
                &scope,
                &request,
                original.task_type_id.as_deref(),
                components,
                workbench,
                state,
                trace,
            )? {
                return Ok(Some(response));
            }
            return previous
                .record
                .lock()
                .map_err(|_| UNAVAILABLE)?
                .submit_response
                .clone()
                .map(Some)
                .ok_or(UNKNOWN);
        }
        if let Err(error) = original
            .subscribe()
            .and_then(|_| identity.with_current_interconnect_scope(&scope, |_| Ok(())))
            .and_then(|_| original.require_owner(&scope))
        {
            self.remove_unattempted(&key, &original);
            return Err(error);
        }
        if let Err(error) = resolve_component_assets(
            assets,
            &original.asset_owner,
            &original.asset_job,
            &command.request.asset_bindings,
        ) {
            // This native attempt never reached source admission or dispatch.
            self.remove_unattempted(&key, &original);
            return Err(error);
        }
        original
            .record
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .pin_attempted = true;
        let pin = match source.admit_ordinary_task(&scope, &original.session, &original.attempt_ref)
        {
            Ok(pin) => pin,
            Err(error) => {
                let _ = assets.release_job_inputs(&original.asset_owner, &original.asset_job);
                if !matches!(
                    error,
                    "component.source_effect_uncertain" | "component.source_context_mismatch"
                ) {
                    self.remove_unattempted(&key, &original);
                }
                let _ = original.retire_interrupted();
                return Err(error);
            }
        };
        original.record.lock().map_err(|_| UNAVAILABLE)?.pin = Some(pin);
        let preflight = identity
            .with_current_interconnect_scope(&scope, |_| Ok(()))
            .and_then(|_| original.require_owner(&scope))
            .and_then(|_| {
                let grant = original.grant("llm.task.submit")?;
                components.with_borrowed_task_submit_scope(&grant, || {
                    let mut record = original.record.lock().map_err(|_| UNAVAILABLE)?;
                    original.session.require_current()?;
                    if record.interrupted {
                        return Err("llm.workbench.task_interrupted_by_restart");
                    }
                    record.dispatch_started = true;
                    Ok(())
                })
            });
        if let Err(error) = preflight {
            original.record.lock().map_err(|_| UNAVAILABLE)?.settlement = Some(
                json!({"schema_version":"1.0",
                "kind":"component-task-never-dispatched", "caller_idempotency_key":command.request.caller_idempotency_key}),
            );
            let _ = original.settle_source();
            let _ = assets.release_job_inputs(&original.asset_owner, &original.asset_job);
            let _ = original.retire_interrupted();
            self.remove_if_returned_unadmitted(&key, &original);
            return Err(error);
        }
        // No component/source/identity lock crosses this sidecar exchange.
        let response = workbench.component_task_request_for_session(
            person,
            &command.component_id,
            &command.instance_id,
            COMPONENT_LLM_WORKBENCH_TASK_SUBMIT_COMMAND,
            trace.clone(),
            request.clone(),
            original.producer_binding.clone(),
            &original.session,
        );
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                original.reconcile_admission(workbench, state, trace);
                let _ = original.retire_interrupted();
                return Err(error);
            }
        };
        let observation = original
            .record
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .observe_submit(&request, &response);
        if observation.is_err() {
            original.reconcile_admission(workbench, state, trace);
            return Err("llm.workbench.response_invalid");
        }
        if submit_proves_known_rejection(&response, &command.request.caller_idempotency_key) {
            // Settlement failure retains the original evidence, not a false
            // Workbench failure or permission to submit under a fresh pin.
            let _ = original.settle_source();
            let _ = assets.release_job_inputs(&original.asset_owner, &original.asset_job);
            self.remove_if_returned_unadmitted(&key, &original);
        } else {
            let _ = original.retain_assets(state);
        }
        Ok(Some(response))
    }

    fn remove_unattempted(&self, key: &BorrowKey, original: &Arc<OriginalTaskBorrow>) {
        if let Ok(mut borrows) = self.borrows.lock() {
            if borrows
                .get(key)
                .is_some_and(|current| Arc::ptr_eq(current, original))
            {
                borrows.remove(key);
            }
        }
    }

    fn remove_if_returned_unadmitted(&self, key: &BorrowKey, original: &Arc<OriginalTaskBorrow>) {
        let removable = original
            .record
            .lock()
            .is_ok_and(|record| record.may_retry_admission());
        if removable {
            self.remove_unattempted(key, original);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_call(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        workbench: &DesktopLlmWorkbenchState,
        component_id: &str,
        instance_id: &str,
        feature: &str,
        operation: &str,
        trace: &TraceContext,
        task: &Value,
    ) -> Result<Option<Value>, &'static str> {
        self.prune_closed_instances(components);
        if !self
            .borrows
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .values()
            .any(|original| {
                original.component_id == component_id && original.instance_id == instance_id
            })
        {
            return Ok(None);
        }
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        let originals: Vec<_> = self
            .borrows
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .values()
            .filter(|original| {
                original.component_id == component_id
                    && original.instance_id == instance_id
                    && original.person_id == scope.native.owner_person_id
                    && original.workspace_id == scope.native.personal_workspace_id
            })
            .cloned()
            .collect();
        let mut selected = None;
        let mut interrupted_original = false;
        let mut mismatched_original = false;
        for original in &originals {
            let _ = original.retire_interrupted();
            let record = original.record.lock().map_err(|_| UNAVAILABLE)?;
            if !original.session.matches_owner(&scope) {
                if request_names_original_task(task) && record.matches_original_operation(task) {
                    mismatched_original = true;
                }
                continue;
            }
            if original.invalidated.load(Ordering::Acquire)
                || original.session.require_current().is_err()
            {
                if request_names_original_task(task) && record.matches_original_operation(task) {
                    interrupted_original = true;
                }
                continue;
            }
            let owns = record.owns_continuation(task);
            drop(record);
            if owns {
                if selected.is_some() && feature == TERMINAL_REPORT_ACK_SLICE {
                    return Err(MISMATCH);
                }
                if selected.is_none() {
                    selected = Some(Arc::clone(original));
                }
            }
        }
        let Some(original) = selected else {
            if interrupted_original {
                return Err("llm.workbench.task_interrupted_by_restart");
            }
            if mismatched_original {
                return Err(MISMATCH);
            }
            return Ok(None);
        };
        let grant = original.grant(feature)?;
        identity.with_current_interconnect_scope(&scope, |_| Ok(()))?;
        original.require_owner(&scope)?;
        components.with_borrowed_standard_tool_scope(&grant, || Ok(()))?;
        let cached_ack = {
            let record = original.record.lock().map_err(|_| UNAVAILABLE)?;
            if feature == TERMINAL_REPORT_ACK_SLICE {
                record.cached_acknowledgement(task)?
            } else {
                None
            }
        };
        if let Some(response) = cached_ack {
            let _ = original.settle_source();
            return Ok(Some(response));
        }
        // Continuations keep the existing instance-wide list/pull filters and
        // caller shape. The frozen native entry fences the original generation.
        let response = workbench.component_task_request_for_session(
            &scope.native.owner_person_id,
            component_id,
            instance_id,
            operation,
            trace.clone(),
            task.clone(),
            if operation == COMPONENT_DELIVERED_IMAGE_OPERATION { original.producer_binding.clone() } else { None },
            &original.session,
        )?;
        identity.with_current_interconnect_scope(&scope, |_| Ok(()))?;
        for original in originals {
            if original.session.require_current().is_ok() {
                original.release_observed_terminal_inputs(&response);
                if let Ok(mut record) = original.record.lock() {
                    let _ = record.observe_delivery(&original.request, task, &response);
                }
                let _ = original.settle_source();
            }
        }
        Ok(Some(response))
    }
}

fn request_names_original_task(task: &Value) -> bool {
    matches!(
        task.get("operation").and_then(Value::as_str),
        Some("llm.task.get" | "llm.task.cancel" | "llm.task.terminal-report.ack" | COMPONENT_DELIVERED_IMAGE_OPERATION)
    ) || (task.get("operation").and_then(Value::as_str) == Some("llm.task.terminal-report.pull")
        && task.get("execution_ref").and_then(Value::as_str).is_some())
}

fn continuation_grant<'a>(
    scopes: &'a BTreeMap<&'static str, ComponentToolLoanScope>,
    feature: &str,
) -> Result<&'a ComponentToolLoanScope, &'static str> {
    scopes
        .get(feature)
        .ok_or("component.standard_tool_scope_denied")
}

#[cfg(test)]
#[path = "component_task_source_lifecycle_tests.rs"]
mod tests;
