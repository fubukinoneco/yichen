//! The caller's result holder is separate from the retired execution tools.
//! It observes only the original Task and seals real owner-store readback.

use super::*;
use crate::component_host::DesktopComponentState;
use crate::llm_workbench::DesktopLlmWorkbenchState;
use yichen_contracts::pdi_relay_canonical_sha256;

#[path = "owner_finalization.rs"]
pub(crate) mod finalization;
use finalization::OwnerFinalizationLocator;
pub(crate) use finalization::{
    PrivateToolOwnerFinalizationMode, PrivateToolOwnerFinalizationProof,
};

const STATUS: &str = "llm.workbench.private_tools.owner.status";
const TASK: &str = "llm.workbench.private_tools.owner.task";
const RESOURCE: &str = "llm.workbench.private_tools.owner.resource";
const CONSUME: &str = "llm.workbench.private_tools.owner.consume";
const FINISH: &str = "llm.workbench.private_tools.owner.finish";
const PENDING: &str = "llm.workbench.private_tool.owner_operations_pending";
const UNKNOWN_WRITE: &str = "llm.workbench.private_tool.owner_write_unknown";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolOwnerHandoffDeclaration {
    pub(crate) target_ref: String,
    pub(crate) target: Value,
}

impl PrivateToolOwnerHandoffDeclaration {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.target_ref.is_empty()
            || self.target_ref.len() > 1024
            || self.target_ref.chars().any(char::is_control)
            || !self.target.is_object()
            || serde_json::to_vec(&self.target).map_err(|_| INVALID)?.len() > 16 * 1024
        {
            return Err(INVALID);
        }
        Ok(())
    }

    fn sha256(&self) -> Result<String, &'static str> {
        self.validate()?;
        pdi_relay_canonical_sha256(&self.target).map_err(|_| INVALID)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SubmittedTaskIdentity {
    external_task_ref: Option<String>,
    public_execution_ref: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct PersistentConsumptionBinding {
    schema_version: String,
    execution_ref: String,
    task_port_ref: String,
    report_ref: String,
    report_sha256: String,
    final_record_sha256: String,
    target_ref: String,
    target_sha256: String,
    disposition: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct OwnerConsumptionReceipt {
    schema_version: String,
    receipt_ref: String,
    receipt_sha256: String,
    loan_id: String,
    binding: PersistentConsumptionBinding,
    resource_ref: String,
    store_relative_path: String,
    revision: u64,
    body_sha256: String,
    head_sha256: String,
    head_pair_sha256: [Option<String>; 2],
    size_bytes: u64,
    write_generation: u64,
    binding_pointer: String,
    finalization: OwnerFinalizationLocator,
}

#[derive(Clone)]
pub(super) struct OwnerStoreConfirmation {
    resource_ref: String,
    store_relative_path: String,
    head_pair_sha256: [Option<String>; 2],
    write_generation: u64,
}

#[derive(Clone)]
pub(super) struct OwnerGcTarget {
    pub(super) resource_ref: String,
    pub(super) relative_path: String,
    receipt_sha256: String,
    write_generation: u64,
    operation_id: String,
    store_relative_path: String,
    pub(super) head_pair_sha256: [Option<String>; 2],
    candidate_sha256: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteState {
    Pending,
    Unknown,
    Applied,
}

pub(super) struct OwnerWriteFact {
    request_sha256: String,
    resource_ref: String,
    relative_path: String,
    operation: ComponentUserDataLoanOperation,
    input_sha256: Option<String>,
    state: WriteState,
    result: Option<Value>,
    generation: u64,
    error: Option<&'static str>,
}

pub(super) fn validate_gc_target(
    lifecycle: &OwnerHandoffLifecycle,
    gc: &OwnerGcTarget,
) -> Result<(), &'static str> {
    let receipt = lifecycle.consumption.as_ref().ok_or(UNKNOWN_WRITE)?;
    let confirmed = lifecycle.gc_confirmation.as_ref().ok_or(UNKNOWN_WRITE)?;
    if receipt.receipt_sha256 != gc.receipt_sha256
        || confirmed.write_generation != gc.write_generation
        || confirmed.head_pair_sha256 != gc.head_pair_sha256
        || confirmed.resource_ref != gc.resource_ref
        || confirmed.store_relative_path != gc.store_relative_path
        || receipt.resource_ref != gc.resource_ref
        || !within(&receipt.store_relative_path, &gc.relative_path)
        || !lifecycle
            .committed_chunks
            .get(&store_key(&gc.store_relative_path))
            .is_some_and(|chunks| chunks.contains(&gc.candidate_sha256))
        || lifecycle.writes.iter().any(|(key, write)| {
            key != &gc.operation_id
                && overlapping_path(&receipt.store_relative_path, &write.relative_path)
                && (write.state != WriteState::Applied || write.generation > gc.write_generation)
        })
    {
        return Err(UNKNOWN_WRITE);
    }
    Ok(())
}

pub(super) fn validate_gc_peers(
    state: &OwnerHandoffState,
    gc: &OwnerGcTarget,
) -> Result<(), &'static str> {
    validate_store_peers(state, &gc.store_relative_path)
}

fn validate_store_peers(
    state: &OwnerHandoffState,
    store_relative_path: &str,
) -> Result<(), &'static str> {
    let peers = state.peers.upgrade().ok_or(UNAVAILABLE)?;
    let (person, component, _) = state.caller.component_route()?;
    // Clone only native references under the runtime table. No runtime or
    // peer-lifecycle guard ever spans another capability/file/manager call.
    let peers: Vec<_> = peers
        .lock()
        .map_err(|_| UNAVAILABLE)?
        .values()
        .filter(|loan| {
            loan.handle.loan_id() != state.loan_id
                && loan
                    .caller
                    .component_route()
                    .is_ok_and(|(other_person, other_component, _)| {
                        other_person == person && other_component == component
                    })
        })
        .map(|loan| Arc::clone(&loan.handoff))
        .collect();
    for peer in peers {
        let lifecycle = peer.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
        let confirmed = lifecycle.gc_confirmation.as_ref().filter(|confirmed| {
            overlapping_path(store_relative_path, &confirmed.store_relative_path)
        });
        if lifecycle.writes.values().any(|write| {
            overlapping_path(store_relative_path, &write.relative_path)
                && (write.state != WriteState::Applied
                    || confirmed
                        .is_none_or(|confirmed| write.generation > confirmed.write_generation))
        }) {
            return Err(UNKNOWN_WRITE);
        }
    }
    Ok(())
}

impl PrivateToolSubmission {
    pub(crate) fn bind_original_task(&self, task: &Value) -> Result<(), &'static str> {
        if task.get("operation").and_then(Value::as_str) != Some("llm.task.submit")
            || task.get("task_port_ref").and_then(Value::as_str)
                != Some(&self.loan.declaration.task_port_ref)
            || task.get("caller_idempotency_key").and_then(Value::as_str)
                != Some(&self.loan.declaration.caller_idempotency_key)
        {
            return Err(SCOPE_MISMATCH);
        }
        let external_task_ref = match task.get("external_task_ref") {
            None | Some(Value::Null) => None,
            Some(Value::String(reference)) => Some(reference.clone()),
            _ => return Err(INVALID),
        };
        self.state.broker.require_task_draft_external_ref(
            &self.loan.handle,
            external_task_ref.as_deref(),
        )?;
        let mut submitted = self.loan.submitted_task.lock().map_err(|_| UNAVAILABLE)?;
        let identity = SubmittedTaskIdentity {
            external_task_ref,
            public_execution_ref: None,
        };
        if submitted
            .as_ref()
            .is_some_and(|prior| prior.external_task_ref != identity.external_task_ref)
        {
            return Err(SUBMISSION_CONFLICT);
        }
        if submitted.is_none() {
            *submitted = Some(identity);
        }
        Ok(())
    }

    pub(crate) fn observe_original_submit_response(
        &self,
        value: &Value,
    ) -> Result<(), &'static str> {
        if value.get("schema_version").and_then(Value::as_str) != Some("2.0")
            || value.get("operation").and_then(Value::as_str) != Some("llm.task.submit.result")
            || value.get("caller_idempotency_key").and_then(Value::as_str)
                != Some(&self.loan.declaration.caller_idempotency_key)
        {
            return Err("llm.workbench.response_invalid");
        }
        if value.get("admitted").and_then(Value::as_bool) != Some(true) {
            return Ok(());
        }
        let execution_ref = value
            .get("execution_ref")
            .and_then(Value::as_str)
            .ok_or(INVALID)?;
        if !reference(execution_ref) {
            return Err(INVALID);
        }
        let mut task = self.loan.submitted_task.lock().map_err(|_| UNAVAILABLE)?;
        let task = task.as_mut().ok_or(SUBMISSION_CONFLICT)?;
        if task
            .public_execution_ref
            .as_deref()
            .is_some_and(|prior| prior != execution_ref)
        {
            return Err(SCOPE_MISMATCH);
        }
        task.public_execution_ref = Some(execution_ref.to_owned());
        Ok(())
    }
}

impl DesktopPrivateToolState {
    /// A finite copy-out through this Task's original owner/session and grant.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_read_component_delivered_image(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        workbench: &DesktopLlmWorkbenchState,
        label: &str,
        component_id: &str,
        instance_id: &str,
        trace: &yichen_contracts::TraceContext,
        task: &Value,
    ) -> Result<Option<Value>, &'static str> {
        let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        let execution = task.get("execution_ref").and_then(Value::as_str).ok_or(INVALID)?;
        let loans: Vec<_> = self.loans.lock().map_err(|_| UNAVAILABLE)?.values()
            .filter(|loan| loan.caller.component_route().is_ok_and(|(person, component, instance)|
                person == scope.native.owner_person_id && component == component_id && instance == instance_id))
            .cloned().collect();
        let mut selected = None;
        for loan in loans {
            if self.original_execution(&loan).ok().as_deref() == Some(execution) {
                if selected.is_some() { return Err(SCOPE_MISMATCH); }
                selected = Some(loan);
            }
        }
        let Some(loan) = selected else { return Ok(None); };
        let loan = self.owner_loan(&CapturedOwner::from(&scope), label, loan.handle.loan_id())?;
        let feature = "llm.task.terminal_report.pull";
        let grant = loan.resources.lock().map_err(|_| UNAVAILABLE)?.owner_task_scopes.get(feature)
            .cloned().ok_or("component.private_tool_scope_denied")?;
        components.with_borrowed_standard_tool_scope(&grant, || Ok(()))?;
        identity.with_current_interconnect_scope(&scope, |_| Ok(()))?;
        let (person, component, instance) = loan.caller.component_route()?;
        let session = loan.session.as_ref().ok_or("llm.workbench.private_tool.session_not_captured")?;
        let result = workbench.component_task_request_for_session(person, component, instance,
            crate::component_llm_workbench::COMPONENT_DELIVERED_IMAGE_OPERATION,
            trace.clone(), task.clone(), loan.producer_binding.clone(), session)?;
        identity.with_current_interconnect_scope(&scope, |_| Ok(()))?;
        components.with_borrowed_standard_tool_scope(&grant, || Ok(()))?;
        Ok(Some(result))
    }

    fn owner_loan(
        &self,
        current: &CapturedOwner,
        label: &str,
        loan_id: &str,
    ) -> Result<Arc<RuntimeLoan>, &'static str> {
        self.authority(current, label, loan_id)?;
        let loan = self.loan(loan_id)?;
        if loan.handoff.owner != *current {
            return Err(SCOPE_MISMATCH);
        }
        Ok(loan)
    }

    pub(super) fn original_execution(&self, loan: &RuntimeLoan) -> Result<String, &'static str> {
        let observed = loan
            .submitted_task
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .as_ref()
            .and_then(|task| task.public_execution_ref.clone());
        let root = self
            .broker
            .status(&loan.caller, loan.handle.loan_id())?
            .root;
        match (observed, root) {
            (Some(observed), Some(root)) if observed != root.public_execution_ref => {
                Err(SCOPE_MISMATCH)
            }
            (Some(observed), _) => Ok(observed),
            (_, Some(root)) => Ok(root.public_execution_ref),
            _ => Err("llm.workbench.private_tool.submission_unknown"),
        }
    }

    fn owner_status(
        &self,
        current: &CapturedOwner,
        label: &str,
        loan_id: &str,
    ) -> Result<Value, &'static str> {
        let loan = self.owner_loan(current, label, loan_id)?;
        let target = loan
            .resources
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .owner_handoff
            .clone();
        let target = target
            .map(|target| {
                Ok::<_, &'static str>(json!({"target_ref": target.target_ref,
            "target_sha256": target.sha256()?}))
            })
            .transpose()?;
        let execution_ref = match self.original_execution(&loan) {
            Ok(execution) => Some(execution),
            Err("llm.workbench.private_tool.submission_unknown") => None,
            Err(error) => return Err(error),
        };
        let lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
        let report = lifecycle.report.as_ref().map(|report| json!({
            "execution_ref": report.execution_ref, "report_ref": report.report_ref,
            "report_sha256": report.report_sha256, "final_record_sha256": report.final_record_sha256 }));
        let execution_released = self.broker.status(&loan.caller, loan_id)?.phase
            == crate::private_tool_host::PrivateToolLoanPhase::Released;
        let phase = if lifecycle.fully_released {
            "fully_released"
        } else if lifecycle.acknowledgement_response.is_some() {
            "finalizing_owner"
        } else if lifecycle.consumption.is_some() {
            "awaiting_acknowledgement"
        } else if lifecycle.report.is_some() {
            "awaiting_consumption"
        } else {
            "awaiting_terminal_report"
        };
        Ok(
            json!({"schema_version": "1.0", "loan_id": loan_id, "phase": phase,
            "execution_ref": execution_ref, "target": target, "report": report,
            "consumption_receipt": lifecycle.consumption,
            "acknowledgement_request": lifecycle.acknowledgement_request,
            "acknowledgement_response": lifecycle.acknowledgement_response,
            "finished": lifecycle.finished, "execution_released": execution_released}),
        )
    }

    pub(super) fn observe_reports(
        &self,
        loan: &Arc<RuntimeLoan>,
        value: &Value,
    ) -> Result<(), &'static str> {
        if value.get("schema_version").and_then(Value::as_str) != Some("2.0")
            || value.get("operation").and_then(Value::as_str)
                != Some("llm.task.terminal-report.pull.result")
        {
            return Err("llm.workbench.response_invalid");
        }
        let execution = self.original_execution(loan)?;
        let expected_external = loan
            .submitted_task
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .as_ref()
            .map(|task| task.external_task_ref.clone())
            .ok_or(SCOPE_MISMATCH)?;
        let reports = value
            .get("reports")
            .and_then(Value::as_array)
            .ok_or(INVALID)?;
        for report in reports {
            if report.get("schema_version").and_then(Value::as_str) != Some("terminal-report.v1")
                || report.get("execution_ref").and_then(Value::as_str) != Some(&execution)
                || report.get("task_port_ref").and_then(Value::as_str)
                    != Some(&loan.declaration.task_port_ref)
                || report.get("external_task_ref").and_then(Value::as_str)
                    != expected_external.as_deref()
            {
                return Err(SCOPE_MISMATCH);
            }
            let identity = OwnerTerminalReportIdentity {
                execution_ref: execution.clone(),
                report_ref: text_field(report, "report_ref")?,
                report_sha256: digest_field(report, "report_sha256")?,
                final_record_sha256: digest_field(report, "final_record_sha256")?,
            };
            let mut lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
            if lifecycle
                .report
                .as_ref()
                .is_some_and(|prior| prior != &identity)
            {
                return Err(SCOPE_MISMATCH);
            }
            lifecycle.report = Some(identity);
        }
        Ok(())
    }

    fn owner_proof(
        &self,
        loan: &Arc<RuntimeLoan>,
        kind: PrivateToolOwnerHandoffAccessKind,
        resource_ref: &str,
        path: &str,
        operation_id: &str,
    ) -> Result<PrivateToolOwnerHandoffProof, &'static str> {
        let lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
        if lifecycle.closing || lifecycle.fully_released {
            return Err("llm.workbench.private_tool.owner_handoff_not_active");
        }
        let report = lifecycle
            .report
            .clone()
            .ok_or("llm.workbench.private_tool.terminal_report_not_observed")?;
        if lifecycle.acknowledgement_response.is_some() {
            let receipt = lifecycle.consumption.as_ref().ok_or(SCOPE_MISMATCH)?;
            if receipt.resource_ref != resource_ref || !within(&receipt.store_relative_path, path) {
                return Err(SCOPE_MISMATCH);
            }
        }
        let gc = if kind == PrivateToolOwnerHandoffAccessKind::Gc {
            let receipt = lifecycle.consumption.as_ref().ok_or(UNKNOWN_WRITE)?;
            let confirmed = lifecycle.gc_confirmation.as_ref().ok_or(UNKNOWN_WRITE)?;
            let target = OwnerGcTarget {
                resource_ref: resource_ref.to_owned(),
                relative_path: path.to_owned(),
                receipt_sha256: receipt.receipt_sha256.clone(),
                write_generation: confirmed.write_generation,
                operation_id: operation_id.to_owned(),
                store_relative_path: confirmed.store_relative_path.clone(),
                head_pair_sha256: confirmed.head_pair_sha256.clone(),
                candidate_sha256: path
                    .rsplit('/')
                    .next()
                    .and_then(|name| name.strip_suffix(".bin"))
                    .filter(|value| digest(value))
                    .ok_or(INVALID)?
                    .to_owned(),
            };
            validate_gc_target(&lifecycle, &target)?;
            Some(target)
        } else {
            None
        };
        Ok(PrivateToolOwnerHandoffProof {
            state: Arc::downgrade(&loan.handoff),
            report,
            kind,
            gc,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolOwnerTaskRequest {
    contract_version: u16,
    loan_id: String,
    request: OwnerTaskOperation,
}

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum OwnerTaskOperation {
    Get,
    TerminalReportPull,
    TerminalReportAck {
        caller_idempotency_key: String,
        report_ref: String,
        disposition: String,
        #[serde(default)]
        reason: Option<String>,
    },
}

impl OwnerTaskOperation {
    fn feature(&self) -> &'static str {
        match self {
            Self::Get => "llm.task.get",
            Self::TerminalReportPull => "llm.task.terminal_report.pull",
            Self::TerminalReportAck { .. } => "llm.task.terminal_report.ack",
        }
    }
    fn sidecar_operation(&self) -> &'static str {
        match self {
            Self::Get => "component.llm_workbench.task.get",
            Self::TerminalReportPull => "component.llm_workbench.task.terminal-report.pull",
            Self::TerminalReportAck { .. } => "component.llm_workbench.task.terminal-report.ack",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolOwnerResourceRequest {
    contract_version: u16,
    loan_id: String,
    operation: ComponentUserDataLoanOperation,
    resource_ref: String,
    relative_path: String,
    #[serde(default)]
    bytes: Option<Vec<u8>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolOwnerConsumeRequest {
    contract_version: u16,
    loan_id: String,
    resource_ref: String,
    store_relative_path: String,
    revision: u64,
    body_sha256: String,
    binding_pointer: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrivateToolOwnerFinishRequest {
    contract_version: u16,
    loan_id: String,
    resource_ref: String,
    store_relative_path: String,
    revision: u64,
    body_sha256: String,
    delivery_pointer: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct PersistentDeliveryBinding {
    schema_version: String,
    consumption_receipt_ref: String,
    consumption_receipt_sha256: String,
    ack_key: String,
    report_ref: String,
    disposition: String,
    acknowledged_at_unix_ms: u64,
}

impl DesktopPrivateToolState {
    fn owner_resource(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        loan: &Arc<RuntimeLoan>,
        command_id: &str,
        request: &PrivateToolOwnerResourceRequest,
    ) -> Result<Value, &'static str> {
        let owner = loan
            .resources
            .lock()
            .map_err(|_| UNAVAILABLE)?
            .owner
            .clone()
            .ok_or("llm.workbench.private_tool.owner_resource_not_borrowed")?;
        let mutation = matches!(
            request.operation,
            ComponentUserDataLoanOperation::AtomicReplace | ComponentUserDataLoanOperation::Delete
        );
        if (request.operation == ComponentUserDataLoanOperation::AtomicReplace)
            != request.bytes.is_some()
            || request
                .bytes
                .as_ref()
                .is_some_and(|bytes| bytes.len() > 240 * 1024)
        {
            return Err(INVALID);
        }
        let request_sha256 =
            pdi_relay_canonical_sha256(&serde_json::to_value(request).map_err(|_| INVALID)?)
                .map_err(|_| INVALID)?;
        if mutation {
            let lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
            if let Some(previous) = lifecycle.writes.get(command_id) {
                if previous.request_sha256 != request_sha256 {
                    return Err(SUBMISSION_CONFLICT);
                }
                return match previous.state {
                    WriteState::Pending => Err(PENDING),
                    WriteState::Unknown => Err(UNKNOWN_WRITE),
                    WriteState::Applied => match previous.error {
                        Some(error) => Err(error),
                        None => previous.result.clone().ok_or(UNAVAILABLE),
                    },
                };
            }
            if lifecycle.writes.values().any(|write| {
                write.resource_ref == request.resource_ref
                    && write.relative_path == request.relative_path
                    && write.state != WriteState::Applied
            }) {
                return Err(UNKNOWN_WRITE);
            }
        }
        let kind = match request.operation {
            ComponentUserDataLoanOperation::AtomicReplace => {
                PrivateToolOwnerHandoffAccessKind::Write
            }
            ComponentUserDataLoanOperation::Delete => PrivateToolOwnerHandoffAccessKind::Gc,
            _ => PrivateToolOwnerHandoffAccessKind::Read,
        };
        let proof = self.owner_proof(
            loan,
            kind,
            &request.resource_ref,
            &request.relative_path,
            command_id,
        )?;
        let access = owner.authorize_owner_access(
            &proof,
            request.operation,
            &request.resource_ref,
            &request.relative_path,
        )?;
        if mutation {
            let mut lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
            if lifecycle.closing || lifecycle.fully_released {
                return Err(SCOPE_MISMATCH);
            }
            // Repeat the fence after authorization; no second same-command or
            // same-target mutation can pass between two concurrent IPC calls.
            if lifecycle.writes.contains_key(command_id)
                || lifecycle.writes.values().any(|write| {
                    write.resource_ref == request.resource_ref
                        && write.relative_path == request.relative_path
                        && write.state != WriteState::Applied
                })
            {
                return Err(PENDING);
            }
            if lifecycle.writes.len() >= 4096 {
                return Err("llm.workbench.private_tool.owner_receipt_capacity");
            }
            if request.operation == ComponentUserDataLoanOperation::AtomicReplace {
                lifecycle.write_generation = lifecycle
                    .write_generation
                    .checked_add(1)
                    .ok_or(UNAVAILABLE)?;
            }
            let generation = lifecycle.write_generation;
            lifecycle.writes.insert(
                command_id.to_owned(),
                OwnerWriteFact {
                    request_sha256,
                    resource_ref: request.resource_ref.clone(),
                    relative_path: request.relative_path.clone(),
                    operation: request.operation,
                    input_sha256: request.bytes.as_ref().map(|bytes| raw_sha256(bytes)),
                    state: WriteState::Pending,
                    result: None,
                    generation,
                    error: None,
                },
            );
        }
        if request.operation == ComponentUserDataLoanOperation::AtomicReplace {
            // This is a provenance observation, not another write/admission
            // rule. An invalid/unknown old body never becomes a GC candidate.
            let _ = self.observe_replaced_head(identity, components, loan, &owner, request);
        }
        let result = match request.operation {
            ComponentUserDataLoanOperation::Read => {
                owner.read(identity, components, &access).and_then(|read| {
                    let actual = read.bytes.as_ref().map(|bytes| raw_sha256(bytes));
                    let mut lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
                    for write in lifecycle.writes.values_mut().filter(|write| {
                        write.resource_ref == request.resource_ref
                            && write.relative_path == request.relative_path
                            && write.state == WriteState::Unknown
                    }) {
                        let confirmed = match write.operation {
                            ComponentUserDataLoanOperation::AtomicReplace => {
                                actual.is_some() && actual == write.input_sha256
                            }
                            ComponentUserDataLoanOperation::Delete => actual.is_none(),
                            _ => false,
                        };
                        if confirmed {
                            write.state = WriteState::Applied;
                            write.result = Some(json!({"applied": true}));
                            write.error = None;
                        }
                    }
                    serde_json::to_value(read).map_err(|_| UNAVAILABLE)
                })
            }
            ComponentUserDataLoanOperation::List => owner
                .list(identity, components, &access)
                .and_then(|value| serde_json::to_value(value).map_err(|_| UNAVAILABLE)),
            ComponentUserDataLoanOperation::AtomicReplace => owner
                .atomic_replace(
                    identity,
                    components,
                    &access,
                    request.bytes.as_deref().ok_or(INVALID)?,
                )
                .and_then(|value| serde_json::to_value(value).map_err(|_| UNAVAILABLE)),
            ComponentUserDataLoanOperation::Delete => owner
                .delete(identity, components, &access)
                .and_then(|value| serde_json::to_value(value).map_err(|_| UNAVAILABLE)),
        };
        if mutation {
            let mut lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
            let write = lifecycle.writes.get_mut(command_id).ok_or(UNAVAILABLE)?;
            match &result {
                Ok(result) => {
                    write.state = WriteState::Applied;
                    write.result = Some(result.clone());
                }
                Err(error)
                    if request.operation == ComponentUserDataLoanOperation::Delete
                        && *error == "component.user_data_gc_refused" =>
                {
                    // The unique GC helper uses this only before unlink. A
                    // definite refusal must not become a fictitious effect.
                    write.state = WriteState::Applied;
                    write.error = Some(*error);
                }
                Err(_) => write.state = WriteState::Unknown,
            }
        }
        result
    }

    fn observe_replaced_head(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        loan: &Arc<RuntimeLoan>,
        owner: &ComponentUserDataOwnerLoan,
        request: &PrivateToolOwnerResourceRequest,
    ) -> Result<(), &'static str> {
        let Some((namespace, slot)) = request
            .relative_path
            .strip_suffix("/head-0.json")
            .map(|path| (path, 0))
            .or_else(|| {
                request
                    .relative_path
                    .strip_suffix("/head-1.json")
                    .map(|path| (path, 1))
            })
        else {
            return Ok(());
        };
        let proof = self.owner_proof(
            loan,
            PrivateToolOwnerHandoffAccessKind::Read,
            &request.resource_ref,
            namespace,
            "committed-head-observation",
        )?;
        let access = owner.authorize_document_read(&proof, &request.resource_ref, namespace)?;
        owner.with_verified_document_head(identity, components, &access, slot, |head| {
            if let Some(head) = head {
                let mut lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
                remember_committed_chunks(&mut lifecycle, namespace, &head.verified_chunk_sha256s)?;
            }
            Ok(())
        })
    }

    fn owner_consume(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        loan: &Arc<RuntimeLoan>,
        request: &PrivateToolOwnerConsumeRequest,
    ) -> Result<Value, &'static str> {
        validate_document_proposal(&request.body_sha256, &request.binding_pointer)?;
        {
            let lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
            if let Some(receipt) = &lifecycle.consumption {
                if receipt.resource_ref == request.resource_ref
                    && receipt.store_relative_path == request.store_relative_path
                    && receipt.revision == request.revision
                    && receipt.body_sha256 == request.body_sha256
                    && receipt.binding_pointer == request.binding_pointer
                {
                    return serde_json::to_value(receipt).map_err(|_| UNAVAILABLE);
                }
            }
        }
        let (owner, target) = {
            let resources = loan.resources.lock().map_err(|_| UNAVAILABLE)?;
            (
                resources.owner.clone().ok_or(SCOPE_MISMATCH)?,
                resources.owner_handoff.clone().ok_or(SCOPE_MISMATCH)?,
            )
        };
        let target_sha256 = target.sha256()?;
        let proof = self.owner_proof(
            loan,
            PrivateToolOwnerHandoffAccessKind::Read,
            &request.resource_ref,
            &request.store_relative_path,
            "consume",
        )?;
        let access = owner.authorize_document_read(
            &proof,
            &request.resource_ref,
            &request.store_relative_path,
        )?;
        owner.with_verified_document(
            identity,
            components,
            &access,
            request.revision,
            &request.body_sha256,
            |readback| {
                let body: Value = serde_json::from_slice(&readback.bytes).map_err(|_| INVALID)?;
                let binding: PersistentConsumptionBinding = serde_json::from_value(
                    body.pointer(&request.binding_pointer)
                        .cloned()
                        .ok_or(INVALID)?,
                )
                .map_err(|_| INVALID)?;
                validate_store_peers(&loan.handoff, &request.store_relative_path)?;
                let mut lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
                let report = lifecycle.report.as_ref().ok_or(SCOPE_MISMATCH)?;
                if binding.schema_version != "1.0"
                    || binding.execution_ref != report.execution_ref
                    || binding.task_port_ref != loan.declaration.task_port_ref
                    || binding.report_ref != report.report_ref
                    || binding.report_sha256 != report.report_sha256
                    || binding.final_record_sha256 != report.final_record_sha256
                    || binding.target_ref != target.target_ref
                    || binding.target_sha256 != target_sha256
                    || !matches!(binding.disposition.as_str(), "accepted" | "dropped")
                {
                    return Err(SCOPE_MISMATCH);
                }
                ensure_store_settled(
                    &lifecycle,
                    &request.resource_ref,
                    &request.store_relative_path,
                )?;
                remember_committed_chunks(
                    &mut lifecycle,
                    &request.store_relative_path,
                    &readback.verified_chunk_sha256s,
                )?;
                let finalization = OwnerFinalizationLocator::for_loan(
                    loan,
                    &binding,
                    &request.store_relative_path,
                )?;
                let mut receipt = OwnerConsumptionReceipt {
                    schema_version: "1.0".to_owned(),
                    receipt_ref: String::new(),
                    receipt_sha256: String::new(),
                    loan_id: loan.handle.loan_id().to_owned(),
                    binding,
                    resource_ref: request.resource_ref.clone(),
                    store_relative_path: request.store_relative_path.clone(),
                    revision: readback.revision,
                    body_sha256: readback.body_sha256,
                    head_sha256: readback.head_sha256,
                    head_pair_sha256: readback.head_pair_sha256,
                    size_bytes: readback.size_bytes,
                    write_generation: lifecycle.write_generation,
                    binding_pointer: request.binding_pointer.clone(),
                    finalization,
                };
                let mut unsigned = serde_json::to_value(&receipt).map_err(|_| INVALID)?;
                unsigned
                    .as_object_mut()
                    .ok_or(INVALID)?
                    .remove("receipt_ref");
                unsigned
                    .as_object_mut()
                    .ok_or(INVALID)?
                    .remove("receipt_sha256");
                let hash = pdi_relay_canonical_sha256(&unsigned).map_err(|_| INVALID)?;
                receipt.receipt_ref = format!("private-owner-receipt:{hash}");
                receipt.receipt_sha256 = hash;
                if lifecycle.consumption.as_ref().is_some_and(|previous| {
                    previous.binding != receipt.binding
                        || previous.resource_ref != receipt.resource_ref
                        || previous.store_relative_path != receipt.store_relative_path
                }) {
                    return Err(SUBMISSION_CONFLICT);
                }
                lifecycle.gc_confirmation = Some(OwnerStoreConfirmation {
                    resource_ref: receipt.resource_ref.clone(),
                    store_relative_path: receipt.store_relative_path.clone(),
                    head_pair_sha256: receipt.head_pair_sha256.clone(),
                    write_generation: lifecycle.write_generation,
                });
                if let Some(previous) = &lifecycle.consumption {
                    // This is a new readback/GC confirmation, not a second
                    // consumption or a rewrite of its historical receipt.
                    return serde_json::to_value(previous).map_err(|_| UNAVAILABLE);
                }
                lifecycle.consumption = Some(receipt.clone());
                serde_json::to_value(receipt).map_err(|_| UNAVAILABLE)
            },
        )
    }

    fn owner_finish(
        &self,
        identity: &DesktopIdentityState,
        components: &DesktopComponentState,
        loan: &Arc<RuntimeLoan>,
        request: &PrivateToolOwnerFinishRequest,
    ) -> Result<Value, &'static str> {
        self.owner_finish_durable(identity, components, loan, request)
    }

    fn release_owner_resources(
        &self,
        loan: &Arc<RuntimeLoan>,
        mut finished: Value,
    ) -> Result<Value, &'static str> {
        {
            let lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
            if lifecycle.fully_released {
                return Ok(lifecycle.finished.clone().ok_or(UNAVAILABLE)?);
            }
            if !lifecycle.closing || lifecycle.active_resource_leases != 0 {
                return Err(PENDING);
            }
        }
        let (execution, owner) = {
            let resources = loan.resources.lock().map_err(|_| UNAVAILABLE)?;
            (resources.execution.clone(), resources.owner.clone())
        };
        if let Some(execution) = execution {
            execution.release()?;
        }
        if let Some(owner) = owner {
            owner.release()?;
        }
        self.finalize_source_pins(
            loan,
            &json!({
                "kind":"private-tool-caller-delivery-finalized",
                "loan_id":loan.handle.loan_id(),
                "business_finalization":finished.get("business_finalization"),
            }),
        )?;
        *loan.resources.lock().map_err(|_| UNAVAILABLE)? = RuntimeResourceHoldings::default();
        self.measurements.forget_loan(loan.handle.loan_id())?;
        finished["fully_released"] = json!(true);
        let mut lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
        lifecycle.fully_released = true;
        lifecycle.finished = Some(finished.clone());
        lifecycle.writes.clear();
        lifecycle.gc_confirmation = None;
        lifecycle.committed_chunks.clear();
        Ok(finished)
    }
}

fn ensure_store_settled(
    lifecycle: &OwnerHandoffLifecycle,
    _resource_ref: &str,
    store_path: &str,
) -> Result<(), &'static str> {
    if lifecycle.active_resource_leases != 1
        || lifecycle.writes.values().any(|write| {
            overlapping_path(store_path, &write.relative_path) && write.state != WriteState::Applied
        })
    {
        return Err(PENDING);
    }
    Ok(())
}
fn validate_document_proposal(body_sha256: &str, pointer: &str) -> Result<(), &'static str> {
    if !digest(body_sha256)
        || pointer.is_empty()
        || !pointer.starts_with('/')
        || pointer.len() > 1024
        || pointer.split('/').count() > 33
        || pointer.chars().any(char::is_control)
    {
        return Err(INVALID);
    }
    Ok(())
}
fn raw_sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

fn overlapping_path(root: &str, path: &str) -> bool {
    #[cfg(windows)]
    {
        let root = root.to_ascii_lowercase();
        let path = path.to_ascii_lowercase();
        within(&root, &path) || within(&path, &root)
    }
    #[cfg(not(windows))]
    {
        within(root, path) || within(path, root)
    }
}

fn store_key(path: &str) -> String {
    #[cfg(windows)]
    {
        path.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_owned()
    }
}

fn remember_committed_chunks(
    lifecycle: &mut OwnerHandoffLifecycle,
    namespace: &str,
    chunks: &[String],
) -> Result<(), &'static str> {
    let entry = lifecycle
        .committed_chunks
        .entry(store_key(namespace))
        .or_default();
    if entry
        .len()
        .saturating_add(chunks.iter().filter(|hash| !entry.contains(*hash)).count())
        > 4096
        || chunks.iter().any(|hash| !digest(hash))
    {
        return Err("llm.workbench.private_tool.owner_provenance_capacity");
    }
    entry.extend(chunks.iter().cloned());
    Ok(())
}

#[tauri::command]
pub(crate) async fn private_tool_owner_status(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<PrivateToolLoanRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    validate_request(&request, STATUS, request.payload.contract_version)?;
    require_worker_window(&caller)?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let state = app.state::<DesktopPrivateToolState>();
        let loan_id = request.payload.loan_id.clone();
        let result = owner_call(&caller, &identity, request, |owner, label, payload| {
            state.owner_status(owner, label, &payload.loan_id)
        });
        if result.as_ref().err() == Some(&"llm.workbench.task_interrupted_by_restart") {
            if let Ok(loan) = state.loan(&loan_id) {
                let _ = state.retire_interrupted_after_io(&loan);
            }
        }
        result
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[tauri::command]
pub(crate) async fn private_tool_owner_task(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<PrivateToolOwnerTaskRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    validate_request(&request, TASK, request.payload.contract_version)?;
    let label = main_label(&caller)?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let state = app.state::<DesktopPrivateToolState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let scope = identity.authenticated_interconnect_scope()?.ok_or("identity.authentication_required")?;
        let loan = state.owner_loan(&CapturedOwner::from(&scope), &label, &request.payload.loan_id)?;
        let execution = state.original_execution(&loan)?;
        let feature = request.payload.request.feature();
        let task_scope = loan.resources.lock().map_err(|_| UNAVAILABLE)?.owner_task_scopes.get(feature)
            .cloned().ok_or("component.private_tool_scope_denied")?;
        components.with_borrowed_standard_tool_scope(&task_scope, || Ok(()))?;
        identity.with_current_interconnect_scope(&scope, |_| Ok(()))?;
        let operation = request.payload.request.sidecar_operation();
        let task = match &request.payload.request {
            OwnerTaskOperation::Get => json!({"schema_version": "2.0", "operation": "llm.task.get", "execution_ref": execution}),
            OwnerTaskOperation::TerminalReportPull => json!({"schema_version": "2.0", "operation": "llm.task.terminal-report.pull",
                "execution_ref": execution, "limit": 1}),
            OwnerTaskOperation::TerminalReportAck { caller_idempotency_key, report_ref, disposition, reason } => {
                let mut lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
                let receipt = lifecycle.consumption.as_ref().ok_or("llm.workbench.private_tool.owner_receipt_required")?;
                if receipt.binding.report_ref != *report_ref || receipt.binding.execution_ref != execution
                    || disposition != if receipt.binding.disposition == "accepted" { "accepted" } else { "dropped" }
                { return Err(SCOPE_MISMATCH); }
                let task = json!({"schema_version": "2.0", "operation": "llm.task.terminal-report.ack",
                    "caller_idempotency_key": caller_idempotency_key, "report_ref": report_ref,
                    "disposition": disposition, "reason": reason});
                if lifecycle.acknowledgement_request.as_ref().is_some_and(|prior| prior != &task) { return Err(SUBMISSION_CONFLICT); }
                lifecycle.acknowledgement_request = Some(task.clone());
                task
            }
        };
        let (person_id, component_id, instance_id) = loan.caller.component_route()?;
        let session = loan.session.as_ref().ok_or("llm.workbench.private_tool.session_not_captured")?;
        let result = workbench.component_task_request_for_session(person_id, component_id, instance_id,
            operation, request.trace.clone(), task.clone(), loan.producer_binding.clone(), session);
        identity.with_current_interconnect_scope(&scope, |_| Ok(()))
            .map_err(|_| "llm.workbench.private_tool.outcome_unknown")?;
        components.with_borrowed_standard_tool_scope(&task_scope, || Ok(()))?;
        let result = result?;
        match request.payload.request {
            OwnerTaskOperation::TerminalReportPull => state.observe_reports(&loan, &result)?,
            OwnerTaskOperation::TerminalReportAck { .. } => observe_acknowledgement(&loan, &task, &result)?,
            OwnerTaskOperation::Get => {
                if result.get("execution_ref").and_then(Value::as_str) != Some(&execution) {
                    return Err(SCOPE_MISMATCH);
                }
            }
        }
        let _ = state.reconcile_retirement_after_io(&workbench, loan.handle.loan_id());
        respond(request, result)
    }).await.map_err(|_| UNAVAILABLE)?
}

#[tauri::command]
pub(crate) async fn private_tool_owner_resource(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<PrivateToolOwnerResourceRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    validate_request(&request, RESOURCE, request.payload.contract_version)?;
    let label = main_label(&caller)?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let state = app.state::<DesktopPrivateToolState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        identity.with_current_interconnect_scope(&scope, |_| Ok(()))?;
        let loan = state.owner_loan(
            &CapturedOwner::from(&scope),
            &label,
            &request.payload.loan_id,
        )?;
        let value = state.owner_resource(
            &identity,
            &components,
            &loan,
            &request.command_id,
            &request.payload,
        );
        let _ = state.reconcile_retirement_after_io(
            &app.state::<DesktopLlmWorkbenchState>(),
            loan.handle.loan_id(),
        );
        let value = value?;
        identity
            .with_current_interconnect_scope(&scope, |_| Ok(()))
            .map_err(|_| "llm.workbench.private_tool.outcome_unknown")?;
        respond(request, value)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[tauri::command]
pub(crate) async fn private_tool_owner_consume(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<PrivateToolOwnerConsumeRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    validate_request(&request, CONSUME, request.payload.contract_version)?;
    let label = main_label(&caller)?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let state = app.state::<DesktopPrivateToolState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        identity.with_current_interconnect_scope(&scope, |_| Ok(()))?;
        let loan = state.owner_loan(
            &CapturedOwner::from(&scope),
            &label,
            &request.payload.loan_id,
        )?;
        let value = state.owner_consume(&identity, &components, &loan, &request.payload)?;
        identity
            .with_current_interconnect_scope(&scope, |_| Ok(()))
            .map_err(|_| "llm.workbench.private_tool.outcome_unknown")?;
        respond(request, value)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[tauri::command]
pub(crate) async fn private_tool_owner_finish(
    app: AppHandle,
    caller: Webview,
    request: CommandEnvelope<PrivateToolOwnerFinishRequest>,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    validate_request(&request, FINISH, request.payload.contract_version)?;
    let label = main_label(&caller)?;
    tauri::async_runtime::spawn_blocking(move || {
        let identity = app.state::<DesktopIdentityState>();
        let components = app.state::<DesktopComponentState>();
        let state = app.state::<DesktopPrivateToolState>();
        let workbench = app.state::<DesktopLlmWorkbenchState>();
        let scope = identity
            .authenticated_interconnect_scope()?
            .ok_or("identity.authentication_required")?;
        identity.with_current_interconnect_scope(&scope, |_| Ok(()))?;
        let loan = state.owner_loan(
            &CapturedOwner::from(&scope),
            &label,
            &request.payload.loan_id,
        )?;
        let _ = state.reconcile_retirement_after_io(&workbench, loan.handle.loan_id());
        let value = state.owner_finish(&identity, &components, &loan, &request.payload)?;
        identity
            .with_current_interconnect_scope(&scope, |_| Ok(()))
            .map_err(|_| "llm.workbench.private_tool.outcome_unknown")?;
        let _ = app.emit_to(
            "main",
            LOAN_CHANGED_EVENT,
            json!({"loan_id": request.payload.loan_id}),
        );
        respond(request, value)
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

fn observe_acknowledgement(
    loan: &RuntimeLoan,
    task: &Value,
    response: &Value,
) -> Result<(), &'static str> {
    if response.get("schema_version").and_then(Value::as_str) != Some("2.0")
        || response.get("operation").and_then(Value::as_str)
            != Some("llm.task.terminal-report.ack.result")
        || ["caller_idempotency_key", "report_ref", "disposition"]
            .iter()
            .any(|field| task.get(field) != response.get(field))
    {
        return Err(SCOPE_MISMATCH);
    }
    if response.get("acknowledged").and_then(Value::as_bool) != Some(true) {
        return Ok(());
    }
    if response.get("error") != Some(&Value::Null)
        || response
            .get("acknowledged_at_unix_ms")
            .and_then(Value::as_u64)
            .is_none()
    {
        return Err("llm.workbench.response_invalid");
    }
    let mut lifecycle = loan.handoff.lifecycle.lock().map_err(|_| UNAVAILABLE)?;
    if lifecycle.acknowledgement_request.as_ref() != Some(task)
        || lifecycle
            .acknowledgement_response
            .as_ref()
            .is_some_and(|prior| prior != response)
    {
        return Err(SUBMISSION_CONFLICT);
    }
    lifecycle.acknowledgement_response = Some(response.clone());
    Ok(())
}

fn reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 192
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:@-".contains(&byte))
}
fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn text_field(value: &Value, field: &str) -> Result<String, &'static str> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|text| reference(text))
        .map(str::to_owned)
        .ok_or(INVALID)
}
fn digest_field(value: &Value, field: &str) -> Result<String, &'static str> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|text| digest(text))
        .map(str::to_owned)
        .ok_or(INVALID)
}
fn within(root: &str, target: &str) -> bool {
    target == root
        || target
            .strip_prefix(root)
            .is_some_and(|suffix| suffix.starts_with('/'))
}
fn main_label(caller: &Webview) -> Result<String, &'static str> {
    require_worker_window(caller)?;
    Ok(caller.label().to_owned())
}
fn respond<T>(
    request: CommandEnvelope<T>,
    value: Value,
) -> Result<CommandResponseEnvelope<Value>, &'static str> {
    let trace = request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, value)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[cfg(test)]
#[path = "owner_tests.rs"]
mod tests;
